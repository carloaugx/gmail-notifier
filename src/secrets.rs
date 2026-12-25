use futures_util::StreamExt;
use std::collections::HashMap;
use std::time::Duration;
use thiserror::Error;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};
use zeroize::Zeroizing;

const SECRETS_DEST: &str = "org.freedesktop.secrets";
const SECRETS_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRETS_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
const PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";

const ATTR_APP: &str = "app";
const ATTR_APP_VALUE: &str = "gmail-notifier";
const ATTR_KIND: &str = "kind";
const ATTR_KIND_IMAP_PW: &str = "imap-app-password";
const ATTR_ACCOUNT: &str = "account";

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("System keyring (org.freedesktop.secrets) error: {0}")]
    DBus(#[from] zbus::Error),
    #[error("System keyring D-Bus value error: {0}")]
    Variant(#[from] zbus::zvariant::Error),
    #[error("System keyring is locked or unlock prompt was cancelled")]
    Locked,
    #[error("Invalid UTF-8 secret returned by system keyring")]
    InvalidUtf8,
}

type SecretTuple = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn item_attributes(email: &str) -> HashMap<&str, &str> {
    let mut attrs = HashMap::new();
    attrs.insert(ATTR_APP, ATTR_APP_VALUE);
    attrs.insert(ATTR_KIND, ATTR_KIND_IMAP_PW);
    attrs.insert(ATTR_ACCOUNT, email);
    attrs
}

fn app_kind_attributes() -> HashMap<&'static str, &'static str> {
    let mut attrs = HashMap::new();
    attrs.insert(ATTR_APP, ATTR_APP_VALUE);
    attrs.insert(ATTR_KIND, ATTR_KIND_IMAP_PW);
    attrs
}

/// Normalizes a Google App Password (removes spaces/whitespace copied from Google's 4x4 layout).
pub fn normalize_app_password(raw: &str) -> Zeroizing<String> {
    Zeroizing::new(raw.chars().filter(|c| !c.is_whitespace()).collect())
}

async fn open_plain_session(conn: &Connection) -> Result<OwnedObjectPath, SecretError> {
    let reply = conn
        .call_method(
            Some(SECRETS_DEST),
            SECRETS_SERVICE_PATH,
            Some(SECRETS_SERVICE_IFACE),
            "OpenSession",
            &("plain", Value::from("")),
        )
        .await?;
    let (_output, session_path): (OwnedValue, OwnedObjectPath) = reply.body().deserialize()?;
    Ok(session_path)
}

async fn close_session(conn: &Connection, session: &OwnedObjectPath) {
    let _ = conn
        .call_method(
            Some(SECRETS_DEST),
            session.as_str(),
            Some(SESSION_IFACE),
            "Close",
            &(),
        )
        .await;
}

/// Completes a Secret Service unlock/create prompt if `prompt_path != "/"`.
async fn complete_prompt(
    conn: &Connection,
    prompt_path: &OwnedObjectPath,
) -> Result<OwnedValue, SecretError> {
    if prompt_path.as_str() == "/" {
        return Err(SecretError::Locked);
    }

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(PROMPT_IFACE)?
        .member("Completed")?
        .path(prompt_path.as_str())?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, conn, Some(4)).await?;

    conn.call_method(
        Some(SECRETS_DEST),
        prompt_path.as_str(),
        Some(PROMPT_IFACE),
        "Prompt",
        &("",),
    )
    .await?;

    let completed = tokio::time::timeout(Duration::from_secs(60), stream.next())
        .await
        .map_err(|_| SecretError::Locked)?;

    let Some(Ok(msg)) = completed else {
        return Err(SecretError::Locked);
    };
    let (dismissed, result): (bool, OwnedValue) = msg.body().deserialize()?;
    if dismissed {
        return Err(SecretError::Locked);
    }
    Ok(result)
}

async fn unlock_objects(
    conn: &Connection,
    objects: Vec<OwnedObjectPath>,
) -> Result<Vec<OwnedObjectPath>, SecretError> {
    let reply = conn
        .call_method(
            Some(SECRETS_DEST),
            SECRETS_SERVICE_PATH,
            Some(SECRETS_SERVICE_IFACE),
            "Unlock",
            &(objects,),
        )
        .await?;
    let (unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = reply.body().deserialize()?;
    if !unlocked.is_empty() {
        return Ok(unlocked);
    }
    if prompt.as_str() != "/" {
        let val = complete_prompt(conn, &prompt).await?;
        if let Ok(paths) = Vec::<OwnedObjectPath>::try_from(val) {
            if !paths.is_empty() {
                return Ok(paths);
            }
        }
    }
    Err(SecretError::Locked)
}

async fn search_items(
    conn: &Connection,
    email: &str,
) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), SecretError> {
    let attrs = item_attributes(email);
    let reply = conn
        .call_method(
            Some(SECRETS_DEST),
            SECRETS_SERVICE_PATH,
            Some(SECRETS_SERVICE_IFACE),
            "SearchItems",
            &(attrs,),
        )
        .await?;
    Ok(reply.body().deserialize()?)
}

async fn delete_all_app_password_items(conn: &Connection) {
    let Ok(reply) = conn
        .call_method(
            Some(SECRETS_DEST),
            SECRETS_SERVICE_PATH,
            Some(SECRETS_SERVICE_IFACE),
            "SearchItems",
            &(app_kind_attributes(),),
        )
        .await
    else {
        return;
    };
    let Ok((unlocked, locked)) =
        reply.body().deserialize::<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>()
    else {
        return;
    };
    for path in unlocked.into_iter().chain(locked.into_iter()) {
        if let Ok(del_reply) = conn
            .call_method(
                Some(SECRETS_DEST),
                path.as_str(),
                Some(ITEM_IFACE),
                "Delete",
                &(),
            )
            .await
        {
            if let Ok(prompt) = del_reply.body().deserialize::<OwnedObjectPath>() {
                if prompt.as_str() != "/" {
                    let _ = complete_prompt(conn, &prompt).await;
                }
            }
        }
    }
}

/// Stores the Gmail App Password in the system keyring (GNOME Keyring / KeePassXC / KWallet).
/// Replaces any previous App Password entries so switching accounts leaves no orphaned secrets.
/// The password is never written to disk in plain text and is zeroized in memory on drop.
pub async fn store_imap_password(email: &str, raw_password: &str) -> Result<(), SecretError> {
    let email = email.trim();
    let password = normalize_app_password(raw_password);
    let conn = Connection::session().await?;
    let session = open_plain_session(&conn).await?;

    let result = async {
        // Ensure default collection is unlocked (prompting the user if locked)
        let _ = unlock_objects(
            &conn,
            vec![OwnedObjectPath::try_from(DEFAULT_COLLECTION_PATH)?],
        )
        .await?;

        // Clean up any previous Gmail Notifier IMAP App Password entries (e.g. after email change)
        delete_all_app_password_items(&conn).await;

        let label = format!("Gmail Notifier ({email})");
        let mut attrs: HashMap<String, String> = HashMap::new();
        attrs.insert(ATTR_APP.to_string(), ATTR_APP_VALUE.to_string());
        attrs.insert(ATTR_KIND.to_string(), ATTR_KIND_IMAP_PW.to_string());
        attrs.insert(ATTR_ACCOUNT.to_string(), email.to_string());

        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));

        let mut secret_bytes = Zeroizing::new(password.as_bytes().to_vec());
        let secret: SecretTuple = (
            session.clone(),
            Vec::new(),
            std::mem::take(&mut *secret_bytes),
            "text/plain".to_string(),
        );

        let reply = conn
            .call_method(
                Some(SECRETS_DEST),
                DEFAULT_COLLECTION_PATH,
                Some(COLLECTION_IFACE),
                "CreateItem",
                &(props, secret, true),
            )
            .await?;
        let (item, prompt): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize()?;
        if item.as_str() == "/" {
            if prompt.as_str() != "/" {
                let _ = complete_prompt(&conn, &prompt).await?;
            } else {
                return Err(SecretError::Locked);
            }
        }
        Ok(())
    }
    .await;

    close_session(&conn, &session).await;
    result
}

/// Checks whether an App Password exists in the system keyring for `email` without reading its value.
pub async fn has_imap_password(email: &str) -> bool {
    let email = email.trim();
    if email.is_empty() {
        return false;
    }
    let Ok(conn) = Connection::session().await else {
        return false;
    };
    let Ok((unlocked, locked)) = search_items(&conn, email).await else {
        return false;
    };
    !unlocked.is_empty() || !locked.is_empty()
}

/// Loads the Gmail App Password from the system keyring for IMAP authentication.
/// Used exclusively by the background mail monitor — never exposed to the UI or IPC.
pub async fn load_imap_password(email: &str) -> Result<Option<Zeroizing<String>>, SecretError> {
    let email = email.trim();
    if email.is_empty() {
        return Ok(None);
    }
    let conn = Connection::session().await?;
    let (mut unlocked, locked) = search_items(&conn, email).await?;

    if unlocked.is_empty() && !locked.is_empty() {
        unlocked = unlock_objects(&conn, locked).await?;
    }

    let Some(item_path) = unlocked.first() else {
        return Ok(None);
    };

    let session = open_plain_session(&conn).await?;
    let result = async {
        let reply = conn
            .call_method(
                Some(SECRETS_DEST),
                item_path.as_str(),
                Some(ITEM_IFACE),
                "GetSecret",
                &(session.clone(),),
            )
            .await?;
        let (_sess, _params, value, _content_type): SecretTuple = reply.body().deserialize()?;
        let value = Zeroizing::new(value);
        let secret = Zeroizing::new(
            String::from_utf8(value.to_vec()).map_err(|_| SecretError::InvalidUtf8)?,
        );
        if secret.is_empty() {
            Ok(None)
        } else {
            Ok(Some(secret))
        }
    }
    .await;

    close_session(&conn, &session).await;
    result
}

/// Deletes all stored Gmail App Password entries for Gmail Notifier from the system keyring.
pub async fn delete_imap_password(_email: &str) -> Result<(), SecretError> {
    let conn = Connection::session().await?;
    delete_all_app_password_items(&conn).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_google_app_password_spaces() {
        assert_eq!(
            normalize_app_password("abcd efgh ijkl mnop").as_str(),
            "abcdefghijklmnop"
        );
        assert_eq!(
            normalize_app_password("  ab cd\tefgh\n").as_str(),
            "abcdefgh"
        );
    }
}

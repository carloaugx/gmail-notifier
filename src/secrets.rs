use std::collections::HashMap;
use thiserror::Error;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::Connection;

const SECRETS_DEST: &str = "org.freedesktop.secrets";
const SECRETS_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRETS_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";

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
    #[error("System keyring is locked or requires manual unlocking")]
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

/// Normalizes a Google App Password (removes spaces/whitespace copied from Google's 4x4 layout).
pub fn normalize_app_password(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_whitespace()).collect()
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

/// Stores the Gmail App Password in the system keyring (GNOME Keyring / KeePassXC / KWallet).
/// Replaces any existing entry for the same account. The password is never written to disk in plain text.
pub async fn store_imap_password(email: &str, raw_password: &str) -> Result<(), SecretError> {
    let email = email.trim();
    let password = normalize_app_password(raw_password);
    let conn = Connection::session().await?;
    let session = open_plain_session(&conn).await?;

    let result = async {
        // Ensure default collection is unlocked
        let unlock_reply = conn
            .call_method(
                Some(SECRETS_DEST),
                SECRETS_SERVICE_PATH,
                Some(SECRETS_SERVICE_IFACE),
                "Unlock",
                &(vec![OwnedObjectPath::try_from(DEFAULT_COLLECTION_PATH)?],),
            )
            .await?;
        let (unlocked, _prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            unlock_reply.body().deserialize()?;
        if unlocked.is_empty() {
            return Err(SecretError::Locked);
        }

        let label = format!("Gmail Notifier ({email})");
        let mut attrs: HashMap<String, String> = HashMap::new();
        attrs.insert(ATTR_APP.to_string(), ATTR_APP_VALUE.to_string());
        attrs.insert(ATTR_KIND.to_string(), ATTR_KIND_IMAP_PW.to_string());
        attrs.insert(ATTR_ACCOUNT.to_string(), email.to_string());

        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));

        let secret: SecretTuple = (
            session.clone(),
            Vec::new(),
            password.into_bytes(),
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
        let (item, _prompt): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize()?;
        if item.as_str() == "/" {
            return Err(SecretError::Locked);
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
pub async fn load_imap_password(email: &str) -> Result<Option<String>, SecretError> {
    let email = email.trim();
    if email.is_empty() {
        return Ok(None);
    }
    let conn = Connection::session().await?;
    let (mut unlocked, locked) = search_items(&conn, email).await?;

    if unlocked.is_empty() && !locked.is_empty() {
        let unlock_reply = conn
            .call_method(
                Some(SECRETS_DEST),
                SECRETS_SERVICE_PATH,
                Some(SECRETS_SERVICE_IFACE),
                "Unlock",
                &(locked,),
            )
            .await?;
        let (now_unlocked, _prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            unlock_reply.body().deserialize()?;
        unlocked = now_unlocked;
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
        let secret = String::from_utf8(value).map_err(|_| SecretError::InvalidUtf8)?;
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

/// Deletes any stored Gmail App Password for `email` from the system keyring.
pub async fn delete_imap_password(email: &str) -> Result<(), SecretError> {
    let email = email.trim();
    if email.is_empty() {
        return Ok(());
    }
    let conn = Connection::session().await?;
    let (unlocked, locked) = search_items(&conn, email).await?;
    for path in unlocked.into_iter().chain(locked.into_iter()) {
        let _ = conn
            .call_method(
                Some(SECRETS_DEST),
                path.as_str(),
                Some(ITEM_IFACE),
                "Delete",
                &(),
            )
            .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_google_app_password_spaces() {
        assert_eq!(
            normalize_app_password("abcd efgh ijkl mnop"),
            "abcdefghijklmnop"
        );
        assert_eq!(
            normalize_app_password("  ab cd\tefgh\n"),
            "abcdefgh"
        );
    }
}

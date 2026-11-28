use crate::desktop::integration;
use crate::gmail::{MailSummary, GMAIL_WEB_URL};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

/// Sends native desktop notifications via `org.freedesktop.Notifications`
/// and listens for click actions to open Gmail in the default browser.
#[derive(Clone)]
pub struct DesktopNotifier {
    conn: Connection,
    pending_urls: Arc<Mutex<HashMap<u32, String>>>,
}

impl DesktopNotifier {
    pub fn new(conn: Connection) -> Self {
        let pending_urls = Arc::new(Mutex::new(HashMap::new()));
        let notifier = Self {
            conn: conn.clone(),
            pending_urls: pending_urls.clone(),
        };
        notifier.spawn_action_listener();
        notifier
    }

    pub async fn notify_new_emails(
        &self,
        messages: &[MailSummary],
        show_snippet: bool,
        play_sound: bool,
    ) {
        if messages.is_empty() {
            return;
        }

        if messages.len() == 1 {
            let mail = &messages[0];
            let summary = format!("New email from {}", mail.from);
            let body = if show_snippet && !mail.snippet.is_empty() {
                format!("{}\n{}", mail.subject, truncate_chars(&mail.snippet, 140))
            } else {
                mail.subject.clone()
            };
            self.send(&summary, &body, &mail.web_url(), play_sound).await;
        } else {
            let summary = format!("{} new emails in Gmail", messages.len());
            let mut lines = Vec::new();
            for m in messages.iter().take(4) {
                lines.push(format!("• {} — {}", m.from, truncate_chars(&m.subject, 60)));
            }
            if messages.len() > 4 {
                lines.push(format!("… and {} more", messages.len() - 4));
            }
            self.send(&summary, &lines.join("\n"), GMAIL_WEB_URL, play_sound)
                .await;
        }
    }

    pub async fn notify_test(&self, play_sound: bool) {
        self.send(
            "Gmail Notifier",
            "Test notification — new emails will alert you like this.",
            GMAIL_WEB_URL,
            play_sound,
        )
        .await;
    }

    async fn send(&self, summary: &str, body: &str, click_url: &str, play_sound: bool) {
        let actions: Vec<&str> = vec!["default", "Open Gmail", "open", "Open in Gmail"];
        let desktop_entry = integration::resolve_wayland_app_id();
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from(desktop_entry.as_str()));
        hints.insert("category", Value::from("email.arrived"));
        if play_sound {
            // Standard Freedesktop sound theme event name (honored natively by GNOME Shell / KDE
            // and respects system volume and Do Not Disturb).
            hints.insert("sound-name", Value::from("message-new-instant"));
            hints.insert("suppress-sound", Value::Bool(false));
        } else {
            hints.insert("suppress-sound", Value::Bool(true));
        }

        let reply = self
            .conn
            .call_method(
                Some(NOTIFY_DEST),
                NOTIFY_PATH,
                Some(NOTIFY_IFACE),
                "Notify",
                &(
                    "Gmail Notifier",
                    0u32,
                    "gmail-notifier",
                    summary,
                    body,
                    actions,
                    hints,
                    8000i32,
                ),
            )
            .await;

        match reply {
            Ok(msg) => {
                if let Ok(notif_id) = msg.body().deserialize::<u32>() {
                    let mut map = self.pending_urls.lock().await;
                    // Keep the map bounded
                    if map.len() > 64 {
                        map.clear();
                    }
                    map.insert(notif_id, click_url.to_string());
                }
            }
            Err(err) => {
                tracing::warn!("Failed to send desktop notification: {err}");
            }
        }
    }

    fn spawn_action_listener(&self) {
        let conn = self.conn.clone();
        let pending_urls = self.pending_urls.clone();

        tokio::spawn(async move {
            let rule = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NOTIFY_IFACE)
                .and_then(|b| b.member("ActionInvoked"))
                .map(|b| b.build())
            {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!("Failed to build notification MatchRule: {err}");
                    return;
                }
            };

            let mut stream = match MessageStream::for_match_rule(rule, &conn, Some(32)).await {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!("Failed to subscribe to ActionInvoked: {err}");
                    return;
                }
            };

            use futures_util::StreamExt;
            while let Some(msg_res) = stream.next().await {
                if let Ok(msg) = msg_res {
                    if let Ok((id, action_key)) = msg.body().deserialize::<(u32, String)>() {
                        if action_key == "default" || action_key == "open" {
                            let url = {
                                let mut map = pending_urls.lock().await;
                                map.remove(&id)
                            };
                            if let Some(target_url) = url {
                                if let Err(err) = open::that(&target_url) {
                                    tracing::warn!("Failed to open browser: {err}");
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

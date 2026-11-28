use crate::desktop::integration;
use crate::gmail::{MailSummary, GMAIL_WEB_URL};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

#[derive(Debug, Clone)]
struct ActiveNotification {
    click_url: String,
    /// Gmail message IDs represented by this notification (empty for transient/test banners).
    message_ids: Vec<String>,
}

/// Sends native desktop notifications via `org.freedesktop.Notifications`,
/// tracks active notification IDs so stale notifications are closed once emails
/// are read, and listens for click actions to open Gmail in the default browser.
#[derive(Clone)]
pub struct DesktopNotifier {
    conn: Connection,
    active: Arc<Mutex<HashMap<u32, ActiveNotification>>>,
}

impl DesktopNotifier {
    pub fn new(conn: Connection) -> Self {
        let active = Arc::new(Mutex::new(HashMap::new()));
        let notifier = Self {
            conn: conn.clone(),
            active: active.clone(),
        };
        notifier.spawn_signal_listener();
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

        let message_ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();

        if messages.len() == 1 {
            let mail = &messages[0];
            let summary = format!("New email from {}", mail.from);
            let body = if show_snippet && !mail.snippet.is_empty() {
                format!("{}\n{}", mail.subject, truncate_chars(&mail.snippet, 140))
            } else {
                mail.subject.clone()
            };
            self.send(&summary, &body, &mail.web_url(), play_sound, message_ids, false)
                .await;
        } else {
            let summary = format!("{} new emails in Gmail", messages.len());
            let mut lines = Vec::new();
            for m in messages.iter().take(4) {
                lines.push(format!("• {} — {}", m.from, truncate_chars(&m.subject, 60)));
            }
            if messages.len() > 4 {
                lines.push(format!("… and {} more", messages.len() - 4));
            }
            self.send(
                &summary,
                &lines.join("\n"),
                GMAIL_WEB_URL,
                play_sound,
                message_ids,
                false,
            )
            .await;
        }
    }

    pub async fn notify_test(&self, play_sound: bool) {
        self.send(
            "Gmail Notifier",
            "Test notification — new emails will alert you like this.",
            GMAIL_WEB_URL,
            play_sound,
            Vec::new(),
            true,
        )
        .await;
    }

    /// Closes any active desktop notifications whose emails are no longer unread.
    /// Keeps GNOME's Notification Center and Dash-to-Panel's badge counter in sync
    /// when emails are read in the browser or on another device.
    pub async fn reconcile_unread(&self, unread_ids: &HashSet<String>, unread_count: u32) {
        let stale_ids: Vec<u32> = {
            let mut map = self.active.lock().await;
            let to_close: Vec<u32> = map
                .iter()
                .filter(|(_, notif)| {
                    should_close_notification(&notif.message_ids, unread_ids, unread_count)
                })
                .map(|(id, _)| *id)
                .collect();
            for id in &to_close {
                map.remove(id);
            }
            to_close
        };

        for id in stale_ids {
            self.close_notification(id).await;
        }
    }

    /// Closes all tracked desktop notifications (e.g. on sign-out or clean shutdown).
    pub async fn close_all(&self) {
        let ids: Vec<u32> = {
            let mut map = self.active.lock().await;
            map.drain().map(|(id, _)| id).collect()
        };
        for id in ids {
            self.close_notification(id).await;
        }
    }

    async fn close_notification(&self, id: u32) {
        if let Err(err) = self
            .conn
            .call_method(
                Some(NOTIFY_DEST),
                NOTIFY_PATH,
                Some(NOTIFY_IFACE),
                "CloseNotification",
                &(id,),
            )
            .await
        {
            tracing::debug!("Failed to close desktop notification {id}: {err}");
        }
    }

    async fn send(
        &self,
        summary: &str,
        body: &str,
        click_url: &str,
        play_sound: bool,
        message_ids: Vec<String>,
        transient: bool,
    ) {
        let actions: Vec<&str> = vec!["default", "Open Gmail", "open", "Open in Gmail"];
        let desktop_entry = integration::resolve_wayland_app_id();
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from(desktop_entry.as_str()));
        hints.insert("category", Value::from("email.arrived"));
        if transient {
            // Transient banners vanish cleanly without persisting in GNOME's MessageTray
            hints.insert("transient", Value::Bool(true));
        }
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
                    let mut map = self.active.lock().await;
                    // Keep the map bounded
                    if map.len() > 64 {
                        map.clear();
                    }
                    map.insert(
                        notif_id,
                        ActiveNotification {
                            click_url: click_url.to_string(),
                            message_ids,
                        },
                    );
                }
            }
            Err(err) => {
                tracing::warn!("Failed to send desktop notification: {err}");
            }
        }
    }

    fn spawn_signal_listener(&self) {
        let conn = self.conn.clone();
        let active = self.active.clone();

        tokio::spawn(async move {
            let rule = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NOTIFY_IFACE)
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
                    tracing::warn!("Failed to subscribe to notification signals: {err}");
                    return;
                }
            };

            use futures_util::StreamExt;
            while let Some(msg_res) = stream.next().await {
                let Ok(msg) = msg_res else {
                    continue;
                };
                match msg.header().member().map(|m| m.as_str()) {
                    Some("ActionInvoked") => {
                        if let Ok((id, action_key)) = msg.body().deserialize::<(u32, String)>() {
                            if action_key == "default" || action_key == "open" {
                                let url = {
                                    let mut map = active.lock().await;
                                    map.remove(&id).map(|n| n.click_url)
                                };
                                if let Some(target_url) = url {
                                    if let Err(err) = open::that(&target_url) {
                                        tracing::warn!("Failed to open browser: {err}");
                                    }
                                }
                            }
                        }
                    }
                    Some("NotificationClosed") => {
                        if let Ok((id, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                            let mut map = active.lock().await;
                            map.remove(&id);
                        }
                    }
                    _ => {}
                }
            }
        });
    }
}

fn should_close_notification(
    message_ids: &[String],
    unread_ids: &HashSet<String>,
    unread_count: u32,
) -> bool {
    if message_ids.is_empty() {
        return false;
    }
    if unread_count == 0 {
        return true;
    }
    !message_ids.iter().any(|id| unread_ids.contains(id))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_notification_when_email_is_read() {
        let unread: HashSet<String> = ["msg2".to_string()].into_iter().collect();
        assert!(should_close_notification(
            &["msg1".to_string()],
            &unread,
            1
        ));
        assert!(!should_close_notification(
            &["msg2".to_string()],
            &unread,
            1
        ));
    }

    #[test]
    fn closes_batch_notification_only_when_all_messages_are_read() {
        let batch = vec!["msg1".to_string(), "msg2".to_string()];
        let partial_unread: HashSet<String> = ["msg2".to_string()].into_iter().collect();
        let none_unread: HashSet<String> = HashSet::new();

        assert!(!should_close_notification(&batch, &partial_unread, 1));
        assert!(should_close_notification(&batch, &none_unread, 0));
    }

    #[test]
    fn ignores_non_email_notifications_during_reconcile() {
        let none_unread: HashSet<String> = HashSet::new();
        assert!(!should_close_notification(&[], &none_unread, 0));
    }
}

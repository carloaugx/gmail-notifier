use std::collections::HashMap;
use zbus::names::BusName;
use zbus::zvariant::Value;
use zbus::Connection;

const LAUNCHER_ENTRY_PATH: &str = "/io/github/gmail_notifier/LauncherEntry";
const LAUNCHER_ENTRY_IFACE: &str = "com.canonical.Unity.LauncherEntry";

/// Updates the numeric unread badge on Linux docks via the D-Bus signal
/// `com.canonical.Unity.LauncherEntry.Update` (supported by Dash to Dock,
/// Ubuntu Dock, KDE Plasma, Plank, Cinnamon, etc.).
#[derive(Clone)]
pub struct DockBadge {
    conn: Connection,
}

impl DockBadge {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }

    pub async fn set_count(&self, desktop_uri: &str, count: u32) -> zbus::Result<()> {
        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert("count", Value::I64(count as i64));
        props.insert("count-visible", Value::Bool(count > 0));

        self.conn
            .emit_signal(
                Option::<BusName<'_>>::None,
                LAUNCHER_ENTRY_PATH,
                LAUNCHER_ENTRY_IFACE,
                "Update",
                &(desktop_uri, props),
            )
            .await
    }

    pub async fn set_count_all(&self, desktop_uris: &[String], count: u32) -> zbus::Result<()> {
        let mut last_err = None;
        for uri in desktop_uris {
            if let Err(err) = self.set_count(uri, count).await {
                last_err = Some(err);
            }
        }
        match last_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub async fn clear(&self, desktop_uri: &str) -> zbus::Result<()> {
        self.set_count(desktop_uri, 0).await
    }

    pub async fn clear_all(&self, desktop_uris: &[String]) -> zbus::Result<()> {
        self.set_count_all(desktop_uris, 0).await
    }
}

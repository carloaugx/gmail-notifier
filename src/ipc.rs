use crate::gmail::MailSummary;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::RwLock;
use zbus::{interface, Connection};

pub const DBUS_SERVICE_NAME: &str = "io.github.gmail_notifier.App";
pub const DBUS_OBJECT_PATH: &str = "/io/github/gmail_notifier/App";
pub const DBUS_INTERFACE_NAME: &str = "io.github.gmail_notifier.App";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DaemonStatus {
    pub configured: bool,
    pub authenticated: bool,
    pub is_checking: bool,
    pub check_seq: u64,
    pub account_email: Option<String>,
    pub unread_count: u32,
    #[serde(default)]
    pub unread_preview: Vec<MailSummary>,
    #[serde(default)]
    pub notifications_muted: bool,
    #[serde(default)]
    pub muted_until: Option<String>,
    pub last_check: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DaemonCommand {
    CheckNow,
    ReloadConfig,
    ShowSettings,
    OpenGmail,
    OpenUrl(String),
    TestNotification { play_sound: bool },
    /// `Some(0)` = resume, `Some(n)` = mute for `n` minutes, `None` = mute indefinitely.
    SetSnooze { minutes: Option<u32> },
    Quit,
}

pub struct AppIpcService {
    status: Arc<RwLock<DaemonStatus>>,
    tx: UnboundedSender<DaemonCommand>,
}

impl AppIpcService {
    pub fn new(status: Arc<RwLock<DaemonStatus>>, tx: UnboundedSender<DaemonCommand>) -> Self {
        Self { status, tx }
    }
}

#[interface(name = "io.github.gmail_notifier.App")]
impl AppIpcService {
    async fn get_status(&self) -> String {
        let guard = self.status.read().await;
        serde_json::to_string(&*guard).unwrap_or_else(|_| "{}".to_string())
    }

    async fn check_now(&self) -> bool {
        self.tx.send(DaemonCommand::CheckNow).is_ok()
    }

    async fn reload_config(&self) -> bool {
        self.tx.send(DaemonCommand::ReloadConfig).is_ok()
    }

    async fn show_settings(&self) -> bool {
        self.tx.send(DaemonCommand::ShowSettings).is_ok()
    }

    async fn open_gmail(&self) -> bool {
        self.tx.send(DaemonCommand::OpenGmail).is_ok()
    }

    async fn test_notification(&self, play_sound: bool) -> bool {
        self.tx
            .send(DaemonCommand::TestNotification { play_sound })
            .is_ok()
    }

    /// Sets notification snooze: `0` = resume, `-1` = indefinite, `>0` = minutes.
    async fn set_snooze(&self, minutes: i32) -> bool {
        let opt = if minutes < 0 {
            None
        } else {
            Some(minutes as u32)
        };
        self.tx.send(DaemonCommand::SetSnooze { minutes: opt }).is_ok()
    }

    async fn quit(&self) -> bool {
        self.tx.send(DaemonCommand::Quit).is_ok()
    }
}

/// Lightweight IPC client used by the Settings window and single-instance check.
pub async fn call_daemon_bool(method: &str) -> zbus::Result<bool> {
    let conn = Connection::session().await?;
    let reply = conn
        .call_method(
            Some(DBUS_SERVICE_NAME),
            DBUS_OBJECT_PATH,
            Some(DBUS_INTERFACE_NAME),
            method,
            &(),
        )
        .await?;
    reply.body().deserialize::<bool>()
}

pub async fn call_daemon_test_notification(play_sound: bool) -> zbus::Result<bool> {
    let conn = Connection::session().await?;
    let reply = conn
        .call_method(
            Some(DBUS_SERVICE_NAME),
            DBUS_OBJECT_PATH,
            Some(DBUS_INTERFACE_NAME),
            "TestNotification",
            &(play_sound,),
        )
        .await?;
    reply.body().deserialize::<bool>()
}

pub async fn call_daemon_set_snooze(minutes: i32) -> zbus::Result<bool> {
    let conn = Connection::session().await?;
    let reply = conn
        .call_method(
            Some(DBUS_SERVICE_NAME),
            DBUS_OBJECT_PATH,
            Some(DBUS_INTERFACE_NAME),
            "SetSnooze",
            &(minutes,),
        )
        .await?;
    reply.body().deserialize::<bool>()
}

pub async fn fetch_daemon_status() -> zbus::Result<DaemonStatus> {
    let conn = Connection::session().await?;
    fetch_daemon_status_with(&conn).await
}

pub async fn fetch_daemon_status_with(conn: &Connection) -> zbus::Result<DaemonStatus> {
    let reply = conn
        .call_method(
            Some(DBUS_SERVICE_NAME),
            DBUS_OBJECT_PATH,
            Some(DBUS_INTERFACE_NAME),
            "GetStatus",
            &(),
        )
        .await?;
    let json = reply.body().deserialize::<String>()?;
    Ok(serde_json::from_str(&json).unwrap_or_default())
}

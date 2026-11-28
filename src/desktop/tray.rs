use crate::desktop::icon::render_tray_icon;
use crate::desktop::integration;
use crate::ipc::DaemonCommand;
use ksni::menu::StandardItem;
use ksni::{Category, Handle, Icon, MenuItem, Status, ToolTip, Tray, TrayMethods};
use tokio::sync::mpsc::UnboundedSender;

pub struct GmailTray {
    pub unread_count: u32,
    pub account_email: Option<String>,
    pub authenticated: bool,
    pub last_error: Option<String>,
    tx: UnboundedSender<DaemonCommand>,
}

impl GmailTray {
    pub fn new(tx: UnboundedSender<DaemonCommand>) -> Self {
        Self {
            unread_count: 0,
            account_email: None,
            authenticated: false,
            last_error: None,
            tx,
        }
    }

    fn status_line(&self) -> String {
        if !self.authenticated {
            return "Not connected — open Settings".to_string();
        }
        let email = self.account_email.as_deref().unwrap_or("Gmail account");
        if let Some(err) = &self.last_error {
            return format!("{email} (error: {err})");
        }
        match self.unread_count {
            0 => format!("{email} — No unread emails"),
            1 => format!("{email} — 1 unread email"),
            n => format!("{email} — {n} unread emails"),
        }
    }
}

impl Tray for GmailTray {
    fn id(&self) -> String {
        "gmail-notifier".to_string()
    }

    fn category(&self) -> Category {
        Category::Communications
    }

    fn title(&self) -> String {
        if self.unread_count > 0 {
            format!("Gmail Notifier ({})", self.unread_count)
        } else {
            "Gmail Notifier".to_string()
        }
    }

    fn status(&self) -> Status {
        // Always stay Active so GNOME AppIndicator renders our custom icon_pixmap
        // (white envelope + Discord-style red dot) without substituting a generic icon.
        Status::Active
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let has_err = self.last_error.is_some() || !self.authenticated;
        vec![
            render_tray_icon(32, self.unread_count, has_err),
            render_tray_icon(64, self.unread_count, has_err),
        ]
    }

    fn attention_icon_pixmap(&self) -> Vec<Icon> {
        self.icon_pixmap()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.title(),
            description: self.status_line(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if self.authenticated {
            let _ = self.tx.send(DaemonCommand::OpenGmail);
        } else {
            let _ = self.tx.send(DaemonCommand::ShowSettings);
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.status_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Open Gmail in browser".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::OpenGmail);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Check now".to_string(),
                enabled: self.authenticated,
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::CheckNow);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::ShowSettings);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub async fn spawn_tray(tx: UnboundedSender<DaemonCommand>) -> Option<Handle<GmailTray>> {
    let builder = GmailTray::new(tx)
        .assume_sni_available(true)
        .disable_dbus_name(integration::is_running_as_flatpak());
    match builder.spawn().await {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::warn!("System Tray (StatusNotifierItem) unavailable: {err}");
            None
        }
    }
}

use crate::desktop::icon::render_tray_icon;
use crate::desktop::integration;
use crate::gmail::MailSummary;
use crate::ipc::DaemonCommand;
use ksni::menu::{StandardItem, SubMenu};
use ksni::{Category, Handle, Icon, MenuItem, Status, ToolTip, Tray, TrayMethods};
use tokio::sync::mpsc::UnboundedSender;

pub struct GmailTray {
    pub unread_count: u32,
    pub unread_preview: Vec<MailSummary>,
    pub notifications_muted: bool,
    pub muted_until: Option<String>,
    pub account_email: Option<String>,
    pub authenticated: bool,
    pub last_error: Option<String>,
    tx: UnboundedSender<DaemonCommand>,
}

impl GmailTray {
    pub fn new(tx: UnboundedSender<DaemonCommand>) -> Self {
        Self {
            unread_count: 0,
            unread_preview: Vec::new(),
            notifications_muted: false,
            muted_until: None,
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
        let base = match self.unread_count {
            0 => format!("{email} — No unread emails"),
            1 => format!("{email} — 1 unread email"),
            n => format!("{email} — {n} unread emails"),
        };
        if self.notifications_muted {
            if let Some(until) = &self.muted_until {
                format!("{base} (Muted until {until})")
            } else {
                format!("{base} (Muted)")
            }
        } else {
            base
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
        let muted = self.notifications_muted;
        vec![
            render_tray_icon(32, self.unread_count, has_err, muted),
            render_tray_icon(64, self.unread_count, has_err, muted),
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
        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: self.status_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];

        if !self.unread_preview.is_empty() {
            let shown = self.unread_preview.len().min(5);
            for mail in self.unread_preview.iter().take(5) {
                let url = mail.web_url();
                let label = format!(
                    "• {} — {}",
                    truncate_label(&mail.from, 20),
                    truncate_label(&mail.subject, 36)
                );
                items.push(
                    StandardItem {
                        label,
                        activate: Box::new(move |this: &mut Self| {
                            let _ = this.tx.send(DaemonCommand::OpenUrl(url.clone()));
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            if (self.unread_count as usize) > shown {
                let remaining = (self.unread_count as usize) - shown;
                items.push(
                    StandardItem {
                        label: format!("… and {remaining} more in Gmail"),
                        activate: Box::new(|this: &mut Self| {
                            let _ = this.tx.send(DaemonCommand::OpenGmail);
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            items.push(MenuItem::Separator);
        }

        items.push(
            StandardItem {
                label: "Open Gmail in browser".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::OpenGmail);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "Check now".to_string(),
                enabled: self.authenticated,
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::CheckNow);
                }),
                ..Default::default()
            }
            .into(),
        );
        if self.notifications_muted {
            let resume_label = match &self.muted_until {
                Some(until) => format!("Resume notifications (muted until {until})"),
                None => "Resume notifications".to_string(),
            };
            items.push(
                StandardItem {
                    label: resume_label,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(DaemonCommand::SetSnooze { minutes: Some(0) });
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            items.push(
                SubMenu {
                    label: "Mute notifications".to_string(),
                    submenu: vec![
                        StandardItem {
                            label: "For 30 minutes".to_string(),
                            activate: Box::new(|this: &mut Self| {
                                let _ = this.tx.send(DaemonCommand::SetSnooze {
                                    minutes: Some(30),
                                });
                            }),
                            ..Default::default()
                        }
                        .into(),
                        StandardItem {
                            label: "For 1 hour".to_string(),
                            activate: Box::new(|this: &mut Self| {
                                let _ = this.tx.send(DaemonCommand::SetSnooze {
                                    minutes: Some(60),
                                });
                            }),
                            ..Default::default()
                        }
                        .into(),
                        StandardItem {
                            label: "Until resumed".to_string(),
                            activate: Box::new(|this: &mut Self| {
                                let _ = this.tx.send(DaemonCommand::SetSnooze { minutes: None });
                            }),
                            ..Default::default()
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(
            StandardItem {
                label: "Settings…".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::ShowSettings);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(DaemonCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );

        items
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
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

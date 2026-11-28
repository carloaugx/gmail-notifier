use crate::config::{load_config, load_tokens, AppConfig, OAuthTokens};
use crate::desktop::dock::DockBadge;
use crate::desktop::integration;
use crate::desktop::notify::DesktopNotifier;
use crate::desktop::tray::{spawn_tray, GmailTray};
use crate::gmail::api::GmailClient;
use crate::gmail::GMAIL_WEB_URL;
use crate::ipc::{
    AppIpcService, DaemonCommand, DaemonStatus, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME,
};
use chrono::Local;
use eframe::egui;
use ksni::Handle;
use std::collections::HashSet;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use zbus::fdo::RequestNameFlags;
use zbus::Connection;

#[derive(Debug, Clone)]
pub enum WindowDirective {
    ConfigReloaded,
    StatusUpdated { unread_count: u32 },
    Quit,
}

/// Thread-safe bridge shared between the background Tokio monitor and the egui window.
#[derive(Clone)]
pub struct UiBridge {
    pub status: Arc<RwLock<DaemonStatus>>,
    pub cmd_tx: mpsc::UnboundedSender<DaemonCommand>,
    directives: Arc<Mutex<Vec<WindowDirective>>>,
    egui_ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl UiBridge {
    pub fn new(
        status: Arc<RwLock<DaemonStatus>>,
        cmd_tx: mpsc::UnboundedSender<DaemonCommand>,
    ) -> Self {
        Self {
            status,
            cmd_tx,
            directives: Arc::new(Mutex::new(Vec::new())),
            egui_ctx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn attach_egui_context(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.egui_ctx.lock() {
            *guard = Some(ctx);
        }
    }

    pub fn push_directive(&self, directive: WindowDirective) {
        if let Ok(mut guard) = self.directives.lock() {
            guard.push(directive);
        }
        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    pub fn drain_directives(&self) -> Vec<WindowDirective> {
        if let Ok(mut guard) = self.directives.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        }
    }

    pub fn status_snapshot(&self) -> DaemonStatus {
        self.status
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

pub async fn run_daemon(
    bridge: UiBridge,
    mut cmd_rx: mpsc::UnboundedReceiver<DaemonCommand>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let conn = Connection::session().await?;

    let ipc_service = AppIpcService::new(bridge.status.clone(), bridge.cmd_tx.clone());
    conn.object_server().at(DBUS_OBJECT_PATH, ipc_service).await?;

    // Atomic single-instance check on the session D-Bus
    let name_reply = conn
        .request_name_with_flags(
            DBUS_SERVICE_NAME,
            RequestNameFlags::DoNotQueue.into(),
        )
        .await?;
    if !matches!(
        name_reply,
        zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner
    ) {
        tracing::info!("Another instance of Gmail Notifier is already running.");
        bridge.push_directive(WindowDirective::Quit);
        return Ok(());
    }

    let dock = DockBadge::new(conn.clone());
    let notifier = DesktopNotifier::new(conn.clone());
    let tray_handle = spawn_tray(bridge.cmd_tx.clone()).await;
    let gmail = GmailClient::new()?;

    let mut cfg = load_config().unwrap_or_default();
    integration::sync_on_startup(cfg.auto_integrate_desktop);
    let mut tokens = load_tokens().unwrap_or(None);
    let mut known_ids: HashSet<String> = HashSet::new();
    let mut initial_sync_done = false;
    let mut settings_dialog_child: Option<Child> = None;

    sync_status_and_ui(
        &bridge,
        &dock,
        &tray_handle,
        &cfg,
        tokens.as_ref(),
        0,
        None,
        None,
    )
    .await;

    if cfg.has_oauth_client() && tokens.is_some() {
        // Trigger an immediate check on startup
        let _ = bridge.cmd_tx.send(DaemonCommand::CheckNow);
    } else {
        // First-time setup: open Settings dialog immediately
        spawn_settings_dialog(&mut settings_dialog_child);
    }

    let mut interval = tokio::time::interval(Duration::from_secs(cfg.sanitized_poll_interval()));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick (CheckNow is already queued if signed in)
    interval.tick().await;

    loop {
        tokio::select! {
            _ = interval.tick() => {
                reap_settings_dialog(&mut settings_dialog_child);
                if cfg.has_oauth_client() && tokens.is_some() {
                    perform_check(
                        &gmail,
                        &cfg,
                        &mut tokens,
                        &mut known_ids,
                        &mut initial_sync_done,
                        &bridge,
                        &dock,
                        &notifier,
                        &tray_handle,
                    ).await;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    DaemonCommand::CheckNow => {
                        if cfg.has_oauth_client() && tokens.is_some() {
                            perform_check(
                                &gmail,
                                &cfg,
                                &mut tokens,
                                &mut known_ids,
                                &mut initial_sync_done,
                                &bridge,
                                &dock,
                                &notifier,
                                &tray_handle,
                            ).await;
                        } else {
                            sync_status_and_ui(
                                &bridge,
                                &dock,
                                &tray_handle,
                                &cfg,
                                tokens.as_ref(),
                                0,
                                None,
                                Some("Google account is not configured yet".into()),
                            ).await;
                        }
                    }
                    DaemonCommand::ReloadConfig => {
                        let prev_interval = cfg.sanitized_poll_interval();
                        let prev_desktop = cfg.desktop_uri();
                        cfg = load_config().unwrap_or_default();
                        tokens = load_tokens().unwrap_or(None);
                        bridge.push_directive(WindowDirective::ConfigReloaded);

                        if prev_desktop != cfg.desktop_uri() {
                            let _ = dock.clear(&prev_desktop).await;
                        }

                        if prev_interval != cfg.sanitized_poll_interval() {
                            interval = tokio::time::interval(Duration::from_secs(cfg.sanitized_poll_interval()));
                            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            interval.tick().await;
                        }

                        if !cfg.notifications_enabled {
                            notifier.close_all().await;
                        }

                        if tokens.is_none() {
                            known_ids.clear();
                            initial_sync_done = false;
                            notifier.close_all().await;
                            sync_status_and_ui(
                                &bridge,
                                &dock,
                                &tray_handle,
                                &cfg,
                                None,
                                0,
                                None,
                                None,
                            ).await;
                        } else if cfg.has_oauth_client() {
                            perform_check(
                                &gmail,
                                &cfg,
                                &mut tokens,
                                &mut known_ids,
                                &mut initial_sync_done,
                                &bridge,
                                &dock,
                                &notifier,
                                &tray_handle,
                            ).await;
                        }
                    }
                    DaemonCommand::ShowSettings => {
                        // Always open the dedicated Settings dialog so the Dock hover preview
                        // remains a clean Chrome+Gmail card and Settings opens instantly on Wayland.
                        spawn_settings_dialog(&mut settings_dialog_child);
                    }
                    DaemonCommand::OpenGmail => {
                        if let Err(err) = open::that(GMAIL_WEB_URL) {
                            tracing::warn!("Failed to open Gmail in browser: {err}");
                        }
                    }
                    DaemonCommand::TestNotification { play_sound } => {
                        notifier.notify_test(play_sound).await;
                    }
                    DaemonCommand::Quit => {
                        tracing::info!("Shutdown requested by user.");
                        break;
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Interrupt signal received, shutting down...");
                break;
            }
        }
    }

    // Cleanly reset dock badge, close notifications and any open settings dialog, shut down tray icon, and exit
    if let Some(child) = settings_dialog_child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    notifier.close_all().await;
    let dock_uris = integration::resolve_dock_desktop_uris(&cfg.desktop_uri());
    let _ = dock.clear_all(&dock_uris).await;
    if let Some(handle) = tray_handle {
        handle.shutdown().await;
    }
    bridge.push_directive(WindowDirective::Quit);
    // On Wayland, a minimized window pauses compositor frame callbacks so egui::update()
    // may never run to process ViewportCommand::Close; exit cleanly once cleanup is done.
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::process::exit(0);
}

#[allow(clippy::too_many_arguments)]
async fn perform_check(
    gmail: &GmailClient,
    cfg: &AppConfig,
    tokens: &mut Option<OAuthTokens>,
    known_ids: &mut HashSet<String>,
    initial_sync_done: &mut bool,
    bridge: &UiBridge,
    dock: &DockBadge,
    notifier: &DesktopNotifier,
    tray_handle: &Option<Handle<GmailTray>>,
) {
    let Some(tok) = tokens.as_mut() else {
        return;
    };

    {
        let mut guard = bridge.status.write().await;
        guard.is_checking = true;
    }

    let fetch_new_details = *initial_sync_done && cfg.notifications_enabled;
    match gmail
        .poll_unread(cfg, tok, known_ids, fetch_new_details)
        .await
    {
        Ok((snapshot, new_messages)) => {
            // Update known message IDs to track current unread emails
            known_ids.clear();
            for id in snapshot.unread_ids {
                known_ids.insert(id);
            }
            *initial_sync_done = true;

            // Dismiss desktop notifications for emails that have been read so GNOME's
            // Notification Center and Dash-to-Panel badge stay in sync with the live inbox.
            notifier
                .reconcile_unread(known_ids, snapshot.unread_count)
                .await;

            if !new_messages.is_empty() && cfg.notifications_enabled {
                notifier
                    .notify_new_emails(&new_messages, cfg.show_snippet, cfg.play_sound)
                    .await;
            }

            let timestamp = Local::now().format("%H:%M:%S").to_string();
            sync_status_and_ui(
                bridge,
                dock,
                tray_handle,
                cfg,
                Some(tok),
                snapshot.unread_count,
                Some(timestamp),
                None,
            )
            .await;
        }
        Err(err) => {
            tracing::warn!("Gmail check failed: {err}");
            let current_count = bridge.status.read().await.unread_count;
            let timestamp = Local::now().format("%H:%M:%S").to_string();
            sync_status_and_ui(
                bridge,
                dock,
                tray_handle,
                cfg,
                Some(tok),
                current_count,
                Some(timestamp),
                Some(err.to_string()),
            )
            .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn sync_status_and_ui(
    bridge: &UiBridge,
    dock: &DockBadge,
    tray_handle: &Option<Handle<GmailTray>>,
    cfg: &AppConfig,
    tokens: Option<&OAuthTokens>,
    unread_count: u32,
    last_check: Option<String>,
    last_error: Option<String>,
) {
    let authenticated = tokens.is_some();
    let account_email = tokens.and_then(|t| t.account_email.clone());

    {
        let mut guard = bridge.status.write().await;
        guard.configured = cfg.has_oauth_client();
        guard.authenticated = authenticated;
        guard.is_checking = false;
        if last_check.is_some() {
            guard.check_seq = guard.check_seq.wrapping_add(1);
            guard.last_check = last_check;
        }
        guard.account_email = account_email.clone();
        guard.unread_count = unread_count;
        guard.last_error = last_error.clone();
    }

    let dock_uris = integration::resolve_dock_desktop_uris(&cfg.desktop_uri());
    if let Err(err) = dock.set_count_all(&dock_uris, unread_count).await {
        tracing::debug!("Failed to emit dock badge signal: {err}");
    }

    if let Some(handle) = tray_handle {
        let email_clone = account_email.clone();
        let err_clone = last_error.clone();
        handle
            .update(move |tray| {
                tray.unread_count = unread_count;
                tray.authenticated = authenticated;
                tray.account_email = email_clone;
                tray.last_error = err_clone;
            })
            .await;
    }

    bridge.push_directive(WindowDirective::StatusUpdated { unread_count });
}

fn reap_settings_dialog(slot: &mut Option<Child>) {
    if let Some(child) = slot.as_mut() {
        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            *slot = None;
        }
    }
}

fn spawn_settings_dialog(slot: &mut Option<Child>) {
    reap_settings_dialog(slot);
    if slot.is_some() {
        return; // Already open
    }

    match std::env::current_exe() {
        Ok(exe) => match Command::new(exe).arg("--settings-dialog").spawn() {
            Ok(child) => *slot = Some(child),
            Err(err) => tracing::error!("Failed to open Settings dialog: {err}"),
        },
        Err(err) => tracing::error!("Failed to resolve current executable: {err}"),
    }
}

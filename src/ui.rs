use crate::config::{
    delete_tokens, load_config, load_tokens, parse_google_credentials_json, save_config, AppConfig,
};
use crate::desktop::icon::render_envelope_rgba;
use crate::desktop::integration::{self, DesktopIntegrationStatus};
use crate::gmail::oauth::run_oauth_login;
use crate::gmail::GMAIL_WEB_URL;
use crate::ipc::{
    call_daemon_bool, call_daemon_test_notification, fetch_daemon_status, DaemonCommand,
    DaemonStatus,
};
use crate::monitor::{UiBridge, WindowDirective};
use eframe::egui;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ============================================================================
// System Theme Detection & GNOME Adwaita (GTK4 / libadwaita) Styling + CSD
// ============================================================================

fn detect_system_dark_mode() -> bool {
    // 1. Query XDG Desktop Portal over session D-Bus (works natively, in AppImage, and in Flatpak)
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        if let Some(is_dark) = rt.block_on(query_portal_dark_mode()) {
            return is_dark;
        }
    }

    // 2. Fallback to gsettings on GNOME
    if let Ok(output) = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout).to_lowercase();
        if stdout.contains("prefer-dark") {
            return true;
        }
        if stdout.contains("prefer-light") || stdout.contains("default") {
            return false;
        }
    }

    if let Ok(output) = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "gtk-theme"])
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout).to_lowercase();
        if stdout.contains("dark") {
            return true;
        }
    }

    false
}

async fn query_portal_dark_mode() -> Option<bool> {
    let conn = zbus::Connection::session().await.ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await
        .ok()?;
    // Portal returns `v` wrapping a `v` wrapping `u32` (1 = prefer-dark, 0 = default, 2 = prefer-light)
    let outer: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    let val = match &*outer {
        zbus::zvariant::Value::U32(v) => Some(*v),
        zbus::zvariant::Value::Value(inner) => match inner.as_ref() {
            zbus::zvariant::Value::U32(v) => Some(*v),
            _ => None,
        },
        _ => None,
    }?;
    Some(val == 1)
}

struct AdwaitaPalette {
    dark: bool,
    window_bg: egui::Color32,
    header_bg: egui::Color32,
    card_bg: egui::Color32,
    border: egui::Color32,
    divider: egui::Color32,
    text: egui::Color32,
    muted: egui::Color32,
    btn_circle: egui::Color32,
    btn_circle_hover: egui::Color32,
    accent: egui::Color32,
}

impl AdwaitaPalette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                window_bg: egui::Color32::from_rgb(36, 36, 36),
                header_bg: egui::Color32::from_rgb(48, 48, 48),
                card_bg: egui::Color32::from_rgb(48, 48, 48),
                border: egui::Color32::from_rgb(66, 66, 66),
                divider: egui::Color32::from_rgb(58, 58, 58),
                text: egui::Color32::from_rgb(245, 245, 245),
                muted: egui::Color32::from_rgb(165, 168, 174),
                btn_circle: egui::Color32::from_rgb(64, 64, 64),
                btn_circle_hover: egui::Color32::from_rgb(82, 82, 82),
                accent: egui::Color32::from_rgb(53, 132, 228),
            }
        } else {
            Self {
                dark: false,
                window_bg: egui::Color32::from_rgb(250, 250, 250),
                header_bg: egui::Color32::from_rgb(255, 255, 255),
                card_bg: egui::Color32::from_rgb(255, 255, 255),
                border: egui::Color32::from_rgb(218, 218, 218),
                divider: egui::Color32::from_rgb(232, 232, 232),
                text: egui::Color32::from_rgb(46, 52, 54),
                muted: egui::Color32::from_rgb(104, 110, 115),
                btn_circle: egui::Color32::from_rgb(235, 235, 235),
                btn_circle_hover: egui::Color32::from_rgb(218, 218, 218),
                accent: egui::Color32::from_rgb(53, 132, 228),
            }
        }
    }
}

fn apply_adwaita_style(ctx: &egui::Context, palette: &AdwaitaPalette) {
    let mut visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.window_fill = palette.window_bg;
    visuals.panel_fill = palette.window_bg;
    visuals.faint_bg_color = palette.card_bg;
    visuals.extreme_bg_color = if palette.dark {
        egui::Color32::from_rgb(30, 30, 30)
    } else {
        egui::Color32::from_rgb(255, 255, 255)
    };
    visuals.override_text_color = Some(palette.text);
    visuals.selection.bg_fill = palette.accent;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    visuals.hyperlink_color = palette.accent;

    let btn_bg = if palette.dark {
        egui::Color32::from_rgb(62, 62, 62)
    } else {
        egui::Color32::from_rgb(235, 235, 235)
    };
    let btn_hover = if palette.dark {
        egui::Color32::from_rgb(76, 76, 76)
    } else {
        egui::Color32::from_rgb(222, 222, 222)
    };
    let btn_active = if palette.dark {
        egui::Color32::from_rgb(90, 90, 90)
    } else {
        egui::Color32::from_rgb(208, 208, 208)
    };

    visuals.widgets.noninteractive.bg_fill = palette.card_bg;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, palette.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, palette.text);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(10);

    visuals.widgets.inactive.weak_bg_fill = btn_bg;
    visuals.widgets.inactive.bg_fill = btn_bg;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, palette.border);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.2_f32, palette.text);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(7);

    visuals.widgets.hovered.weak_bg_fill = btn_hover;
    visuals.widgets.hovered.bg_fill = btn_hover;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, palette.accent);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.2_f32, palette.text);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(7);

    visuals.widgets.active.weak_bg_fill = btn_active;
    visuals.widgets.active.bg_fill = btn_active;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.2_f32, palette.accent);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.2_f32, palette.text);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(7);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    ctx.set_style(style);
}

/// Renders a crisp vector status dot + colored label (avoids missing Unicode `●` glyph boxes).
fn status_dot_label(ui: &mut egui::Ui, color: egui::Color32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.2, color);
    ui.colored_label(color, text);
}

#[derive(Clone, Copy)]
enum WindowButtonKind {
    Minimize,
    Maximize,
    Close,
}

/// Draws a GNOME Adwaita-style circular window control button (`—`, `□`, `×`).
fn draw_adwaita_window_button(
    ui: &mut egui::Ui,
    center: egui::Pos2,
    kind: WindowButtonKind,
    palette: &AdwaitaPalette,
) -> egui::Response {
    let diameter = 24.0;
    let rect = egui::Rect::from_center_size(center, egui::vec2(diameter, diameter));
    let id = ui.id().with(match kind {
        WindowButtonKind::Minimize => "csd_min",
        WindowButtonKind::Maximize => "csd_max",
        WindowButtonKind::Close => "csd_close",
    });
    let resp = ui.interact(rect, id, egui::Sense::click());
    let bg = if resp.hovered() || resp.is_pointer_button_down_on() {
        palette.btn_circle_hover
    } else {
        palette.btn_circle
    };
    let painter = ui.painter();
    painter.circle_filled(center, diameter * 0.5, bg);

    let stroke = egui::Stroke::new(1.6_f32, palette.text);
    match kind {
        WindowButtonKind::Minimize => {
            painter.line_segment(
                [
                    egui::pos2(center.x - 4.0, center.y + 2.5),
                    egui::pos2(center.x + 4.0, center.y + 2.5),
                ],
                stroke,
            );
        }
        WindowButtonKind::Maximize => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(8.0, 8.0)),
                1.0,
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        WindowButtonKind::Close => {
            let d = 3.8;
            painter.line_segment(
                [
                    egui::pos2(center.x - d, center.y - d),
                    egui::pos2(center.x + d, center.y + d),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(center.x + d, center.y - d),
                    egui::pos2(center.x - d, center.y + d),
                ],
                stroke,
            );
        }
    }
    resp
}

/// Draws the three Adwaita window controls at the top-right of a header rect and returns
/// `(minimize_clicked, maximize_clicked, close_clicked)`.
fn draw_window_controls(
    ui: &mut egui::Ui,
    header_rect: egui::Rect,
    palette: &AdwaitaPalette,
) -> (bool, bool, bool) {
    let cy = header_rect.center().y;
    let close_x = header_rect.right() - 20.0;
    let max_x = close_x - 32.0;
    let min_x = max_x - 32.0;

    let min_clicked =
        draw_adwaita_window_button(ui, egui::pos2(min_x, cy), WindowButtonKind::Minimize, palette)
            .clicked();
    let max_clicked =
        draw_adwaita_window_button(ui, egui::pos2(max_x, cy), WindowButtonKind::Maximize, palette)
            .clicked();
    let close_clicked =
        draw_adwaita_window_button(ui, egui::pos2(close_x, cy), WindowButtonKind::Close, palette)
            .clicked();

    (min_clicked, max_clicked, close_clicked)
}

fn adwaita_card_frame(palette: &AdwaitaPalette) -> egui::Frame {
    egui::Frame::NONE
        .fill(palette.card_bg)
        .stroke(egui::Stroke::new(1.0_f32, palette.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
}

// ============================================================================
// Dock-Anchor Browser Preview Window (`DockPreviewApp`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockWindowState {
    Warmup,
    Minimizing,
    Minimized,
    Visible,
}

/// Lightweight Dock-anchor window rendering a sleek generic Chrome + Gmail browser preview
/// matching the system's GNOME Adwaita light/dark theme and rounded corners.
struct DockPreviewApp {
    bridge: UiBridge,
    palette: AdwaitaPalette,
    cfg: AppConfig,
    has_local_tokens: bool,
    allow_close: bool,
    warmup_frames: u8,
    dock_state: DockWindowState,
    last_auto_open: Option<Instant>,
    last_title_unread: Option<u32>,
}

impl DockPreviewApp {
    fn new(bridge: UiBridge, palette: AdwaitaPalette) -> Self {
        let cfg = load_config().unwrap_or_default();
        let has_local_tokens = load_tokens().ok().flatten().is_some();

        Self {
            bridge,
            palette,
            cfg,
            has_local_tokens,
            allow_close: false,
            warmup_frames: 0,
            dock_state: DockWindowState::Warmup,
            last_auto_open: None,
            last_title_unread: None,
        }
    }

    fn handle_directives(&mut self, ctx: &egui::Context) {
        for directive in self.bridge.drain_directives() {
            match directive {
                WindowDirective::ConfigReloaded => {
                    self.cfg = load_config().unwrap_or_default();
                    self.has_local_tokens = load_tokens().ok().flatten().is_some();
                }
                WindowDirective::StatusUpdated { unread_count } => {
                    if self.last_title_unread != Some(unread_count) {
                        self.last_title_unread = Some(unread_count);
                        let title = if unread_count > 0 {
                            format!("Gmail Notifier ({unread_count})")
                        } else {
                            "Gmail Notifier".to_string()
                        };
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
                    }
                }
                WindowDirective::Quit => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn minimize_now(&mut self, ctx: &egui::Context) {
        self.dock_state = DockWindowState::Minimizing;
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    fn paint_chrome_gmail_preview(&mut self, ctx: &egui::Context) {
        let st = self.bridge.status_snapshot();
        let dark = self.palette.dark;

        // Chrome + Gmail Light/Dark colors matching GNOME's active theme
        let tab_bar_bg = if dark {
            egui::Color32::from_rgb(32, 33, 36)
        } else {
            egui::Color32::from_rgb(222, 225, 230)
        };
        let active_tab_bg = if dark {
            egui::Color32::from_rgb(53, 54, 58)
        } else {
            egui::Color32::from_rgb(255, 255, 255)
        };
        let omnibox_bg = if dark {
            egui::Color32::from_rgb(32, 33, 36)
        } else {
            egui::Color32::from_rgb(241, 243, 244)
        };
        let gmail_bg = if dark {
            egui::Color32::from_rgb(24, 25, 28)
        } else {
            egui::Color32::from_rgb(246, 248, 252)
        };
        let search_bg = if dark {
            egui::Color32::from_rgb(41, 42, 46)
        } else {
            egui::Color32::from_rgb(234, 241, 251)
        };
        let inbox_pill_bg = if dark {
            egui::Color32::from_rgb(57, 68, 87)
        } else {
            egui::Color32::from_rgb(211, 227, 253)
        };
        let inbox_card_bg = if dark {
            egui::Color32::from_rgb(33, 35, 39)
        } else {
            egui::Color32::from_rgb(255, 255, 255)
        };
        let row_primary = if dark {
            egui::Color32::from_rgb(56, 59, 66)
        } else {
            egui::Color32::from_rgb(218, 222, 228)
        };
        let row_secondary = if dark {
            egui::Color32::from_rgb(46, 49, 55)
        } else {
            egui::Color32::from_rgb(236, 239, 243)
        };
        let fg = self.palette.text;
        let muted = self.palette.muted;

        let outer_frame = egui::Frame::NONE
            .fill(tab_bar_bg)
            .corner_radius(egui::CornerRadius::same(12))
            .stroke(egui::Stroke::new(1.0_f32, self.palette.border));

        egui::CentralPanel::default()
            .frame(outer_frame)
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let painter = ui.painter().clone();

                // === 1. CHROME TAB BAR (acts as draggable Adwaita CSD header) ===
                let tab_bar_h = 38.0;
                let tab_bar =
                    egui::Rect::from_min_size(full.min, egui::vec2(full.width(), tab_bar_h));
                let drag_rect = egui::Rect::from_min_max(
                    tab_bar.min,
                    egui::pos2(tab_bar.right() - 108.0, tab_bar.bottom()),
                );
                let drag_resp = ui.interact(
                    drag_rect,
                    ui.id().with("chrome_drag"),
                    egui::Sense::click_and_drag(),
                );
                if drag_resp.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                // Active browser tab
                let tab_rect = egui::Rect::from_min_size(
                    egui::pos2(full.left() + 12.0, full.top() + 8.0),
                    egui::vec2(178.0, tab_bar_h - 8.0),
                );
                painter.rect_filled(
                    tab_rect,
                    egui::CornerRadius {
                        nw: 8,
                        ne: 8,
                        sw: 0,
                        se: 0,
                    },
                    active_tab_bg,
                );
                paint_mini_envelope(
                    &painter,
                    egui::Rect::from_center_size(
                        egui::pos2(tab_rect.left() + 18.0, tab_rect.center().y),
                        egui::vec2(14.0, 10.0),
                    ),
                );
                let tab_label = if st.unread_count > 0 {
                    format!("Inbox ({}) - Gmail", st.unread_count)
                } else {
                    "Inbox - Gmail".to_string()
                };
                painter.text(
                    egui::pos2(tab_rect.left() + 32.0, tab_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    tab_label,
                    egui::FontId::proportional(11.5),
                    fg,
                );
                painter.text(
                    egui::pos2(tab_rect.right() + 14.0, tab_rect.center().y),
                    egui::Align2::CENTER_CENTER,
                    "+",
                    egui::FontId::proportional(15.0),
                    muted,
                );

                // Adwaita circular window controls on right of tab bar
                let (min_c, max_c, close_c) = draw_window_controls(ui, tab_bar, &self.palette);
                if min_c || close_c {
                    self.minimize_now(ctx);
                }
                if max_c {
                    let is_max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_max));
                }

                // === 2. CHROME ADDRESS BAR ===
                let addr_bar_h = 34.0;
                let addr_bar = egui::Rect::from_min_size(
                    egui::pos2(full.left() + 1.0, tab_bar.bottom()),
                    egui::vec2(full.width() - 2.0, addr_bar_h),
                );
                painter.rect_filled(addr_bar, 0.0, active_tab_bg);

                // Vector Back / Forward / Reload glyphs (avoids missing Unicode glyphs)
                let nav_y = addr_bar.center().y;
                let nav_stroke = egui::Stroke::new(1.4_f32, muted);
                // Back arrow
                let bx = addr_bar.left() + 18.0;
                painter.line_segment([egui::pos2(bx - 4.0, nav_y), egui::pos2(bx + 4.0, nav_y)], nav_stroke);
                painter.line_segment([egui::pos2(bx - 4.0, nav_y), egui::pos2(bx - 0.5, nav_y - 3.5)], nav_stroke);
                painter.line_segment([egui::pos2(bx - 4.0, nav_y), egui::pos2(bx - 0.5, nav_y + 3.5)], nav_stroke);
                // Forward arrow
                let fx = addr_bar.left() + 38.0;
                painter.line_segment([egui::pos2(fx - 4.0, nav_y), egui::pos2(fx + 4.0, nav_y)], nav_stroke);
                painter.line_segment([egui::pos2(fx + 4.0, nav_y), egui::pos2(fx + 0.5, nav_y - 3.5)], nav_stroke);
                painter.line_segment([egui::pos2(fx + 4.0, nav_y), egui::pos2(fx + 0.5, nav_y + 3.5)], nav_stroke);
                // Reload circle
                let rx = addr_bar.left() + 58.0;
                painter.circle_stroke(egui::pos2(rx, nav_y), 4.0, nav_stroke);

                let omni = egui::Rect::from_min_max(
                    egui::pos2(addr_bar.left() + 86.0, addr_bar.top() + 5.0),
                    egui::pos2(addr_bar.right() - 16.0, addr_bar.bottom() - 5.0),
                );
                painter.rect_filled(omni, 12.0, omnibox_bg);
                painter.text(
                    egui::pos2(omni.left() + 12.0, omni.center().y),
                    egui::Align2::LEFT_CENTER,
                    "https://mail.google.com/mail/u/0/#inbox",
                    egui::FontId::proportional(11.0),
                    muted,
                );

                // === 3. GMAIL WEB CONTENT AREA ===
                let body = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 1.0, addr_bar.bottom()),
                    egui::pos2(full.right() - 1.0, full.bottom() - 1.0),
                );
                painter.rect_filled(
                    body,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 11,
                        se: 11,
                    },
                    gmail_bg,
                );

                let gmail_hdr_h = 40.0;
                let gmail_hdr =
                    egui::Rect::from_min_size(body.min, egui::vec2(body.width(), gmail_hdr_h));
                paint_mini_envelope(
                    &painter,
                    egui::Rect::from_center_size(
                        egui::pos2(gmail_hdr.left() + 26.0, gmail_hdr.center().y),
                        egui::vec2(22.0, 16.0),
                    ),
                );
                painter.text(
                    egui::pos2(gmail_hdr.left() + 44.0, gmail_hdr.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Gmail",
                    egui::FontId::proportional(16.0),
                    fg,
                );
                let search_pill = egui::Rect::from_min_max(
                    egui::pos2(gmail_hdr.left() + 112.0, gmail_hdr.top() + 7.0),
                    egui::pos2(gmail_hdr.right() - 18.0, gmail_hdr.bottom() - 7.0),
                );
                painter.rect_filled(search_pill, 13.0, search_bg);
                painter.text(
                    egui::pos2(search_pill.left() + 14.0, search_pill.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Search mail",
                    egui::FontId::proportional(11.5),
                    muted,
                );

                // Left sidebar
                let sidebar_w = 104.0;
                let content_top = gmail_hdr.bottom() + 4.0;
                let compose_pill = egui::Rect::from_min_size(
                    egui::pos2(body.left() + 10.0, content_top + 4.0),
                    egui::vec2(sidebar_w - 20.0, 28.0),
                );
                painter.rect_filled(
                    compose_pill,
                    10.0,
                    egui::Color32::from_rgb(194, 231, 255),
                );
                painter.text(
                    compose_pill.center(),
                    egui::Align2::CENTER_CENTER,
                    "Compose",
                    egui::FontId::proportional(11.5),
                    egui::Color32::from_rgb(16, 32, 48),
                );

                let inbox_pill = egui::Rect::from_min_size(
                    egui::pos2(body.left() + 8.0, compose_pill.bottom() + 12.0),
                    egui::vec2(sidebar_w - 14.0, 24.0),
                );
                painter.rect_filled(inbox_pill, 12.0, inbox_pill_bg);
                painter.text(
                    egui::pos2(inbox_pill.left() + 12.0, inbox_pill.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Inbox",
                    egui::FontId::proportional(11.5),
                    fg,
                );
                if st.unread_count > 0 {
                    painter.text(
                        egui::pos2(inbox_pill.right() - 10.0, inbox_pill.center().y),
                        egui::Align2::RIGHT_CENTER,
                        st.unread_count.to_string(),
                        egui::FontId::proportional(11.0),
                        fg,
                    );
                }

                for (idx, label) in ["Starred", "Sent", "Drafts"].iter().enumerate() {
                    let y = inbox_pill.bottom() + 14.0 + idx as f32 * 22.0;
                    painter.text(
                        egui::pos2(body.left() + 20.0, y),
                        egui::Align2::LEFT_CENTER,
                        *label,
                        egui::FontId::proportional(11.0),
                        muted,
                    );
                }

                // Main inbox card
                let inbox_card = egui::Rect::from_min_max(
                    egui::pos2(body.left() + sidebar_w + 4.0, content_top),
                    egui::pos2(body.right() - 12.0, body.bottom() - 12.0),
                );
                painter.rect_filled(inbox_card, 12.0, inbox_card_bg);
                if !dark {
                    painter.rect_stroke(
                        inbox_card,
                        12.0,
                        egui::Stroke::new(1.0_f32, self.palette.divider),
                        egui::StrokeKind::Inside,
                    );
                }

                for i in 0..4 {
                    let row_y = inbox_card.top() + 16.0 + i as f32 * 24.0;
                    if row_y + 12.0 > inbox_card.bottom() - 56.0 {
                        break;
                    }
                    let row_rect = egui::Rect::from_min_max(
                        egui::pos2(inbox_card.left() + 14.0, row_y),
                        egui::pos2(inbox_card.right() - 14.0, row_y + 10.0),
                    );
                    let w1 = (row_rect.width() * 0.24).min(80.0);
                    let w2 = row_rect.width() * (0.48 + (i % 2) as f32 * 0.14);
                    painter.rect_filled(
                        egui::Rect::from_min_size(row_rect.min, egui::vec2(w1, 8.0)),
                        4.0,
                        row_primary,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(row_rect.left() + w1 + 14.0, row_rect.top()),
                            egui::vec2(w2.min(row_rect.width() - w1 - 20.0), 8.0),
                        ),
                        4.0,
                        row_secondary,
                    );
                }

                let action_area = egui::Rect::from_min_max(
                    egui::pos2(inbox_card.left() + 14.0, inbox_card.bottom() - 44.0),
                    egui::pos2(inbox_card.right() - 14.0, inbox_card.bottom() - 10.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(action_area), |ui| {
                    ui.horizontal_centered(|ui| {
                        if ui.button("Open Gmail in Browser").clicked() {
                            let _ = open::that(GMAIL_WEB_URL);
                            self.minimize_now(ctx);
                        }
                        if ui.button("Settings...").clicked() {
                            let _ = self.bridge.cmd_tx.send(DaemonCommand::ShowSettings);
                            self.minimize_now(ctx);
                        }
                    });
                });
            });
    }
}

fn paint_mini_envelope(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(236, 236, 236));
    let bar_w = (rect.width() * 0.18).max(2.0);
    let red_bar = egui::Color32::from_rgb(217, 68, 54);
    let red_flap = egui::Color32::from_rgb(234, 84, 68);
    painter.rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(bar_w, rect.height())),
        1.0,
        red_bar,
    );
    painter.rect_filled(
        egui::Rect::from_min_size(
            egui::pos2(rect.right() - bar_w, rect.top()),
            egui::vec2(bar_w, rect.height()),
        ),
        1.0,
        red_bar,
    );
    let stroke = egui::Stroke::new((rect.height() * 0.18).max(1.5), red_flap);
    let tip = egui::pos2(rect.center().x, rect.top() + rect.height() * 0.58);
    painter.line_segment([egui::pos2(rect.left() + 1.5, rect.top() + 1.5), tip], stroke);
    painter.line_segment([egui::pos2(rect.right() - 1.5, rect.top() + 1.5), tip], stroke);
}

impl eframe::App for DockPreviewApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_directives(ctx);

        // Render 2 full frames first so GNOME Mutter captures a crisp Chrome+Gmail thumbnail
        // before minimizing into the Dock.
        if self.dock_state == DockWindowState::Warmup {
            self.warmup_frames = self.warmup_frames.saturating_add(1);
            if self.warmup_frames >= 3 {
                self.minimize_now(ctx);
            } else {
                ctx.request_repaint();
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.minimize_now(ctx);
        }

        let is_focused = ctx.input(|i| i.viewport().focused.unwrap_or(false));
        let is_minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));

        match self.dock_state {
            DockWindowState::Warmup => {}
            DockWindowState::Minimizing => {
                if !is_focused || is_minimized {
                    self.dock_state = DockWindowState::Minimized;
                }
            }
            DockWindowState::Minimized => {
                if is_focused {
                    if self.cfg.open_gmail_on_dock_click && self.has_local_tokens {
                        let cooldown_ok = self
                            .last_auto_open
                            .map(|t| t.elapsed() >= Duration::from_millis(1500))
                            .unwrap_or(true);
                        if cooldown_ok {
                            self.last_auto_open = Some(Instant::now());
                            let _ = open::that(GMAIL_WEB_URL);
                        }
                        self.minimize_now(ctx);
                    } else {
                        self.dock_state = DockWindowState::Visible;
                    }
                }
            }
            DockWindowState::Visible => {
                if is_minimized {
                    self.dock_state = DockWindowState::Minimized;
                }
            }
        }

        if self.dock_state == DockWindowState::Visible {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        self.paint_chrome_gmail_preview(ctx);
    }
}

// ============================================================================
// Dedicated Settings Dialog (`--settings-dialog`) with GNOME Adwaita CSD
// ============================================================================

enum UiAsyncEvent {
    OAuthSuccess(String),
    OAuthError(String),
}

struct SettingsDialogApp {
    live_status: Arc<Mutex<DaemonStatus>>,
    palette: AdwaitaPalette,
    cfg: AppConfig,
    show_secret: bool,
    json_import_input: String,
    show_json_import: bool,
    show_advanced: bool,
    oauth_in_progress: bool,
    status_banner: Option<(bool, String)>,
    events: Arc<Mutex<Vec<UiAsyncEvent>>>,
    has_local_tokens: bool,
    local_email: Option<String>,
    desktop_status: DesktopIntegrationStatus,
    waiting_check_prev_seq: Option<u64>,
}

impl SettingsDialogApp {
    fn new(live_status: Arc<Mutex<DaemonStatus>>, palette: AdwaitaPalette) -> Self {
        let cfg = load_config().unwrap_or_default();
        let tokens = load_tokens().unwrap_or(None);
        let has_local_tokens = tokens.is_some();
        let local_email = tokens.and_then(|t| t.account_email);

        Self {
            live_status,
            palette,
            cfg,
            show_secret: false,
            json_import_input: String::new(),
            show_json_import: false,
            show_advanced: false,
            oauth_in_progress: false,
            status_banner: None,
            events: Arc::new(Mutex::new(Vec::new())),
            has_local_tokens,
            local_email,
            desktop_status: integration::inspect_integration(),
            waiting_check_prev_seq: None,
        }
    }

    fn status_snapshot(&self) -> DaemonStatus {
        self.live_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn send_ipc(&self, cmd: DaemonCommand) {
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            match cmd {
                DaemonCommand::CheckNow => {
                    let _ = rt.block_on(call_daemon_bool("CheckNow"));
                }
                DaemonCommand::ReloadConfig => {
                    let _ = rt.block_on(call_daemon_bool("ReloadConfig"));
                }
                DaemonCommand::ShowSettings => {
                    let _ = rt.block_on(call_daemon_bool("ShowSettings"));
                }
                DaemonCommand::OpenGmail => {
                    let _ = rt.block_on(call_daemon_bool("OpenGmail"));
                }
                DaemonCommand::TestNotification { play_sound } => {
                    let _ = rt.block_on(call_daemon_test_notification(play_sound));
                }
                DaemonCommand::Quit => {
                    let _ = rt.block_on(call_daemon_bool("Quit"));
                }
            }
        });
    }

    fn drain_events(&mut self) {
        let pending = {
            let Ok(mut guard) = self.events.lock() else {
                return;
            };
            std::mem::take(&mut *guard)
        };

        for ev in pending {
            match ev {
                UiAsyncEvent::OAuthSuccess(email) => {
                    self.oauth_in_progress = false;
                    self.has_local_tokens = true;
                    self.local_email = Some(email.clone());
                    self.status_banner = Some((
                        true,
                        format!("Signed in as {email}! Monitoring started."),
                    ));
                }
                UiAsyncEvent::OAuthError(err) => {
                    self.oauth_in_progress = false;
                    self.status_banner = Some((false, format!("Google sign-in error: {err}")));
                }
            }
        }
    }

    fn save_and_notify_daemon(&mut self) {
        self.cfg.poll_interval_secs = self.cfg.sanitized_poll_interval();
        match save_config(&self.cfg) {
            Ok(()) => {
                self.send_ipc(DaemonCommand::ReloadConfig);
                self.status_banner = Some((true, "Settings saved.".into()));
            }
            Err(err) => {
                self.status_banner = Some((false, format!("Failed to save settings: {err}")));
            }
        }
    }

    fn start_oauth_flow(&mut self, ctx: egui::Context) {
        if !self.cfg.has_oauth_client() {
            self.status_banner = Some((
                false,
                "Please enter your Client ID first (or import credentials.json).".into(),
            ));
            return;
        }
        if let Err(err) = save_config(&self.cfg) {
            self.status_banner = Some((false, format!("Failed to save config: {err}")));
            return;
        }

        self.oauth_in_progress = true;
        self.status_banner = Some((
            true,
            "Browser opened: complete Google sign-in to authorize the app…".into(),
        ));

        let cfg = self.cfg.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            match rt.block_on(run_oauth_login(&cfg)) {
                Ok(tokens) => {
                    let _ = rt.block_on(call_daemon_bool("ReloadConfig"));
                    let email = tokens
                        .account_email
                        .unwrap_or_else(|| "Google account".into());
                    if let Ok(mut guard) = events.lock() {
                        guard.push(UiAsyncEvent::OAuthSuccess(email));
                    }
                }
                Err(err) => {
                    if let Ok(mut guard) = events.lock() {
                        guard.push(UiAsyncEvent::OAuthError(err.to_string()));
                    }
                }
            }
            ctx.request_repaint();
        });
    }

    fn disconnect_account(&mut self) {
        if let Err(err) = delete_tokens() {
            self.status_banner = Some((false, format!("Failed to sign out: {err}")));
            return;
        }
        self.has_local_tokens = false;
        self.local_email = None;
        self.send_ipc(DaemonCommand::ReloadConfig);
        self.status_banner = Some((true, "Account disconnected.".into()));
    }
}

impl eframe::App for SettingsDialogApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        ctx.request_repaint_after(Duration::from_millis(500));

        let st = self.status_snapshot();

        if let Some(prev_seq) = self.waiting_check_prev_seq {
            if !st.is_checking && st.check_seq != prev_seq {
                self.waiting_check_prev_seq = None;
                if let Some(err) = &st.last_error {
                    self.status_banner = Some((false, format!("Check failed: {err}")));
                } else if let Some(ts) = &st.last_check {
                    self.status_banner = Some((
                        true,
                        format!("Check completed at {ts} ({} unread).", st.unread_count),
                    ));
                } else {
                    self.status_banner = None;
                }
            }
        }

        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let corner_radius = if is_maximized { 0 } else { 12 };

        let window_frame = egui::Frame::NONE
            .fill(self.palette.window_bg)
            .corner_radius(egui::CornerRadius::same(corner_radius))
            .stroke(egui::Stroke::new(1.0_f32, self.palette.border));

        egui::CentralPanel::default()
            .frame(window_frame)
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let header_h = 44.0;
                let header_rect =
                    egui::Rect::from_min_size(full.min, egui::vec2(full.width(), header_h));

                // Adwaita HeaderBar background + subtle bottom divider
                let painter = ui.painter().clone();
                painter.rect_filled(
                    header_rect,
                    egui::CornerRadius {
                        nw: corner_radius,
                        ne: corner_radius,
                        sw: 0,
                        se: 0,
                    },
                    self.palette.header_bg,
                );
                painter.line_segment(
                    [
                        egui::pos2(header_rect.left() + 1.0, header_rect.bottom()),
                        egui::pos2(header_rect.right() - 1.0, header_rect.bottom()),
                    ],
                    egui::Stroke::new(1.0_f32, self.palette.divider),
                );

                // Drag & double-click area on HeaderBar
                let drag_rect = egui::Rect::from_min_max(
                    header_rect.min,
                    egui::pos2(header_rect.right() - 108.0, header_rect.bottom()),
                );
                let drag_resp = ui.interact(
                    drag_rect,
                    ui.id().with("settings_drag"),
                    egui::Sense::click_and_drag(),
                );
                if drag_resp.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag_resp.double_clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
                }

                // Centered Adwaita HeaderBar title
                painter.text(
                    header_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Gmail Notifier",
                    egui::FontId::proportional(14.5),
                    self.palette.text,
                );

                // Right-aligned circular Adwaita window controls
                let (min_c, max_c, close_c) = draw_window_controls(ui, header_rect, &self.palette);
                if min_c {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                if max_c {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
                }
                if close_c {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }

                // Subtle bottom-right resize grip when not maximized
                if !is_maximized {
                    let grip_rect = egui::Rect::from_min_max(
                        egui::pos2(full.right() - 14.0, full.bottom() - 14.0),
                        full.max,
                    );
                    let grip_resp = ui.interact(
                        grip_rect,
                        ui.id().with("resize_se"),
                        egui::Sense::drag(),
                    );
                    if grip_resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                    }
                    if grip_resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                            egui::ResizeDirection::SouthEast,
                        ));
                    }
                }

                // Pinned bottom action bar (never covered by scrollbar)
                let footer_h = 56.0;
                let footer_top = full.bottom() - footer_h;
                painter.line_segment(
                    [
                        egui::pos2(full.left() + 1.0, footer_top),
                        egui::pos2(full.right() - 1.0, footer_top),
                    ],
                    egui::Stroke::new(1.0_f32, self.palette.divider),
                );

                // Scrollable Settings content between HeaderBar and Footer
                let content_rect = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 16.0, header_rect.bottom() + 10.0),
                    egui::pos2(full.right() - 16.0, footer_top - 8.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new("Another Gmail Notifier for Linux")
                                .color(self.palette.muted)
                                .small(),
                        );
                        ui.add_space(6.0);

                        // === LIVE STATUS SECTION ===
                        adwaita_card_frame(&self.palette).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.strong("Current Status");
                            ui.add_space(4.0);

                            let email_label = st
                                .account_email
                                .as_deref()
                                .or(self.local_email.as_deref())
                                .unwrap_or("No account connected");
                            ui.horizontal(|ui| {
                                let (dot_color, text) = if st.authenticated && st.last_error.is_none()
                                {
                                    (egui::Color32::from_rgb(38, 162, 105), "Running")
                                } else if st.last_error.is_some() {
                                    (egui::Color32::from_rgb(229, 165, 10), "Error")
                                } else {
                                    (self.palette.muted, "Waiting for sign-in")
                                };
                                status_dot_label(ui, dot_color, text);
                                ui.separator();
                                ui.label(email_label);
                            });

                            ui.horizontal(|ui| {
                                let badge_color = if st.unread_count > 0 {
                                    egui::Color32::from_rgb(224, 27, 36)
                                } else {
                                    self.palette.muted
                                };
                                let unread_text = if st.unread_count == 1 {
                                    "1 unread email".to_string()
                                } else {
                                    format!("{} unread emails", st.unread_count)
                                };
                                ui.colored_label(
                                    badge_color,
                                    egui::RichText::new(unread_text).strong(),
                                );
                                if let Some(ts) = &st.last_check {
                                    ui.separator();
                                    ui.label(
                                        egui::RichText::new(format!("Last check: {ts}"))
                                            .color(self.palette.muted)
                                            .small(),
                                    );
                                }
                            });

                            if let Some(err) = &st.last_error {
                                ui.colored_label(
                                    egui::Color32::from_rgb(198, 70, 0),
                                    egui::RichText::new(format!("Details: {err}")).small(),
                                );
                            }

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui.button("Open Gmail").clicked() {
                                    let _ = open::that(GMAIL_WEB_URL);
                                }
                                if ui
                                    .add_enabled(
                                        !st.is_checking,
                                        egui::Button::new(if st.is_checking {
                                            "Checking..."
                                        } else {
                                            "Check now"
                                        }),
                                    )
                                    .clicked()
                                {
                                    self.waiting_check_prev_seq = Some(st.check_seq);
                                    self.send_ipc(DaemonCommand::CheckNow);
                                    self.status_banner =
                                        Some((true, "Checking for new mail...".into()));
                                }
                                if ui.button("Quit app").clicked() {
                                    self.send_ipc(DaemonCommand::Quit);
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            });
                        });

                        ui.add_space(8.0);

                        // === GOOGLE ACCOUNT (OAUTH2) SECTION ===
                        adwaita_card_frame(&self.palette).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.strong("Google Account (Gmail API OAuth2)");
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(
                                    "Create a 'Desktop app' OAuth2 client in Google Cloud Console (with Gmail API enabled) and paste your credentials below.",
                                )
                                .color(self.palette.muted)
                                .small(),
                            );
                            ui.add_space(4.0);

                            if ui
                                .link(if self.show_json_import {
                                    "[-] Hide quick credentials.json import"
                                } else {
                                    "[+] Import by pasting credentials.json contents"
                                })
                                .clicked()
                            {
                                self.show_json_import = !self.show_json_import;
                            }

                            if self.show_json_import {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.json_import_input)
                                        .desired_rows(4)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Paste the contents of client_secret_*.json downloaded from Google Cloud..."),
                                );
                                if ui.button("Extract Client ID & Secret").clicked() {
                                    match parse_google_credentials_json(&self.json_import_input) {
                                        Ok((id, secret)) => {
                                            self.cfg.client_id = id;
                                            self.cfg.client_secret = secret;
                                            self.json_import_input.clear();
                                            self.show_json_import = false;
                                            self.status_banner = Some((
                                                true,
                                                "Credentials imported! Now click 'Sign in with Google'.".into(),
                                            ));
                                        }
                                        Err(err) => {
                                            self.status_banner = Some((false, err.to_string()));
                                        }
                                    }
                                }
                                ui.add_space(6.0);
                            }

                            egui::Grid::new("oauth_grid")
                                .num_columns(2)
                                .spacing([8.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label("Client ID:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.cfg.client_id)
                                            .desired_width(370.0)
                                            .hint_text("xxxx.apps.googleusercontent.com"),
                                    );
                                    ui.end_row();

                                    ui.label("Client Secret:");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.cfg.client_secret)
                                                .password(!self.show_secret)
                                                .desired_width(305.0)
                                                .hint_text("GOCSPX-..."),
                                        );
                                        if ui
                                            .button(if self.show_secret { "Hide" } else { "Show" })
                                            .clicked()
                                        {
                                            self.show_secret = !self.show_secret;
                                        }
                                    });
                                    ui.end_row();
                                });

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let login_btn = ui.add_enabled(
                                    !self.oauth_in_progress,
                                    egui::Button::new(if self.oauth_in_progress {
                                        "Waiting for browser..."
                                    } else if self.has_local_tokens {
                                        "Re-authenticate with Google"
                                    } else {
                                        "Sign in with Google (Browser)"
                                    }),
                                );
                                if login_btn.clicked() {
                                    self.start_oauth_flow(ctx.clone());
                                }

                                if self.has_local_tokens && ui.button("Disconnect").clicked() {
                                    self.disconnect_account();
                                }
                            });
                        });

                        ui.add_space(8.0);

                        // === PREFERENCES SECTION ===
                        adwaita_card_frame(&self.palette).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.strong("Preferences");
                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                ui.label("Check for new emails every:");
                                ui.add(
                                    egui::DragValue::new(&mut self.cfg.poll_interval_secs)
                                        .range(10..=3600)
                                        .suffix(" s"),
                                );
                            });

                            ui.checkbox(
                                &mut self.cfg.primary_inbox_only,
                                "Only monitor Primary inbox (ignore Promotions, Social & Updates)",
                            );
                            ui.checkbox(
                                &mut self.cfg.notifications_enabled,
                                "Show desktop notifications when new emails arrive",
                            );
                            ui.checkbox(
                                &mut self.cfg.play_sound,
                                "Play default system notification sound",
                            );
                            ui.checkbox(
                                &mut self.cfg.show_snippet,
                                "Include message preview snippet in notifications",
                            );
                            ui.checkbox(
                                &mut self.cfg.open_gmail_on_dock_click,
                                "Open Gmail directly in browser when clicking the Dock icon",
                            );
                            if self.cfg.open_gmail_on_dock_click {
                                ui.label(
                                    egui::RichText::new(
                                        "Tip: use Tray > Settings or right-click the Dock icon > Settings to reopen this window.",
                                    )
                                    .color(self.palette.muted)
                                    .small(),
                                );
                            }

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui.button("Test notification & sound").clicked() {
                                    self.send_ipc(DaemonCommand::TestNotification {
                                        play_sound: self.cfg.play_sound,
                                    });
                                }
                                ui.add_space(6.0);
                                if ui
                                    .link(if self.show_advanced {
                                        "[-] Hide advanced options"
                                    } else {
                                        "[+] Advanced options (Desktop ID)"
                                    })
                                    .clicked()
                                {
                                    self.show_advanced = !self.show_advanced;
                                }
                            });

                            if self.show_advanced {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label("Desktop ID:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.cfg.desktop_id)
                                            .desired_width(260.0),
                                    );
                                });
                            }
                        });

                        ui.add_space(8.0);

                        // === DESKTOP & DOCK INTEGRATION SECTION ===
                        adwaita_card_frame(&self.palette).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.strong("Desktop & Dock Integration");
                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                let (dot_color, text) = if let Some(ext) =
                                    &self.desktop_status.managed_by_external
                                {
                                    (
                                        egui::Color32::from_rgb(38, 162, 105),
                                        format!("Managed externally ({ext})"),
                                    )
                                } else if self.desktop_status.self_installed {
                                    (
                                        egui::Color32::from_rgb(38, 162, 105),
                                        "Integrated with Dock & App Menu".to_string(),
                                    )
                                } else {
                                    (
                                        self.palette.muted,
                                        "Not integrated (use Gear Lever or install below)"
                                            .to_string(),
                                    )
                                };
                                status_dot_label(ui, dot_color, &text);
                                if self.desktop_status.running_as_flatpak {
                                    ui.separator();
                                    ui.label(
                                        egui::RichText::new("Flatpak")
                                            .color(self.palette.muted)
                                            .small(),
                                    );
                                } else if self.desktop_status.running_as_appimage {
                                    ui.separator();
                                    ui.label(
                                        egui::RichText::new("AppImage")
                                            .color(self.palette.muted)
                                            .small(),
                                    );
                                }
                            });

                            ui.add_space(4.0);

                            if !self.desktop_status.running_as_flatpak {
                                let mut autostart = self.desktop_status.autostart_enabled;
                                if ui
                                    .checkbox(&mut autostart, "Start automatically on login")
                                    .changed()
                                {
                                    match integration::set_autostart(autostart) {
                                        Ok(()) => {
                                            self.desktop_status = integration::inspect_integration();
                                            let msg = if autostart {
                                                "Autostart on login enabled."
                                            } else {
                                                "Autostart on login disabled."
                                            };
                                            self.status_banner = Some((true, msg.into()));
                                        }
                                        Err(err) => {
                                            self.status_banner = Some((false, err));
                                        }
                                    }
                                }
                            }

                            if self.desktop_status.managed_by_external.is_none() {
                                ui.checkbox(
                                    &mut self.cfg.auto_integrate_desktop,
                                    "Automatically keep Dock .desktop entry synced on startup",
                                );

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Install / update Dock entry").clicked() {
                                        self.cfg.auto_integrate_desktop = true;
                                        let _ = save_config(&self.cfg);
                                        match integration::install_desktop_integration() {
                                            Ok(st) => {
                                                self.desktop_status = st;
                                                self.status_banner = Some((
                                                    true,
                                                    "Dock entry and icon installed! You can now pin Gmail Notifier to your Dock.".into(),
                                                ));
                                            }
                                            Err(err) => {
                                                self.status_banner = Some((false, err));
                                            }
                                        }
                                    }

                                    if self.desktop_status.self_installed
                                        && ui.button("Remove integration").clicked()
                                    {
                                        self.cfg.auto_integrate_desktop = false;
                                        let _ = save_config(&self.cfg);
                                        match integration::uninstall_desktop_integration() {
                                            Ok(()) => {
                                                self.desktop_status =
                                                    integration::inspect_integration();
                                                self.status_banner = Some((
                                                    true,
                                                    "Desktop entry, icon, and autostart removed."
                                                        .into(),
                                                ));
                                            }
                                            Err(err) => {
                                                self.status_banner = Some((false, err));
                                            }
                                        }
                                    }
                                });
                            } else {
                                ui.label(
                                    egui::RichText::new(
                                        "Dock badge is automatically bound to your Gear Lever / external desktop entry.",
                                    )
                                    .color(self.palette.muted)
                                    .small(),
                                );
                            }
                        });

                        if let Some((ok, msg)) = &self.status_banner {
                            ui.add_space(8.0);
                            let color = if *ok {
                                egui::Color32::from_rgb(38, 162, 105)
                            } else {
                                egui::Color32::from_rgb(224, 27, 36)
                            };
                            ui.colored_label(color, msg);
                        }
                    });
                });

                // Pinned footer buttons + subtle note
                let footer_rect = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 16.0, footer_top + 8.0),
                    egui::pos2(full.right() - 16.0, full.bottom() - 8.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Save settings").clicked() {
                            self.save_and_notify_daemon();
                        }
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui.button("Close Settings").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            },
                        );
                    });
                    ui.label(
                        egui::RichText::new(
                            "Closing Settings keeps Gmail Notifier running in the Dock and System Tray.",
                        )
                        .color(self.palette.muted)
                        .small(),
                    );
                });
            });
    }
}

fn base_native_options(title: &str, size: [f32; 2], min_size: [f32; 2]) -> eframe::NativeOptions {
    let icon_rgba = render_envelope_rgba(64, 0, false);
    let icon = egui::IconData {
        rgba: icon_rgba,
        width: 64,
        height: 64,
    };

    let app_id = integration::resolve_wayland_app_id();
    tracing::debug!("Using Wayland/X11 app_id: {app_id}");

    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id(app_id)
            .with_title(title)
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size(size)
            .with_min_inner_size(min_size)
            .with_icon(Arc::new(icon)),
        ..Default::default()
    }
}

/// Runs the minimized Dock-anchor window displaying a clean Chrome + Gmail browser preview.
pub fn run_app_window(bridge: UiBridge) -> eframe::Result<()> {
    let palette = AdwaitaPalette::new(detect_system_dark_mode());
    let options = base_native_options("Gmail Notifier", [480.0, 310.0], [420.0, 270.0]);

    eframe::run_native(
        "Gmail Notifier",
        options,
        Box::new(move |cc| {
            apply_adwaita_style(&cc.egui_ctx, &palette);
            bridge.attach_egui_context(cc.egui_ctx.clone());
            Ok(Box::new(DockPreviewApp::new(bridge, palette)))
        }),
    )
}

/// Runs the dedicated Settings dialog connected to the running daemon over D-Bus.
pub fn run_settings_dialog() -> eframe::Result<()> {
    let live_status = Arc::new(Mutex::new(DaemonStatus::default()));
    let bg_status = live_status.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        loop {
            if let Ok(st) = rt.block_on(fetch_daemon_status()) {
                if let Ok(mut guard) = bg_status.lock() {
                    *guard = st;
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });

    let palette = AdwaitaPalette::new(detect_system_dark_mode());
    let options = base_native_options("Gmail Notifier - Settings", [560.0, 770.0], [460.0, 520.0]);

    eframe::run_native(
        "Gmail Notifier — Settings",
        options,
        Box::new(move |cc| {
            apply_adwaita_style(&cc.egui_ctx, &palette);
            Ok(Box::new(SettingsDialogApp::new(live_status, palette)))
        }),
    )
}

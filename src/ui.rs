use crate::config::{
    delete_tokens, load_config, load_tokens, parse_google_credentials_json, save_config, AppConfig,
    AuthMode,
};
use crate::desktop::icon::render_envelope_rgba;
use crate::desktop::integration::{self, DesktopIntegrationStatus};
use crate::gmail::imap;
use crate::gmail::oauth::run_oauth_login;
use crate::gmail::GMAIL_WEB_URL;
use crate::ipc::{
    call_daemon_bool, call_daemon_set_snooze, call_daemon_test_notification,
    fetch_daemon_status_with, DaemonCommand, DaemonStatus,
};
use crate::monitor::{UiBridge, WindowDirective};
use crate::secrets;
use eframe::egui;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

// ============================================================================
// System Theme, Fonts & GNOME Adwaita (libadwaita) Styling + Widgets
// ============================================================================

const BOLD_FONT_FAMILY: &str = "system_bold";

fn bold_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name(BOLD_FONT_FAMILY.into()))
}

fn bold_text(text: impl Into<String>, size: f32, color: egui::Color32) -> egui::RichText {
    egui::RichText::new(text)
        .font(bold_font(size))
        .color(color)
}

fn resolve_font_path(pattern: &str) -> Option<String> {
    let out = Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// Loads the desktop's native sans-serif regular + bold fonts (e.g. Noto Sans / Cantarell)
/// when available, falling back cleanly to egui's bundled fonts otherwise.
fn configure_system_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let regular_loaded = resolve_font_path("sans-serif")
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| {
            fonts.font_data.insert(
                "sys_regular".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "sys_regular".to_owned());
        })
        .is_some();

    let bold_loaded = resolve_font_path("sans-serif:bold")
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| {
            fonts.font_data.insert(
                "sys_bold".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            let mut bold_chain = vec!["sys_bold".to_owned()];
            if regular_loaded {
                bold_chain.push("sys_regular".to_owned());
            }
            if let Some(default_prop) = fonts.families.get(&egui::FontFamily::Proportional) {
                bold_chain.extend(default_prop.iter().cloned());
            }
            fonts
                .families
                .insert(egui::FontFamily::Name(BOLD_FONT_FAMILY.into()), bold_chain);
        })
        .is_some();

    if !bold_loaded {
        let fallback = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts
            .families
            .insert(egui::FontFamily::Name(BOLD_FONT_FAMILY.into()), fallback);
    }

    ctx.set_fonts(fonts);
}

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

#[derive(Clone, Copy)]
struct AdwaitaPalette {
    dark: bool,
    window_bg: egui::Color32,
    header_bg: egui::Color32,
    card_bg: egui::Color32,
    border: egui::Color32,
    divider: egui::Color32,
    text: egui::Color32,
    muted: egui::Color32,
    section_label: egui::Color32,
    tab_track: egui::Color32,
    tab_active: egui::Color32,
    btn_circle: egui::Color32,
    btn_circle_hover: egui::Color32,
    accent: egui::Color32,
    accent_hover: egui::Color32,
    badge_bg: egui::Color32,
    badge_fg: egui::Color32,
    danger_bg: egui::Color32,
    danger_hover: egui::Color32,
    danger_fg: egui::Color32,
    success: egui::Color32,
    switch_off: egui::Color32,
}

impl AdwaitaPalette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                window_bg: egui::Color32::from_rgb(36, 36, 36),
                header_bg: egui::Color32::from_rgb(46, 46, 46),
                card_bg: egui::Color32::from_rgb(48, 48, 48),
                border: egui::Color32::from_rgb(68, 68, 68),
                divider: egui::Color32::from_rgb(60, 60, 60),
                text: egui::Color32::from_rgb(245, 245, 245),
                muted: egui::Color32::from_rgb(165, 168, 174),
                section_label: egui::Color32::from_rgb(180, 184, 190),
                tab_track: egui::Color32::from_rgb(34, 34, 34),
                tab_active: egui::Color32::from_rgb(64, 64, 64),
                btn_circle: egui::Color32::from_rgb(64, 64, 64),
                btn_circle_hover: egui::Color32::from_rgb(82, 82, 82),
                accent: egui::Color32::from_rgb(53, 132, 228),
                accent_hover: egui::Color32::from_rgb(76, 148, 236),
                badge_bg: egui::Color32::from_rgb(38, 62, 92),
                badge_fg: egui::Color32::from_rgb(148, 200, 255),
                danger_bg: egui::Color32::from_rgb(77, 35, 38),
                danger_hover: egui::Color32::from_rgb(98, 42, 46),
                danger_fg: egui::Color32::from_rgb(255, 128, 134),
                success: egui::Color32::from_rgb(51, 209, 122),
                switch_off: egui::Color32::from_rgb(88, 90, 96),
            }
        } else {
            Self {
                dark: false,
                window_bg: egui::Color32::from_rgb(248, 248, 248),
                header_bg: egui::Color32::from_rgb(255, 255, 255),
                card_bg: egui::Color32::from_rgb(255, 255, 255),
                border: egui::Color32::from_rgb(220, 220, 222),
                divider: egui::Color32::from_rgb(236, 236, 238),
                text: egui::Color32::from_rgb(32, 36, 40),
                muted: egui::Color32::from_rgb(102, 108, 116),
                section_label: egui::Color32::from_rgb(94, 100, 108),
                tab_track: egui::Color32::from_rgb(235, 235, 237),
                tab_active: egui::Color32::from_rgb(255, 255, 255),
                btn_circle: egui::Color32::from_rgb(235, 235, 237),
                btn_circle_hover: egui::Color32::from_rgb(218, 218, 220),
                accent: egui::Color32::from_rgb(53, 132, 228),
                accent_hover: egui::Color32::from_rgb(28, 113, 216),
                badge_bg: egui::Color32::from_rgb(236, 243, 252),
                badge_fg: egui::Color32::from_rgb(28, 113, 216),
                danger_bg: egui::Color32::from_rgb(251, 233, 233),
                danger_hover: egui::Color32::from_rgb(246, 214, 214),
                danger_fg: egui::Color32::from_rgb(192, 28, 40),
                success: egui::Color32::from_rgb(38, 162, 105),
                switch_off: egui::Color32::from_rgb(202, 205, 210),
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
        egui::Color32::from_rgb(32, 32, 32)
    } else {
        egui::Color32::from_rgb(255, 255, 255)
    };
    visuals.selection.bg_fill = palette.accent;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    visuals.hyperlink_color = palette.accent;

    let btn_bg = if palette.dark {
        egui::Color32::from_rgb(62, 62, 62)
    } else {
        egui::Color32::from_rgb(235, 235, 237)
    };
    let btn_hover = if palette.dark {
        egui::Color32::from_rgb(76, 76, 76)
    } else {
        egui::Color32::from_rgb(222, 222, 225)
    };
    let btn_active = if palette.dark {
        egui::Color32::from_rgb(90, 90, 90)
    } else {
        egui::Color32::from_rgb(208, 208, 212)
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
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    ctx.set_style(style);
}

/// Renders a crisp vector status dot + bold colored label.
fn status_dot_label(ui: &mut egui::Ui, color: egui::Color32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
    ui.label(bold_text(text, 13.5, color));
}

/// GNOME Adwaita-style pill toggle switch (`38x20`).
fn adwaita_switch(ui: &mut egui::Ui, on: &mut bool, palette: &AdwaitaPalette) -> egui::Response {
    let desired = egui::vec2(38.0, 21.0);
    let (rect, mut response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
    let radius = rect.height() * 0.5;
    let bg = if *on {
        if response.hovered() {
            palette.accent_hover
        } else {
            palette.accent
        }
    } else {
        palette.switch_off
    };
    let painter = ui.painter();
    painter.rect_filled(rect, radius, bg);
    let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    let knob_center = egui::pos2(knob_x, rect.center().y);
    painter.circle_filled(knob_center, radius - 2.5, egui::Color32::WHITE);
    response
}

fn primary_button(ui: &mut egui::Ui, label: &str, palette: &AdwaitaPalette) -> egui::Response {
    let btn = egui::Button::new(bold_text(label, 12.5, egui::Color32::WHITE))
        .fill(palette.accent)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(7));
    ui.add(btn)
}

fn destructive_button(ui: &mut egui::Ui, label: &str, palette: &AdwaitaPalette) -> egui::Response {
    let btn = egui::Button::new(bold_text(label, 12.5, palette.danger_fg))
        .fill(palette.danger_bg)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(7));
    let mut resp = ui.add(btn);
    if resp.hovered() {
        ui.painter().rect_filled(
            resp.rect,
            egui::CornerRadius::same(7),
            palette.danger_hover.gamma_multiply(0.35),
        );
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    resp
}

fn adwaita_card_frame(palette: &AdwaitaPalette, margin: i8) -> egui::Frame {
    egui::Frame::NONE
        .fill(palette.card_bg)
        .stroke(egui::Stroke::new(1.0_f32, palette.border))
        .corner_radius(egui::CornerRadius::same(11))
        .inner_margin(egui::Margin::same(margin))
}

fn row_divider(ui: &mut egui::Ui, palette: &AdwaitaPalette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [
            egui::pos2(rect.left(), rect.center().y),
            egui::pos2(rect.right(), rect.center().y),
        ],
        egui::Stroke::new(1.0_f32, palette.divider),
    );
}

/// Renders a GNOME Adwaita boxed-list preference row (bold title + muted subtitle on left,
/// right-aligned control on right).
fn preference_row(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    palette: &AdwaitaPalette,
    add_right: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.5;
            ui.label(bold_text(title, 13.0, palette.text));
            ui.label(egui::RichText::new(subtitle).size(11.0).color(palette.muted));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add_right);
    });
}

#[derive(Clone, Copy)]
enum WindowButtonKind {
    Minimize,
    Maximize,
    Close,
}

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

                let (min_c, max_c, close_c) = draw_window_controls(ui, tab_bar, &self.palette);
                if min_c || close_c {
                    self.minimize_now(ctx);
                }
                if max_c {
                    let is_max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_max));
                }

                let addr_bar_h = 34.0;
                let addr_bar = egui::Rect::from_min_size(
                    egui::pos2(full.left() + 1.0, tab_bar.bottom()),
                    egui::vec2(full.width() - 2.0, addr_bar_h),
                );
                painter.rect_filled(addr_bar, 0.0, active_tab_bg);

                let nav_y = addr_bar.center().y;
                let nav_stroke = egui::Stroke::new(1.4_f32, muted);
                let bx = addr_bar.left() + 18.0;
                painter.line_segment(
                    [egui::pos2(bx - 4.0, nav_y), egui::pos2(bx + 4.0, nav_y)],
                    nav_stroke,
                );
                painter.line_segment(
                    [egui::pos2(bx - 4.0, nav_y), egui::pos2(bx - 0.5, nav_y - 3.5)],
                    nav_stroke,
                );
                painter.line_segment(
                    [egui::pos2(bx - 4.0, nav_y), egui::pos2(bx - 0.5, nav_y + 3.5)],
                    nav_stroke,
                );
                let fx = addr_bar.left() + 38.0;
                painter.line_segment(
                    [egui::pos2(fx - 4.0, nav_y), egui::pos2(fx + 4.0, nav_y)],
                    nav_stroke,
                );
                painter.line_segment(
                    [egui::pos2(fx + 4.0, nav_y), egui::pos2(fx + 0.5, nav_y - 3.5)],
                    nav_stroke,
                );
                painter.line_segment(
                    [egui::pos2(fx + 4.0, nav_y), egui::pos2(fx + 0.5, nav_y + 3.5)],
                    nav_stroke,
                );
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
                    bold_font(15.5),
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
                    bold_font(11.5),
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
                    bold_font(11.5),
                    fg,
                );
                if st.unread_count > 0 {
                    painter.text(
                        egui::pos2(inbox_pill.right() - 10.0, inbox_pill.center().y),
                        egui::Align2::RIGHT_CENTER,
                        st.unread_count.to_string(),
                        bold_font(11.0),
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
                        if primary_button(ui, "Open Gmail in Browser", &self.palette).clicked() {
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
                    if self.cfg.open_gmail_on_dock_click
                        && (self.has_local_tokens || self.bridge.status_snapshot().authenticated)
                    {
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
// Proposal A: GNOME Adwaita Tabbed Settings Dialog (`General | Account | Desktop`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Account,
    Desktop,
}

enum UiAsyncEvent {
    OAuthSuccess(String),
    OAuthError(String),
    ImapSaveSuccess(String),
    ImapSaveError(String),
    UpdateCheckResult(Result<Option<(String, String)>, String>),
}

struct SettingsDialogApp {
    live_status: Arc<Mutex<DaemonStatus>>,
    palette: AdwaitaPalette,
    active_tab: SettingsTab,
    cfg: AppConfig,
    show_secret: bool,
    edit_oauth_creds: bool,
    json_import_input: String,
    show_json_import: bool,
    oauth_in_progress: bool,
    has_imap_password: bool,
    editing_imap_password: bool,
    imap_password_input: String,
    imap_in_progress: bool,
    update_check_in_progress: bool,
    available_update: Option<(String, String)>,
    status_banner: Option<(bool, String)>,
    events: Arc<Mutex<Vec<UiAsyncEvent>>>,
    has_local_tokens: bool,
    local_email: Option<String>,
    desktop_status: DesktopIntegrationStatus,
    waiting_check_prev_seq: Option<u64>,
}

fn check_imap_password_exists(email: &str) -> bool {
    if email.trim().is_empty() {
        return false;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(secrets::has_imap_password(email))
}

impl SettingsDialogApp {
    fn new(live_status: Arc<Mutex<DaemonStatus>>, palette: AdwaitaPalette) -> Self {
        let cfg = load_config().unwrap_or_default();
        let tokens = load_tokens().unwrap_or(None);
        let has_local_tokens = tokens.is_some();
        let local_email = tokens.and_then(|t| t.account_email);
        let has_imap_password = if cfg.has_imap_email() {
            check_imap_password_exists(&cfg.imap_email)
        } else {
            false
        };
        let needs_setup = match cfg.auth_mode {
            AuthMode::OAuth2 => !cfg.has_oauth_client() || !has_local_tokens,
            AuthMode::AppPassword => !cfg.has_imap_email() || !has_imap_password,
        };

        Self {
            live_status,
            palette,
            active_tab: if needs_setup {
                SettingsTab::Account
            } else {
                SettingsTab::General
            },
            edit_oauth_creds: !cfg.has_oauth_client(),
            has_imap_password,
            editing_imap_password: !has_imap_password,
            imap_password_input: String::new(),
            imap_in_progress: false,
            update_check_in_progress: false,
            available_update: None,
            cfg,
            show_secret: false,
            json_import_input: String::new(),
            show_json_import: false,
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
                DaemonCommand::OpenUrl(url) => {
                    let _ = open::that(url);
                }
                DaemonCommand::TestNotification { play_sound } => {
                    let _ = rt.block_on(call_daemon_test_notification(play_sound));
                }
                DaemonCommand::SetSnooze { minutes } => {
                    let arg = match minutes {
                        Some(m) => m as i32,
                        None => -1,
                    };
                    let _ = rt.block_on(call_daemon_set_snooze(arg));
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
                    self.edit_oauth_creds = false;
                    self.local_email = Some(email.clone());
                    self.status_banner = Some((true, format!("Signed in as {email}.")));
                }
                UiAsyncEvent::OAuthError(err) => {
                    self.oauth_in_progress = false;
                    self.status_banner = Some((false, format!("Sign-in error: {err}")));
                }
                UiAsyncEvent::ImapSaveSuccess(email) => {
                    self.imap_in_progress = false;
                    self.has_imap_password = true;
                    self.editing_imap_password = false;
                    self.imap_password_input.clear();
                    self.status_banner =
                        Some((true, format!("Connected via App Password ({email}).")));
                }
                UiAsyncEvent::ImapSaveError(err) => {
                    self.imap_in_progress = false;
                    self.status_banner = Some((false, err));
                }
                UiAsyncEvent::UpdateCheckResult(res) => {
                    self.update_check_in_progress = false;
                    match res {
                        Ok(Some((tag, url))) => {
                            self.status_banner =
                                Some((true, format!("New version {tag} is available!")));
                            self.available_update = Some((tag, url));
                        }
                        Ok(None) => {
                            self.available_update = None;
                            self.status_banner = Some((
                                true,
                                format!("You are up to date (v{}).", env!("CARGO_PKG_VERSION")),
                            ));
                        }
                        Err(err) => {
                            self.status_banner =
                                Some((false, format!("Update check failed: {err}")));
                        }
                    }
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
            self.edit_oauth_creds = true;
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
        self.status_banner = Some((true, "Browser opened: complete Google sign-in...".into()));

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

    fn start_imap_verify_and_save(&mut self, ctx: egui::Context) {
        let email = self.cfg.imap_email.trim().to_string();
        if email.is_empty() || !email.contains('@') {
            self.status_banner = Some((false, "Please enter a valid Gmail address.".into()));
            return;
        }
        let raw_password = Zeroizing::new(std::mem::take(&mut self.imap_password_input));
        let password = secrets::normalize_app_password(&raw_password);
        drop(raw_password);
        if password.is_empty() {
            self.status_banner = Some((false, "Please enter your Gmail App Password.".into()));
            return;
        }

        self.cfg.auth_mode = AuthMode::AppPassword;
        self.cfg.imap_email = email.clone();
        self.imap_in_progress = true;
        self.status_banner = Some((true, "Verifying IMAP login with Gmail...".into()));

        let cfg = self.cfg.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let res = rt.block_on(async {
                imap::verify_login(&email, &password)
                    .await
                    .map_err(|e| e.to_string())?;
                secrets::store_imap_password(&email, &password)
                    .await
                    .map_err(|e| format!("Failed to save password in system keyring: {e}"))?;
                save_config(&cfg).map_err(|e| format!("Failed to save config: {e}"))?;
                let _ = call_daemon_bool("ReloadConfig").await;
                Ok::<(), String>(())
            });
            if let Ok(mut guard) = events.lock() {
                match res {
                    Ok(()) => guard.push(UiAsyncEvent::ImapSaveSuccess(email)),
                    Err(err) => guard.push(UiAsyncEvent::ImapSaveError(err)),
                }
            }
            ctx.request_repaint();
        });
    }

    fn disconnect_imap_account(&mut self) {
        let email = self.cfg.imap_email.trim().to_string();
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            let _ = rt.block_on(secrets::delete_imap_password(&email));
        }
        self.imap_password_input.clear();
        self.has_imap_password = false;
        self.editing_imap_password = true;
        self.send_ipc(DaemonCommand::ReloadConfig);
        self.status_banner = Some((true, "App password removed from system keyring.".into()));
    }

    fn start_update_check(&mut self, ctx: egui::Context) {
        if self.update_check_in_progress {
            return;
        }
        self.update_check_in_progress = true;
        self.status_banner = Some((true, "Checking GitHub for updates...".into()));
        let events = self.events.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let res = rt.block_on(check_latest_github_release());
            if let Ok(mut guard) = events.lock() {
                guard.push(UiAsyncEvent::UpdateCheckResult(res));
            }
            ctx.request_repaint();
        });
    }

    fn draw_header_tabs(&mut self, ui: &mut egui::Ui, header_rect: egui::Rect) {
        let track_w = 276.0;
        let track_h = 30.0;
        let track_rect =
            egui::Rect::from_center_size(header_rect.center(), egui::vec2(track_w, track_h));
        let painter = ui.painter().clone();
        painter.rect_filled(track_rect, 8.0, self.palette.tab_track);

        let tabs = [
            (SettingsTab::General, "General"),
            (SettingsTab::Account, "Account"),
            (SettingsTab::Desktop, "Desktop"),
        ];
        let seg_w = (track_w - 6.0) / 3.0;

        for (i, (tab, label)) in tabs.iter().enumerate() {
            let seg = egui::Rect::from_min_size(
                egui::pos2(track_rect.left() + 3.0 + i as f32 * seg_w, track_rect.top() + 3.0),
                egui::vec2(seg_w, track_h - 6.0),
            );
            let resp = ui.interact(seg, ui.id().with(("hdr_tab", i)), egui::Sense::click());
            let is_active = self.active_tab == *tab;

            if is_active {
                painter.rect_filled(seg, 6.0, self.palette.tab_active);
            } else if resp.hovered() {
                painter.rect_filled(seg, 6.0, self.palette.tab_active.gamma_multiply(0.45));
            }

            let (font, color) = if is_active {
                (bold_font(12.5), self.palette.text)
            } else {
                (egui::FontId::proportional(12.5), self.palette.muted)
            };
            painter.text(seg.center(), egui::Align2::CENTER_CENTER, *label, font, color);

            if resp.clicked() {
                self.active_tab = *tab;
            }
        }
    }

    fn render_general_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &DaemonStatus) {
        let p = self.palette;

        // === HERO STATUS CARD ===
        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());

            let fallback_email = match self.cfg.auth_mode {
                AuthMode::OAuth2 => self.local_email.as_deref(),
                AuthMode::AppPassword => {
                    if self.has_imap_password && self.cfg.has_imap_email() {
                        Some(self.cfg.imap_email.trim())
                    } else {
                        None
                    }
                }
            };
            let email_label = st
                .account_email
                .as_deref()
                .or(fallback_email)
                .unwrap_or("No account connected");

            ui.horizontal(|ui| {
                let (dot_color, text) = if st.authenticated && st.last_error.is_none() {
                    (p.success, "Running")
                } else if st.last_error.is_some() {
                    (egui::Color32::from_rgb(229, 165, 10), "Error")
                } else {
                    (p.muted, "Not signed in")
                };
                status_dot_label(ui, dot_color, text);
                ui.add_space(6.0);
                ui.label(egui::RichText::new(email_label).size(13.0).color(p.text));

                // Right-aligned unread pill badge
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (bg, fg, txt) = if st.unread_count > 0 {
                        (
                            p.danger_bg,
                            p.danger_fg,
                            format!("{} unread", st.unread_count),
                        )
                    } else {
                        (p.badge_bg, p.badge_fg, "0 unread".to_string())
                    };
                    egui::Frame::NONE
                        .fill(bg)
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(12, 4))
                        .show(ui, |ui| {
                            ui.label(bold_text(txt, 12.0, fg));
                        });
                });
            });

            if let Some(err) = &st.last_error {
                ui.label(egui::RichText::new(format!("Details: {err}")).size(11.0).color(p.danger_fg));
            } else if st.notifications_muted {
                let muted_text = match (&st.muted_until, &st.last_check) {
                    (Some(until), Some(ts)) => {
                        format!("Last check: {ts}  •  Notifications muted until {until}")
                    }
                    (Some(until), None) => format!("Notifications muted until {until}"),
                    (None, Some(ts)) => format!("Last check: {ts}  •  Notifications muted"),
                    (None, None) => "Notifications muted".to_string(),
                };
                ui.label(
                    egui::RichText::new(muted_text)
                        .size(11.0)
                        .color(egui::Color32::from_rgb(200, 128, 12)),
                );
            } else if let Some(ts) = &st.last_check {
                ui.label(
                    egui::RichText::new(format!("Last check: {ts}"))
                        .size(11.0)
                        .color(p.muted),
                );
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if primary_button(ui, "Open Gmail", &p).clicked() {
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
                    self.status_banner = Some((true, "Checking for new mail...".into()));
                }
                if st.notifications_muted && ui.button("Resume alerts").clicked() {
                    self.send_ipc(DaemonCommand::SetSnooze { minutes: Some(0) });
                    self.status_banner = Some((true, "Notifications resumed.".into()));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if destructive_button(ui, "Quit", &p).clicked() {
                        self.send_ipc(DaemonCommand::Quit);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });

        ui.add_space(12.0);
        ui.label(bold_text("MONITORING & NOTIFICATIONS", 11.5, p.section_label));
        ui.add_space(6.0);

        // === ADWAITA BOXED LIST CARD ===
        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            preference_row(
                ui,
                "Check interval",
                "How often to poll Gmail for unread emails",
                &p,
                |ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.poll_interval_secs)
                            .range(10..=3600)
                            .suffix(" s"),
                    );
                },
            );
            row_divider(ui, &p);

            preference_row(
                ui,
                "Primary inbox only",
                "Ignore Promotions, Social & Updates tabs",
                &p,
                |ui| {
                    adwaita_switch(ui, &mut self.cfg.primary_inbox_only, &p);
                },
            );
            row_divider(ui, &p);

            preference_row(
                ui,
                "Desktop notifications",
                "Show banner when new emails arrive",
                &p,
                |ui| {
                    adwaita_switch(ui, &mut self.cfg.notifications_enabled, &p);
                    if ui.button("Test").clicked() {
                        self.send_ipc(DaemonCommand::TestNotification {
                            play_sound: self.cfg.play_sound,
                        });
                        self.status_banner = Some((true, "Test notification sent.".into()));
                    }
                },
            );
            row_divider(ui, &p);

            preference_row(
                ui,
                "Notification sound",
                "Play default system alert sound with notifications",
                &p,
                |ui| {
                    adwaita_switch(ui, &mut self.cfg.play_sound, &p);
                },
            );
            row_divider(ui, &p);

            preference_row(
                ui,
                "Message preview snippet",
                "Include sender and opening text in the banner (body snippet with OAuth2)",
                &p,
                |ui| {
                    adwaita_switch(ui, &mut self.cfg.show_snippet, &p);
                },
            );
            row_divider(ui, &p);

            preference_row(
                ui,
                "Open Gmail on Dock click",
                "Launch Gmail in browser when clicking the Dock icon",
                &p,
                |ui| {
                    adwaita_switch(ui, &mut self.cfg.open_gmail_on_dock_click, &p);
                },
            );
        });
    }

    fn render_account_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &DaemonStatus) {
        let p = self.palette;

        ui.horizontal(|ui| {
            ui.label(bold_text("GOOGLE ACCOUNT", 11.5, p.section_label));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Segmented auth mode selector: OAuth2 | App Password
                let track_w = 216.0;
                let track_h = 26.0;
                let (track_rect, _) =
                    ui.allocate_exact_size(egui::vec2(track_w, track_h), egui::Sense::hover());
                let painter = ui.painter().clone();
                painter.rect_filled(track_rect, 7.0, p.tab_track);

                let modes = [
                    (AuthMode::AppPassword, "App Password"),
                    (AuthMode::OAuth2, "OAuth2"),
                ];
                let seg_w = (track_w - 6.0) / 2.0;
                for (i, (mode, label)) in modes.iter().enumerate() {
                    let seg = egui::Rect::from_min_size(
                        egui::pos2(
                            track_rect.left() + 3.0 + i as f32 * seg_w,
                            track_rect.top() + 3.0,
                        ),
                        egui::vec2(seg_w, track_h - 6.0),
                    );
                    let resp = ui.interact(
                        seg,
                        ui.id().with(("auth_mode_seg", i)),
                        egui::Sense::click(),
                    );
                    let active = self.cfg.auth_mode == *mode;
                    if active {
                        painter.rect_filled(seg, 5.0, p.tab_active);
                    } else if resp.hovered() {
                        painter.rect_filled(seg, 5.0, p.tab_active.gamma_multiply(0.45));
                    }
                    let (font, color) = if active {
                        (bold_font(11.5), p.text)
                    } else {
                        (egui::FontId::proportional(11.5), p.muted)
                    };
                    painter.text(seg.center(), egui::Align2::CENTER_CENTER, *label, font, color);
                    if resp.clicked() && self.cfg.auth_mode != *mode {
                        self.cfg.auth_mode = *mode;
                        if *mode == AuthMode::AppPassword && self.cfg.has_imap_email() {
                            self.has_imap_password =
                                check_imap_password_exists(&self.cfg.imap_email);
                            self.editing_imap_password = !self.has_imap_password;
                        }
                    }
                }
            });
        });
        ui.add_space(6.0);

        if self.cfg.auth_mode == AuthMode::AppPassword {
            self.render_app_password_section(ui, ctx);
            return;
        }

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());

            let email_label = st
                .account_email
                .as_deref()
                .or(self.local_email.as_deref())
                .unwrap_or("Not connected");

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(bold_text(email_label, 14.0, p.text));
                    ui.label(
                        egui::RichText::new(if self.has_local_tokens {
                            "Connected via Gmail API OAuth2 (read-only)"
                        } else {
                            "Sign in with your Google account to start monitoring"
                        })
                        .size(11.5)
                        .color(p.muted),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (dot, txt) = if self.has_local_tokens {
                        (p.success, "Connected")
                    } else {
                        (p.muted, "Disconnected")
                    };
                    status_dot_label(ui, dot, txt);
                });
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let label = if self.oauth_in_progress {
                    "Waiting for browser..."
                } else if self.has_local_tokens {
                    "Re-authenticate with Google"
                } else {
                    "Sign in with Google (Browser)"
                };
                if ui
                    .add_enabled(
                        !self.oauth_in_progress,
                        egui::Button::new(bold_text(label, 12.5, egui::Color32::WHITE))
                            .fill(p.accent)
                            .stroke(egui::Stroke::NONE)
                            .corner_radius(egui::CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    self.start_oauth_flow(ctx.clone());
                }

                if self.has_local_tokens && destructive_button(ui, "Disconnect", &p).clicked() {
                    self.disconnect_account();
                }
            });
        });

        ui.add_space(14.0);
        ui.label(bold_text("OAUTH2 CREDENTIALS", 11.5, p.section_label));
        ui.add_space(6.0);

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());

            if self.cfg.has_oauth_client() && !self.edit_oauth_creds {
                preference_row(
                    ui,
                    "Desktop OAuth2 client configured",
                    "Client ID & Secret are hidden for privacy",
                    &p,
                    |ui| {
                        if ui.button("Edit credentials").clicked() {
                            self.edit_oauth_creds = true;
                        }
                    },
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Create a 'Desktop app' OAuth2 client in Google Cloud Console (with Gmail API enabled) and import credentials.json or enter them below.",
                    )
                    .size(11.5)
                    .color(p.muted),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    if ui
                        .link(if self.show_json_import {
                            "[-] Hide credentials.json import"
                        } else {
                            "[+] Import from credentials.json"
                        })
                        .clicked()
                    {
                        self.show_json_import = !self.show_json_import;
                    }
                    if self.cfg.has_oauth_client() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Hide fields").clicked() {
                                self.edit_oauth_creds = false;
                                self.show_json_import = false;
                            }
                        });
                    }
                });

                if self.show_json_import {
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut self.json_import_input)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .hint_text("Paste client_secret_*.json downloaded from Google Cloud..."),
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
                                    "Credentials imported! Click 'Sign in with Google'.".into(),
                                ));
                            }
                            Err(err) => {
                                self.status_banner = Some((false, err.to_string()));
                            }
                        }
                    }
                    ui.add_space(8.0);
                }

                ui.add_space(4.0);
                egui::Grid::new("oauth_grid")
                    .num_columns(2)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(bold_text("Client ID", 12.0, p.text));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.client_id)
                                .desired_width(385.0)
                                .hint_text("xxxx.apps.googleusercontent.com"),
                        );
                        ui.end_row();

                        ui.label(bold_text("Client Secret", 12.0, p.text));
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.cfg.client_secret)
                                    .password(!self.show_secret)
                                    .desired_width(315.0)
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
            }
        });
    }

    fn render_app_password_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    let heading = if self.cfg.has_imap_email() {
                        self.cfg.imap_email.trim()
                    } else {
                        "Not connected"
                    };
                    ui.label(bold_text(heading, 14.0, p.text));
                    ui.label(
                        egui::RichText::new(if self.has_imap_password {
                            "Connected via read-only IMAP over TLS (imap.gmail.com:993)"
                        } else {
                            "Sign in with a 16-character Google App Password (no OAuth setup needed)"
                        })
                        .size(11.5)
                        .color(p.muted),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (dot, txt) = if self.has_imap_password {
                        (p.success, "Connected")
                    } else {
                        (p.muted, "Disconnected")
                    };
                    status_dot_label(ui, dot, txt);
                });
            });

            row_divider(ui, &p);

            if self.has_imap_password && !self.editing_imap_password {
                preference_row(
                    ui,
                    "App password saved securely",
                    "Stored in your system keyring",
                    &p,
                    |ui| {
                        if ui.button("Change password").clicked() {
                            self.imap_password_input.clear();
                            self.editing_imap_password = true;
                        }
                        if destructive_button(ui, "Disconnect", &p).clicked() {
                            self.disconnect_imap_account();
                        }
                    },
                );
            } else {
                egui::Grid::new("imap_grid")
                    .num_columns(2)
                    .spacing([12.0, 10.0])
                    .show(ui, |ui| {
                        ui.label(bold_text("Gmail address", 12.0, p.text));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.imap_email)
                                .desired_width(365.0)
                                .hint_text("you@gmail.com"),
                        );
                        ui.end_row();

                        ui.label(bold_text("App password", 12.0, p.text));
                        // Strictly write-only masked input (no reveal/show toggle)
                        ui.add(
                            egui::TextEdit::singleline(&mut self.imap_password_input)
                                .password(true)
                                .desired_width(365.0)
                                .hint_text("xxxx xxxx xxxx xxxx"),
                        );
                        ui.end_row();
                    });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let btn_label = if self.imap_in_progress {
                        "Verifying..."
                    } else {
                        "Test & Save"
                    };
                    if ui
                        .add_enabled(
                            !self.imap_in_progress,
                            egui::Button::new(bold_text(btn_label, 12.5, egui::Color32::WHITE))
                                .fill(p.accent)
                                .stroke(egui::Stroke::NONE)
                                .corner_radius(egui::CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        self.start_imap_verify_and_save(ctx.clone());
                    }

                    if self.has_imap_password && ui.button("Cancel").clicked() {
                        self.imap_password_input.clear();
                        self.editing_imap_password = false;
                    }
                });
            }
        });

        ui.add_space(14.0);
        ui.label(bold_text("SECURITY & SETUP", 11.5, p.section_label));
        ui.add_space(6.0);

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(
                    "Your App Password is stored encrypted in your desktop keyring (org.freedesktop.secrets / GNOME Keyring) and is never written to config.json, logged, or displayed again. Requires 2-Step Verification enabled on your Google account.",
                )
                .size(11.5)
                .color(p.muted),
            );
            ui.add_space(6.0);
            if ui.link("Create a Google App Password ->").clicked() {
                let _ = open::that("https://myaccount.google.com/apppasswords");
            }
        });
    }

    fn render_desktop_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;

        ui.label(bold_text("DOCK & LAUNCHER", 11.5, p.section_label));
        ui.add_space(6.0);

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            ui.horizontal(|ui| {
                let (dot_color, text) = if let Some(ext) = &self.desktop_status.managed_by_external
                {
                    (p.success, format!("Managed externally ({ext})"))
                } else if self.desktop_status.self_installed {
                    (p.success, "Integrated with Dock & App Menu".to_string())
                } else {
                    (p.muted, "Not integrated yet".to_string())
                };
                status_dot_label(ui, dot_color, &text);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let pkg_tag = if self.desktop_status.running_as_flatpak {
                        Some("Flatpak")
                    } else if self.desktop_status.running_as_appimage {
                        Some("AppImage")
                    } else {
                        None
                    };
                    if let Some(tag) = pkg_tag {
                        egui::Frame::NONE
                            .fill(p.badge_bg)
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(10, 3))
                            .show(ui, |ui| {
                                ui.label(bold_text(tag, 11.0, p.badge_fg));
                            });
                    }
                });
            });

            if self.desktop_status.managed_by_external.is_some() {
                ui.label(
                    egui::RichText::new(
                        "Dock badge and window icon are automatically bound to your Gear Lever / Flatpak launcher.",
                    )
                    .size(11.5)
                    .color(p.muted),
                );
            }

            if !self.desktop_status.running_as_flatpak {
                row_divider(ui, &p);
                let mut autostart = self.desktop_status.autostart_enabled;
                preference_row(
                    ui,
                    "Start automatically on login",
                    "Launch Gmail Notifier minimized in the Dock at session startup",
                    &p,
                    |ui| {
                        if adwaita_switch(ui, &mut autostart, &p).changed() {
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
                    },
                );
            }

            if self.desktop_status.managed_by_external.is_none() {
                row_divider(ui, &p);
                preference_row(
                    ui,
                    "Auto-sync Dock entry on startup",
                    "Keep launcher path updated if you move the AppImage",
                    &p,
                    |ui| {
                        adwaita_switch(ui, &mut self.cfg.auto_integrate_desktop, &p);
                    },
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
                                    "Dock entry installed! You can now pin Gmail Notifier.".into(),
                                ));
                            }
                            Err(err) => {
                                self.status_banner = Some((false, err));
                            }
                        }
                    }

                    if self.desktop_status.self_installed
                        && destructive_button(ui, "Remove integration", &p).clicked()
                    {
                        self.cfg.auto_integrate_desktop = false;
                        let _ = save_config(&self.cfg);
                        match integration::uninstall_desktop_integration() {
                            Ok(()) => {
                                self.desktop_status = integration::inspect_integration();
                                self.status_banner = Some((
                                    true,
                                    "Desktop entry, icon, and autostart removed.".into(),
                                ));
                            }
                            Err(err) => {
                                self.status_banner = Some((false, err));
                            }
                        }
                    }
                });
            }
        });

        ui.add_space(14.0);
        ui.label(bold_text("ADVANCED", 11.5, p.section_label));
        ui.add_space(6.0);

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            preference_row(
                ui,
                "Fallback Desktop Entry ID",
                "Used for D-Bus Unity LauncherEntry badge if not managed externally",
                &p,
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.desktop_id).desired_width(190.0),
                    );
                },
            );
        });

        ui.add_space(14.0);
        ui.label(bold_text("ABOUT", 11.5, p.section_label));
        ui.add_space(6.0);

        adwaita_card_frame(&p, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            preference_row(
                ui,
                "Gmail Notifier",
                "Another Gmail Notifier for Linux — MIT License",
                &p,
                |ui| {
                    egui::Frame::NONE
                        .fill(p.badge_bg)
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.label(bold_text(
                                &format!("v{}", env!("CARGO_PKG_VERSION")),
                                11.5,
                                p.badge_fg,
                            ));
                        });
                    if ui.button("GitHub").clicked() {
                        let _ = open::that(env!("CARGO_PKG_REPOSITORY"));
                    }
                },
            );

            row_divider(ui, &p);

            let update_desc = match &self.available_update {
                Some((tag, _)) => format!("New version {tag} is available on GitHub"),
                None => "Check GitHub Releases for a newer version".to_string(),
            };
            let update_info = self.available_update.clone();
            let checking_updates = self.update_check_in_progress;
            let mut trigger_check = false;

            preference_row(ui, "Updates", &update_desc, &p, |ui| {
                if let Some((tag, url)) = &update_info {
                    if primary_button(ui, &format!("Download {tag}"), &p).clicked() {
                        let _ = open::that(url);
                    }
                }
                if ui
                    .add_enabled(
                        !checking_updates,
                        egui::Button::new(if checking_updates {
                            "Checking..."
                        } else {
                            "Check for updates"
                        }),
                    )
                    .clicked()
                {
                    trigger_check = true;
                }
            });

            if trigger_check {
                self.start_update_check(ctx.clone());
            }
        });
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
                        format!("Updated at {ts} ({} unread).", st.unread_count),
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
                let header_h = 46.0;
                let header_rect =
                    egui::Rect::from_min_size(full.min, egui::vec2(full.width(), header_h));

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

                // Dragging empty areas of HeaderBar moves the window
                let drag_left = egui::Rect::from_min_max(
                    header_rect.min,
                    egui::pos2(header_rect.center().x - 142.0, header_rect.bottom()),
                );
                let drag_right = egui::Rect::from_min_max(
                    egui::pos2(header_rect.center().x + 142.0, header_rect.top()),
                    egui::pos2(header_rect.right() - 108.0, header_rect.bottom()),
                );
                for (idx, rect) in [drag_left, drag_right].iter().enumerate() {
                    let resp = ui.interact(
                        *rect,
                        ui.id().with(("hdr_drag", idx)),
                        egui::Sense::click_and_drag(),
                    );
                    if resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if resp.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
                    }
                }

                // Segmented ViewSwitcher tabs centered in HeaderBar
                self.draw_header_tabs(ui, header_rect);

                // Right-aligned Adwaita circular window controls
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
                    let grip_resp =
                        ui.interact(grip_rect, ui.id().with("resize_se"), egui::Sense::drag());
                    if grip_resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                    }
                    if grip_resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                            egui::ResizeDirection::SouthEast,
                        ));
                    }
                }

                // Pinned bottom action bar
                let footer_h = 52.0;
                let footer_top = full.bottom() - footer_h;
                painter.line_segment(
                    [
                        egui::pos2(full.left() + 1.0, footer_top),
                        egui::pos2(full.right() - 1.0, footer_top),
                    ],
                    egui::Stroke::new(1.0_f32, self.palette.divider),
                );

                // Tab content area
                let content_rect = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 18.0, header_rect.bottom() + 14.0),
                    egui::pos2(full.right() - 18.0, footer_top - 10.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| match self.active_tab {
                            SettingsTab::General => self.render_general_tab(ui, ctx, &st),
                            SettingsTab::Account => self.render_account_tab(ui, ctx, &st),
                            SettingsTab::Desktop => self.render_desktop_tab(ui, ctx),
                        });
                });

                // Footer controls + inline status feedback
                let footer_rect = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 18.0, footer_top + 10.0),
                    egui::pos2(full.right() - 18.0, full.bottom() - 10.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
                    ui.horizontal_centered(|ui| {
                        if primary_button(ui, "Save settings", &self.palette).clicked() {
                            self.save_and_notify_daemon();
                        }

                        if let Some((ok, msg)) = &self.status_banner {
                            ui.add_space(8.0);
                            let color = if *ok {
                                self.palette.success
                            } else {
                                self.palette.danger_fg
                            };
                            ui.label(egui::RichText::new(msg).size(12.0).color(color));
                        }

                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui.button("Close").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            },
                        );
                    });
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
            configure_system_fonts(&cc.egui_ctx);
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
        let mut conn_opt: Option<zbus::Connection> = None;
        loop {
            if conn_opt.is_none() {
                conn_opt = rt.block_on(zbus::Connection::session()).ok();
            }
            if let Some(conn) = conn_opt.as_ref() {
                match rt.block_on(fetch_daemon_status_with(conn)) {
                    Ok(st) => {
                        if let Ok(mut guard) = bg_status.lock() {
                            *guard = st;
                        }
                    }
                    Err(_) => {
                        conn_opt = None;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });

    let palette = AdwaitaPalette::new(detect_system_dark_mode());
    let options = base_native_options("Gmail Notifier - Settings", [580.0, 650.0], [480.0, 520.0]);

    eframe::run_native(
        "Gmail Notifier - Settings",
        options,
        Box::new(move |cc| {
            configure_system_fonts(&cc.egui_ctx);
            apply_adwaita_style(&cc.egui_ctx, &palette);
            Ok(Box::new(SettingsDialogApp::new(live_status, palette)))
        }),
    )
}

#[derive(serde::Deserialize)]
struct GitHubLatestRelease {
    tag_name: String,
    html_url: String,
}

async fn check_latest_github_release() -> Result<Option<(String, String)>, String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("gmail-notifier-linux/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get("https://api.github.com/repos/carloaugx/gmail-notifier/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API returned HTTP {}", resp.status().as_u16()));
    }

    let release: GitHubLatestRelease = resp.json().await.map_err(|e| e.to_string())?;
    let current = env!("CARGO_PKG_VERSION");

    if is_newer_version(current, &release.tag_name) {
        let safe_url = if release
            .html_url
            .starts_with("https://github.com/carloaugx/gmail-notifier/")
        {
            release.html_url
        } else {
            format!("{}/releases", env!("CARGO_PKG_REPOSITORY"))
        };
        Ok(Some((release.tag_name, safe_url)))
    } else {
        Ok(None)
    }
}

fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer_version("1.0.0", "v1.0.1"));
        assert!(is_newer_version("1.0.0", "v1.1.0"));
        assert!(is_newer_version("0.2.0", "v1.0.0"));
        assert!(!is_newer_version("1.0.0", "v1.0.0"));
        assert!(!is_newer_version("1.0.0", "v0.9.9"));
    }
}

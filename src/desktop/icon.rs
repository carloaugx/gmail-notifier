/// Procedural RGBA (for window icons) and ARGB32 (for SNI System Tray icons) generators:
/// - Window icon: modern Gmail-style colored envelope
/// - Tray icon: clean monochrome white envelope with a Discord-style top-right dot
///   (red when unread emails exist, amber on error/disconnected, no text/digits)

/// Renders a `size x size` Papirus-style flat envelope RGBA icon for the application window.
pub fn render_envelope_rgba(size: usize, unread_count: u32, has_error: bool) -> Vec<u8> {
    let mut pixels = vec![0u8; size * size * 4];
    let s = size as f32;

    let left = s * 0.0625;
    let right = s * 0.9375;
    let top = s * 0.15625;
    let bottom = s * 0.84375;
    let radius = s * 0.0625;
    let stroke = (s * 0.11).max(2.0);
    let mid_x = s * 0.50;
    let v_tip_y = s * 0.54;

    let paper = [236u8, 236, 236, 255];
    let flap_red = if has_error && unread_count == 0 {
        [245u8, 158, 11, 255]
    } else {
        [234u8, 84, 68, 255]
    };
    let bar_red = if has_error && unread_count == 0 {
        [217u8, 119, 6, 255]
    } else {
        [217u8, 68, 54, 255]
    };

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            if !inside_rounded_rect(fx, fy, left, top, right, bottom, radius) {
                continue;
            }

            let mut color = paper;

            let side_w = stroke * 1.15;
            if fx <= left + side_w || fx >= right - side_w {
                color = bar_red;
            }

            let d_left = dist_to_segment(
                fx,
                fy,
                left + side_w * 0.45,
                top + stroke * 0.45,
                mid_x,
                v_tip_y,
            );
            let d_right = dist_to_segment(
                fx,
                fy,
                right - side_w * 0.45,
                top + stroke * 0.45,
                mid_x,
                v_tip_y,
            );
            if d_left <= stroke * 0.55 || d_right <= stroke * 0.55 {
                color = flap_red;
            }

            set_px(&mut pixels, size, x, y, color);
        }
    }

    pixels
}

/// Renders a clean monochrome white envelope with a Discord-style notification dot
/// in the top-right corner (red when `unread_count > 0`, amber when `has_error`).
/// When `muted` is true (Tray Snooze active), uses Proposal A: dimmed 45% opacity envelope
/// and a softened/desaturated dot so the snoozed state is clear at a glance.
pub fn render_tray_rgba(size: usize, unread_count: u32, has_error: bool, muted: bool) -> Vec<u8> {
    let mut pixels = vec![0u8; size * size * 4];
    let s = size as f32;

    // Envelope outline + flap centered slightly lower-left so the top-right dot sits cleanly
    let left = s * 0.08;
    let right = s * 0.88;
    let top = s * 0.22;
    let bottom = s * 0.82;
    let radius = s * 0.10;
    let border = (s * 0.09).max(2.0);
    let mid_x = (left + right) * 0.5;
    let v_tip_y = top + (bottom - top) * 0.54;

    let envelope_color = if muted {
        [242u8, 244, 248, 115] // ~45% opacity when snoozed from Tray
    } else {
        [242u8, 244, 248, 255]
    };

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            if !inside_rounded_rect(fx, fy, left, top, right, bottom, radius) {
                continue;
            }

            let is_border = !inside_rounded_rect(
                fx,
                fy,
                left + border,
                top + border,
                right - border,
                bottom - border,
                (radius - border * 0.5).max(1.0),
            );

            let d_left = dist_to_segment(
                fx,
                fy,
                left + border * 0.5,
                top + border * 0.6,
                mid_x,
                v_tip_y,
            );
            let d_right = dist_to_segment(
                fx,
                fy,
                right - border * 0.5,
                top + border * 0.6,
                mid_x,
                v_tip_y,
            );
            let is_flap = d_left <= border * 0.55 || d_right <= border * 0.55;

            if is_border || is_flap {
                set_px(&mut pixels, size, x, y, envelope_color);
            }
        }
    }

    // Discord-style solid red dot in the top-right corner when unread emails exist
    if unread_count > 0 || has_error {
        let dot_color = if unread_count > 0 {
            if muted {
                [176u8, 88, 91, 230] // Softened desaturated red while snoozed
            } else {
                [237u8, 66, 69, 255] // Crisp Discord-like red
            }
        } else if muted {
            [184u8, 134, 62, 230]
        } else {
            [245u8, 158, 11, 255] // Subtle amber when disconnected / error
        };

        let cx = s * 0.78;
        let cy = s * 0.24;
        let r = s * 0.19;
        let cutout_r = r + (s * 0.05).max(1.5);

        for y in 0..size {
            for x in 0..size {
                let fx = x as f32 + 0.5;
                let fy = y as f32 + 0.5;
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                if d <= r {
                    set_px(&mut pixels, size, x, y, dot_color);
                } else if d <= cutout_r {
                    // Clean transparent gap around the dot so it pops like Discord's tray badge
                    set_px(&mut pixels, size, x, y, [0, 0, 0, 0]);
                }
            }
        }
    }

    pixels
}

/// Renders a `ksni::Icon` in ARGB32 format (network byte order: A, R, G, B).
pub fn render_tray_icon(size: i32, unread_count: u32, has_error: bool, muted: bool) -> ksni::Icon {
    let rgba = render_tray_rgba(size as usize, unread_count, has_error, muted);
    let mut argb = Vec::with_capacity(rgba.len());
    for chunk in rgba.chunks_exact(4) {
        argb.push(chunk[3]); // A
        argb.push(chunk[0]); // R
        argb.push(chunk[1]); // G
        argb.push(chunk[2]); // B
    }
    ksni::Icon {
        width: size,
        height: size,
        data: argb,
    }
}

fn set_px(buf: &mut [u8], width: usize, x: usize, y: usize, color: [u8; 4]) {
    let idx = (y * width + x) * 4;
    buf[idx..idx + 4].copy_from_slice(&color);
}

fn inside_rounded_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> bool {
    if x < l || x > r || y < t || y > b {
        return false;
    }
    let rad = rad.min((r - l) * 0.5).min((b - t) * 0.5);
    let cx = if x < l + rad {
        l + rad
    } else if x > r - rad {
        r - rad
    } else {
        x
    };
    let cy = if y < t + rad {
        t + rad
    } else if y > b - rad {
        b - rad
    } else {
        y
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= rad * rad
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq <= f32::EPSILON {
        0.0
    } else {
        (wx * vx + wy * vy) / len_sq
    }
    .clamp(0.0, 1.0);
    let proj_x = ax + t * vx;
    let proj_y = ay + t * vy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_buffer_lengths() {
        let rgba = render_envelope_rgba(32, 5, false);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let tray = render_tray_icon(64, 120, false, false);
        assert_eq!(tray.data.len(), 64 * 64 * 4);
        let muted = render_tray_rgba(32, 0, false, true);
        let max_alpha = muted.chunks_exact(4).map(|p| p[3]).max().unwrap_or(0);
        assert_eq!(max_alpha, 115);
    }
}

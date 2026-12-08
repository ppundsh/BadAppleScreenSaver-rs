//! Desktop-wallpaper fallback background (pure part).
//!
//! Since Windows 8, a screensaver started *by Windows* runs on the isolated `Screen-saver`
//! desktop (observed on Windows 11 even without "On resume, display logon screen"). A process
//! there cannot read the user's `Default` desktop, so the GDI capture comes back blank. In that
//! case the screensaver rebuilds a desktop-like background from the user's wallpaper instead.
//! (The idle watcher, `watcher.rs`, avoids the problem by starting `/s` itself.)
//!
//! This module only places an already decoded BGRA image on a monitor the way Explorer would
//! (Fill / Fit / Stretch / Center / Tile / Span). Decoding and registry access live in
//! `desktop_env.rs`. Everything here is pure, bounded and covered by adversarial tests.

/// Windows wallpaper position (`HKCU\Control Panel\Desktop`: `WallpaperStyle`, `TileWallpaper`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallStyle {
    Fill,
    Fit,
    Stretch,
    Center,
    Tile,
    Span,
}

impl WallStyle {
    /// Maps the registry strings (`WallpaperStyle`, `TileWallpaper`) to a style.
    pub fn from_registry(style: &str, tile: &str) -> Self {
        match (style.trim(), tile.trim()) {
            (_, "1") => WallStyle::Tile,
            ("10", _) => WallStyle::Fill,
            ("6", _) => WallStyle::Fit,
            ("2", _) => WallStyle::Stretch,
            ("22", _) => WallStyle::Span,
            ("0", _) => WallStyle::Center,
            _ => WallStyle::Fill, // Windows 10/11 default
        }
    }
}

/// Largest decoded wallpaper we keep in memory (longest edge). Bigger images are downscaled
/// while decoding, so a hostile 60 000 px image cannot exhaust memory.
pub const MAX_WALLPAPER_EDGE: usize = 7680;

/// Where a monitor sits on the canvas the wallpaper is laid out on. For every style except
/// `Span` the canvas is the monitor itself (offset 0,0); for `Span` it is the virtual screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub off_x: usize,
    pub off_y: usize,
}

/// Bilinear tap (or "outside the picture").
#[derive(Clone, Copy)]
struct Tap {
    i0: usize,
    i1: usize,
    w1: u32, // 0..=256
    inside: bool,
}

/// Builds the 1-D map from canvas coordinates to image coordinates for one axis.
fn axis_map(
    style: WallStyle,
    mon_len: usize,
    off: usize,
    canvas_len: usize,
    img_len: usize,
    scale: f64,
) -> Vec<Tap> {
    let max_i = img_len.saturating_sub(1);
    let draw_len = (img_len as f64 * scale).max(1.0);
    let start = (canvas_len as f64 - draw_len) / 2.0;
    (0..mon_len)
        .map(|x| {
            let c = (x + off) as f64 + 0.5;
            let (pos, inside) = match style {
                WallStyle::Stretch => (c * img_len as f64 / canvas_len.max(1) as f64 - 0.5, true),
                WallStyle::Tile => (((x + off) % img_len.max(1)) as f64, true),
                _ => {
                    let p = (c - start) / scale - 0.5;
                    (p, c >= start && c < start + draw_len)
                }
            };
            let pos = if pos.is_finite() {
                pos.clamp(0.0, max_i as f64)
            } else {
                0.0
            };
            let i0 = (pos.floor() as usize).min(max_i);
            let i1 = (i0 + 1).min(max_i);
            let w1 = (((pos - i0 as f64) * 256.0).round() as u32).min(256);
            Tap { i0, i1, w1, inside }
        })
        .collect()
}

/// Lays a BGRA wallpaper (`img`, `iw` x `ih`) onto a `mon_w` x `mon_h` monitor.
/// Returns an opaque BGRA buffer, or `None` for degenerate input.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    img: &[u8],
    iw: usize,
    ih: usize,
    style: WallStyle,
    mon_w: usize,
    mon_h: usize,
    canvas: Canvas,
    bg_rgb: [u8; 3],
) -> Option<Vec<u8>> {
    if iw == 0 || ih == 0 || mon_w == 0 || mon_h == 0 {
        return None;
    }
    if iw > MAX_WALLPAPER_EDGE * 2 || ih > MAX_WALLPAPER_EDGE * 2 || mon_w > 16384 || mon_h > 16384
    {
        return None;
    }
    if img.len() < iw.checked_mul(ih)?.checked_mul(4)? {
        return None;
    }
    let (cw, ch) = if style == WallStyle::Span {
        if canvas.w == 0 || canvas.h == 0 || canvas.w > 65536 || canvas.h > 65536 {
            return None;
        }
        (canvas.w, canvas.h)
    } else {
        (mon_w, mon_h)
    };
    let (ox, oy) = if style == WallStyle::Span {
        (canvas.off_x, canvas.off_y)
    } else {
        (0, 0)
    };

    let sx = cw as f64 / iw as f64;
    let sy = ch as f64 / ih as f64;
    let scale = match style {
        WallStyle::Fill | WallStyle::Span => sx.max(sy),
        WallStyle::Fit => sx.min(sy),
        _ => 1.0,
    };
    let xs = axis_map(style, mon_w, ox, cw, iw, scale);
    let ys = axis_map(style, mon_h, oy, ch, ih, scale);

    let mut out = vec![0u8; mon_w * mon_h * 4];
    for (y, ty) in ys.iter().enumerate() {
        let r0 = ty.i0 * iw;
        let r1 = ty.i1 * iw;
        let wy1 = ty.w1;
        let wy0 = 256 - wy1;
        for (x, tx) in xs.iter().enumerate() {
            let o = (y * mon_w + x) * 4;
            if !(tx.inside && ty.inside) {
                out[o] = bg_rgb[2];
                out[o + 1] = bg_rgb[1];
                out[o + 2] = bg_rgb[0];
                out[o + 3] = 255;
                continue;
            }
            let wx1 = tx.w1;
            let wx0 = 256 - wx1;
            let (a, b, c, d) = (
                (r0 + tx.i0) * 4,
                (r0 + tx.i1) * 4,
                (r1 + tx.i0) * 4,
                (r1 + tx.i1) * 4,
            );
            for k in 0..3 {
                let top = img[a + k] as u32 * wx0 + img[b + k] as u32 * wx1;
                let bot = img[c + k] as u32 * wx0 + img[d + k] as u32 * wx1;
                out[o + k] = ((top * wy0 + bot * wy1 + 32768) >> 16) as u8;
            }
            out[o + 3] = 255;
        }
    }
    Some(out)
}

/// Heuristic: did a desktop capture come back blank (secure desktop, protected content, ...)?
/// Samples a grid; "blank" = every sample is (almost) the same very dark colour.
pub fn capture_looks_blank(buf: &[u8], w: usize, h: usize) -> bool {
    if w == 0 || h == 0 || buf.len() < w * h * 4 {
        return true;
    }
    let step_x = (w / 64).max(1);
    let step_y = (h / 36).max(1);
    let mut max_v = 0u8;
    for y in (0..h).step_by(step_y) {
        for x in (0..w).step_by(step_x) {
            let i = (y * w + x) * 4;
            max_v = max_v.max(buf[i]).max(buf[i + 1]).max(buf[i + 2]);
            if max_v > 6 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(iw: usize, ih: usize) -> Vec<u8> {
        let mut v = vec![0u8; iw * ih * 4];
        for y in 0..ih {
            for x in 0..iw {
                let c = if (x / 8 + y / 8) % 2 == 0 { 200 } else { 40 };
                let i = (y * iw + x) * 4;
                v[i..i + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
        v
    }

    #[test]
    fn styles_from_registry() {
        assert_eq!(WallStyle::from_registry("10", "0"), WallStyle::Fill);
        assert_eq!(WallStyle::from_registry("6", "0"), WallStyle::Fit);
        assert_eq!(WallStyle::from_registry("2", "0"), WallStyle::Stretch);
        assert_eq!(WallStyle::from_registry("0", "0"), WallStyle::Center);
        assert_eq!(WallStyle::from_registry("0", "1"), WallStyle::Tile);
        assert_eq!(WallStyle::from_registry("22", "0"), WallStyle::Span);
        assert_eq!(WallStyle::from_registry("garbage", ""), WallStyle::Fill);
    }

    #[test]
    fn fit_letterboxes_with_background_colour() {
        let img = checker(100, 100);
        let c = Canvas {
            w: 400,
            h: 200,
            off_x: 0,
            off_y: 0,
        };
        let out = compose(&img, 100, 100, WallStyle::Fit, 400, 200, c, [1, 2, 3]).unwrap();
        // left edge is letterbox (bg colour, BGRA)
        assert_eq!(&out[0..4], &[3, 2, 1, 255]);
        // centre is picture
        let mid = (100 * 400 + 200) * 4;
        assert!(out[mid] == 200 || out[mid] == 40 || (40..=200).contains(&out[mid]));
        assert_ne!(&out[mid..mid + 3], &[3, 2, 1]);
    }

    #[test]
    fn fill_and_span_cover_everything() {
        let img = checker(64, 48);
        for style in [WallStyle::Fill, WallStyle::Stretch, WallStyle::Tile] {
            let out = compose(
                &img,
                64,
                48,
                style,
                320,
                90,
                Canvas {
                    w: 320,
                    h: 90,
                    off_x: 0,
                    off_y: 0,
                },
                [9, 9, 9],
            )
            .unwrap();
            assert!(
                out.chunks_exact(4).all(|p| p[0] != 9),
                "{style:?} left gaps"
            );
        }
        // Span: second monitor of a 2x1 layout
        let out = compose(
            &img,
            64,
            48,
            WallStyle::Span,
            200,
            100,
            Canvas {
                w: 400,
                h: 100,
                off_x: 200,
                off_y: 0,
            },
            [9, 9, 9],
        )
        .unwrap();
        assert!(out.chunks_exact(4).all(|p| p[0] != 9));
    }

    #[test]
    fn blank_detection() {
        assert!(capture_looks_blank(&vec![0u8; 64 * 64 * 4], 64, 64));
        let mut v = vec![0u8; 64 * 64 * 4];
        v[(10 * 64 + 10) * 4] = 255;
        // a single bright pixel may fall between samples, but a real desktop has many
        for i in (0..v.len()).step_by(4 * 7) {
            v[i + 1] = 80;
        }
        assert!(!capture_looks_blank(&v, 64, 64));
        assert!(capture_looks_blank(&[], 0, 0));
    }

    #[test]
    fn degenerate_inputs() {
        let c = Canvas {
            w: 10,
            h: 10,
            off_x: 0,
            off_y: 0,
        };
        assert!(compose(&[], 0, 0, WallStyle::Fill, 10, 10, c, [0; 3]).is_none());
        assert!(compose(&[0; 15], 2, 2, WallStyle::Fill, 10, 10, c, [0; 3]).is_none());
        assert!(compose(
            &[0; 16],
            2,
            2,
            WallStyle::Span,
            10,
            10,
            Canvas {
                w: 0,
                h: 0,
                off_x: 0,
                off_y: 0
            },
            [0; 3]
        )
        .is_none());
    }
}

//! Liquid Glass refraction field.
//!
//! The silhouette mask is turned into a smooth height field ("a glass bas-relief of the
//! character"), and the field's gradient becomes a per-pixel displacement that refracts the
//! blurred desktop around the character.
//!
//! Why this replaced the old implementation: the old version built a 128-column `u8` height map
//! and looked it up per pixel with a *nearest-neighbour* integer cell index. The displacement was
//! therefore constant inside every ~20 px screen cell and jumped by up to ~50 px at cell borders,
//! which showed up as a grid of tiles ("方格毛玻璃"). Here:
//!
//! * the height field is `f32`, smoothed with a 3-pass box blur (≈ Gaussian), so there is no
//!   8-bit quantisation staircase;
//! * the displacement / highlight grids are sampled with **bilinear interpolation** in
//!   sub-pixel fixed point, so the offset varies continuously from pixel to pixel;
//! * a small directional specular term adds the "liquid" rim light without a milky tint.
//!
//! Everything in this module is pure (no Win32), so it is unit- and adversarially tested.

/// Grid resolution along the video's long edge. 192 keeps per-frame build cost < 1 ms while
/// leaving bilinear interpolation enough samples for smooth gradients.
pub const GRID_W: usize = 192;
/// Maximum refraction offset in screen pixels at `glass_strength == 1.0`.
pub const MAX_SHIFT_PX: f32 = 26.0;
/// Fixed-point fraction bits for displacements stored in the grid.
const FP_SHIFT: i32 = 8;
const FP_ONE: f32 = (1 << FP_SHIFT) as f32;

/// One column/row lookup into the glass grid (bilinear, 8-bit weights).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSample {
    pub i0: usize,
    pub i1: usize,
    pub w0: u32,
    pub w1: u32,
}

/// Displacement and highlight grids for one video frame.
#[allow(dead_code)] // `gh` is kept for diagnostics/tests
pub struct GlassField {
    pub gw: usize,
    pub gh: usize,
    /// Horizontal displacement, screen px in 1/256 units.
    pub dx: Vec<i32>,
    /// Vertical displacement, screen px in 1/256 units.
    pub dy: Vec<i32>,
    /// Signed brightness offset (rim light / shadow), already scaled by strength.
    pub spec: Vec<i32>,
}

/// Grid dimensions for a source video. Returns `None` for degenerate sizes.
pub fn grid_dims(src_w: usize, src_h: usize) -> Option<(usize, usize)> {
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let gw = GRID_W.min(src_w).max(1);
    let gh = ((src_h as u128 * gw as u128 + src_w as u128 / 2) / src_w as u128) as usize;
    let gh = gh.clamp(1, GRID_W * 2).min(src_h);
    Some((gw, gh.max(1)))
}

/// Maps visible destination pixels (described by their source-space bilinear position) to grid
/// coordinates. `src_pos` yields the fractional source coordinate of each destination pixel.
pub fn build_grid_map(
    src_pos: impl Iterator<Item = f32>,
    src_len: usize,
    grid_len: usize,
) -> Vec<GridSample> {
    let max_i = grid_len.saturating_sub(1);
    let scale = grid_len as f32 / src_len.max(1) as f32;
    src_pos
        .map(|s| {
            let f = ((s + 0.5) * scale - 0.5).clamp(0.0, max_i as f32);
            let f = if f.is_finite() { f } else { 0.0 };
            let i0 = (f.floor() as usize).min(max_i);
            let i1 = (i0 + 1).min(max_i);
            let w1 = (((f - i0 as f32) * 256.0).round() as u32).min(256);
            GridSample {
                i0,
                i1,
                w0: 256 - w1,
                w1,
            }
        })
        .collect()
}

fn box_blur_f32(buf: &mut [f32], tmp: &mut [f32], w: usize, h: usize, r: usize) {
    if w == 0 || h == 0 || r == 0 {
        return;
    }
    let norm = 1.0 / (2 * r + 1) as f32;
    // Horizontal (clamped edges)
    for y in 0..h {
        let row = &buf[y * w..(y + 1) * w];
        let mut acc = row[0] * (r as f32 + 1.0);
        for i in 1..=r {
            acc += row[i.min(w - 1)];
        }
        for x in 0..w {
            tmp[y * w + x] = acc * norm;
            acc += row[(x + r + 1).min(w - 1)] - row[x.saturating_sub(r)];
        }
    }
    // Vertical
    for x in 0..w {
        let mut acc = tmp[x] * (r as f32 + 1.0);
        for i in 1..=r {
            acc += tmp[i.min(h - 1) * w + x];
        }
        for y in 0..h {
            buf[y * w + x] = acc * norm;
            acc += tmp[(y + r + 1).min(h - 1) * w + x] - tmp[y.saturating_sub(r) * w + x];
        }
    }
}

/// Builds the refraction field for one frame. Returns `None` if inputs are degenerate or the
/// effect is disabled (`strength <= 0`).
pub fn build_field(
    mask: &[u8],
    src_w: usize,
    src_h: usize,
    invert: bool,
    strength: f32,
) -> Option<GlassField> {
    if !strength.is_finite() || strength <= 0.001 {
        return None;
    }
    let strength = strength.min(2.0);
    let (gw, gh) = grid_dims(src_w, src_h)?;
    let need = src_w.checked_mul(src_h)?;
    if mask.len() < need {
        return None;
    }

    // 1) Area-sample the mask into a normalised height field (up to 4x4 taps per cell).
    let mut height = vec![0f32; gw * gh];
    for gy in 0..gh {
        let y0 = gy * src_h / gh;
        let y1 = ((gy + 1) * src_h / gh).max(y0 + 1).min(src_h);
        let sy_step = ((y1 - y0) / 4).max(1);
        for gx in 0..gw {
            let x0 = gx * src_w / gw;
            let x1 = ((gx + 1) * src_w / gw).max(x0 + 1).min(src_w);
            let sx_step = ((x1 - x0) / 4).max(1);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            let mut y = y0;
            while y < y1 {
                let row = y * src_w;
                let mut x = x0;
                while x < x1 {
                    sum += mask[row + x] as u32;
                    cnt += 1;
                    x += sx_step;
                }
                y += sy_step;
            }
            let v = sum as f32 / (cnt.max(1) as f32 * 255.0);
            height[gy * gw + gx] = if invert { 1.0 - v } else { v };
        }
    }

    // 2) Smooth: 3-pass box blur ≈ Gaussian, so the lens rim extends outward smoothly.
    let r = (gw / 40).max(2);
    let mut tmp = vec![0f32; gw * gh];
    for _ in 0..3 {
        box_blur_f32(&mut height, &mut tmp, gw, gh, r);
    }

    // 3) Gradient → displacement (screen px) and directional rim light.
    //    A blurred unit step has a peak slope ≈ 1 / (2.2 r) per cell; normalise so the strongest
    //    edge refracts by MAX_SHIFT_PX * strength.
    let slope_norm = 2.2 * r as f32;
    let shift = MAX_SHIFT_PX * strength;
    // Light from the upper-left (screen space).
    let (lx, ly) = (-0.6f32, -0.8f32);
    let spec_gain = 34.0 * strength.min(1.5);

    let mut dx = vec![0i32; gw * gh];
    let mut dy = vec![0i32; gw * gh];
    let mut spec = vec![0i32; gw * gh];
    let cap = (64.0 * FP_ONE) as i32;
    for y in 0..gh {
        let yu = y.saturating_sub(1);
        let yd = (y + 1).min(gh - 1);
        for x in 0..gw {
            let xl = x.saturating_sub(1);
            let xr = (x + 1).min(gw - 1);
            let gx = (height[y * gw + xr] - height[y * gw + xl]) * 0.5 * slope_norm;
            let gy = (height[yd * gw + x] - height[yu * gw + x]) * 0.5 * slope_norm;
            let gx = gx.clamp(-1.5, 1.5);
            let gy = gy.clamp(-1.5, 1.5);
            let i = y * gw + x;
            // Sample "uphill" (toward the silhouette) → lens magnification near the rim.
            dx[i] = ((-gx * shift * FP_ONE) as i32).clamp(-cap, cap);
            dy[i] = ((-gy * shift * FP_ONE) as i32).clamp(-cap, cap);
            // n·L on the slope; positive = facing the light → highlight, negative → soft shade.
            let ndl = -(gx * lx + gy * ly);
            let s = if ndl >= 0.0 {
                ndl * ndl
            } else {
                -0.45 * ndl * ndl
            };
            spec[i] = (s * spec_gain).round() as i32;
        }
    }

    Some(GlassField {
        gw,
        gh,
        dx,
        dy,
        spec,
    })
}

impl GlassField {
    /// Bilinear sample of (dx_px, dy_px, spec) at a grid position. Displacements are rounded to
    /// whole pixels: the field is smooth, so neighbouring pixels differ by at most ~1 px and the
    /// (already blurred) background shows no stepping.
    #[inline]
    pub fn sample(&self, sx: &GridSample, sy: &GridSample) -> (isize, isize, i32) {
        let r0 = sy.i0 * self.gw;
        let r1 = sy.i1 * self.gw;
        let (a, b, c, d) = (r0 + sx.i0, r0 + sx.i1, r1 + sx.i0, r1 + sx.i1);
        let wa = (sx.w0 * sy.w0) as i64;
        let wb = (sx.w1 * sy.w0) as i64;
        let wc = (sx.w0 * sy.w1) as i64;
        let wd = (sx.w1 * sy.w1) as i64;
        let lerp = |v: &[i32]| -> i64 {
            v[a] as i64 * wa + v[b] as i64 * wb + v[c] as i64 * wc + v[d] as i64 * wd
        };
        // weights sum to 65536 (16 bits) + FP_SHIFT fraction bits
        let total_shift = 16 + FP_SHIFT as i64;
        let half = 1i64 << (total_shift - 1);
        let ddx = ((lerp(&self.dx) + half) >> total_shift) as isize;
        let ddy = ((lerp(&self.dy) + half) >> total_shift) as isize;
        let sp = ((lerp(&self.spec) + 32768) >> 16) as i32;
        (ddx, ddy, sp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disc_mask(w: usize, h: usize) -> Vec<u8> {
        let mut m = vec![0u8; w * h];
        let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, h as f32 / 4.0);
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                if d < r {
                    m[y * w + x] = 255;
                }
            }
        }
        m
    }

    #[test]
    fn degenerate_inputs_return_none() {
        assert!(build_field(&[], 0, 0, false, 1.0).is_none());
        assert!(build_field(&[0; 10], 100, 100, false, 1.0).is_none());
        assert!(build_field(&[0; 100], 10, 10, false, 0.0).is_none());
        assert!(build_field(&[0; 100], 10, 10, false, f32::NAN).is_none());
    }

    #[test]
    fn displacement_is_smooth_no_tiles() {
        // Regression for the "grid tiles" bug: walking across a row of destination pixels,
        // the refraction offset must never jump by more than 1 px between neighbours.
        let (w, h) = (640, 360);
        let mask = disc_mask(w, h);
        let f = build_field(&mask, w, h, false, 2.0).expect("field");
        let dst_w = 2560usize;
        let xs = build_grid_map(
            (0..dst_w).map(|d| (d as f32 + 0.5) * w as f32 / dst_w as f32 - 0.5),
            w,
            f.gw,
        );
        let ys = build_grid_map(
            (0..1440usize).map(|d| (d as f32 + 0.5) * h as f32 / 1440.0 - 0.5),
            h,
            f.gh,
        );
        let mut max_step = 0isize;
        let mut max_abs = 0isize;
        for sy in ys.iter().step_by(37) {
            let mut prev: Option<(isize, isize)> = None;
            for sx in &xs {
                let (dx, dy, _) = f.sample(sx, sy);
                max_abs = max_abs.max(dx.abs()).max(dy.abs());
                if let Some((px, py)) = prev {
                    max_step = max_step.max((dx - px).abs()).max((dy - py).abs());
                }
                prev = Some((dx, dy));
            }
        }
        assert!(max_abs > 4, "effect should be visible (max {max_abs})");
        assert!(
            max_step <= 1,
            "displacement jumps by {max_step} px between neighbours"
        );
    }

    #[test]
    fn flat_mask_has_no_refraction() {
        let (w, h) = (320, 180);
        for v in [0u8, 255] {
            let f = build_field(&vec![v; w * h], w, h, false, 1.0).unwrap();
            assert!(f.dx.iter().chain(f.dy.iter()).all(|&d| d == 0));
        }
    }
}

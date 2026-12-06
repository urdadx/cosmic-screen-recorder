//! Draws a finished frame: background, shadow, rounded video and zoom.
//!
//! Frames are kept in the video's own YUV 4:2:0 format from decoding to
//! encoding, which avoids colour conversions and moves 2.7× less data than
//! RGBA. Each plane (Y, U, V) is drawn by the same routine, using integer
//! bilinear sampling with per-column lookup tables, split across all cores.
//! The same code draws the preview and the export.

use crate::project::{Background, Camera, Fill};

/// Where the video sits inside the frame, in pixels.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
}

pub fn layout(bg: &Background, w: u32, h: u32, src_w: u32, src_h: u32) -> Layout {
    let (w, h) = (w as f32, h as f32);
    if bg.is_none() {
        return Layout {
            x: 0.0,
            y: 0.0,
            w,
            h,
            radius: 0.0,
        };
    }
    let pad = bg.padding.clamp(0.0, 0.3) * w.min(h);
    let (aw, ah) = ((w - 2.0 * pad).max(1.0), (h - 2.0 * pad).max(1.0));
    let aspect = src_w as f32 / src_h.max(1) as f32;
    let (vw, vh) = if aw / ah > aspect {
        (ah * aspect, ah)
    } else {
        (aw, aw / aspect)
    };
    Layout {
        x: (w - vw) / 2.0,
        y: (h - vh) / 2.0,
        w: vw,
        h: vh,
        radius: bg.radius.clamp(0.0, 0.2) * vh,
    }
}

impl Layout {
    fn scaled(&self, k: f32) -> Layout {
        Layout {
            x: self.x * k,
            y: self.y * k,
            w: self.w * k,
            h: self.h * k,
            radius: self.radius * k,
        }
    }
}

/// Signed distance from (px, py) to a rounded rectangle (negative inside).
#[inline]
fn rounded_sdf(px: f32, py: f32, l: &Layout, r: f32) -> f32 {
    let hx = l.w / 2.0;
    let hy = l.h / 2.0;
    let qx = (px - (l.x + hx)).abs() - (hx - r);
    let qy = (py - (l.y + hy)).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// A YUV 4:2:0 frame: Y at full size, then U and V at half size.
pub struct Yuv;

impl Yuv {
    pub fn size(w: u32, h: u32) -> usize {
        (w * h + 2 * (w / 2) * (h / 2)) as usize
    }

    /// Splits a frame into its three planes with their sizes.
    pub fn planes(buf: &[u8], w: u32, h: u32) -> [(&[u8], u32, u32); 3] {
        let (y, rest) = buf.split_at((w * h) as usize);
        let (u, v) = rest.split_at(((w / 2) * (h / 2)) as usize);
        [(y, w, h), (u, w / 2, h / 2), (v, w / 2, h / 2)]
    }

    pub fn planes_mut(buf: &mut [u8], w: u32, h: u32) -> [(&mut [u8], u32, u32); 3] {
        let (y, rest) = buf.split_at_mut((w * h) as usize);
        let (u, v) = rest.split_at_mut(((w / 2) * (h / 2)) as usize);
        [(y, w, h), (u, w / 2, h / 2), (v, w / 2, h / 2)]
    }
}

/// BT.601 limited range, which is what x264 and ffmpeg use by default.
#[inline]
fn rgb_to_yuv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let y = 16.0 + 0.257 * r + 0.504 * g + 0.098 * b;
    let u = 128.0 - 0.148 * r - 0.291 * g + 0.439 * b;
    let v = 128.0 + 0.439 * r - 0.368 * g - 0.071 * b;
    (y, u, v)
}

/// Converts a YUV 4:2:0 frame to RGBA for display (integer BT.601).
pub fn yuv_to_rgba(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let [(yp, _, _), (up, cw, _), (vp, _, _)] = Yuv::planes(src, w, h);
    let (w, cw) = (w as usize, cw as usize);
    par_rows(&mut out, w * 4, |y, row| {
        let y = y as usize;
        let yr = &yp[y * w..(y + 1) * w];
        let ur = &up[(y / 2) * cw..(y / 2) * cw + cw];
        let vr = &vp[(y / 2) * cw..(y / 2) * cw + cw];
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let c = 298 * (yr[x] as i32 - 16) + 128;
            let (d, e) = (ur[(x / 2).min(cw - 1)] as i32 - 128, vr[(x / 2).min(cw - 1)] as i32 - 128);
            px[0] = ((c + 409 * e) >> 8).clamp(0, 255) as u8;
            px[1] = ((c - 100 * d - 208 * e) >> 8).clamp(0, 255) as u8;
            px[2] = ((c + 516 * d) >> 8).clamp(0, 255) as u8;
            px[3] = 255;
        }
    });
    out
}

/// Halves a plane with a 2×2 box filter.
fn halve(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let (w_us, nw_us) = (w as usize, nw as usize);
    let mut out = vec![0u8; nw_us * nh as usize];
    par_rows(&mut out, nw_us, |y, row| {
        let y0 = (2 * y as usize).min(h as usize - 1);
        let y1 = (y0 + 1).min(h as usize - 1);
        let (r0, r1) = (&src[y0 * w_us..(y0 + 1) * w_us], &src[y1 * w_us..(y1 + 1) * w_us]);
        for (x, px) in row.iter_mut().enumerate() {
            let a = (2 * x).min(w_us - 1);
            let b = (a + 1).min(w_us - 1);
            *px = ((r0[a] as u32 + r0[b] as u32 + r1[a] as u32 + r1[b] as u32 + 2) / 4) as u8;
        }
    });
    (out, nw, nh)
}

/// Runs `f(y, row)` for every row of an image (`stride` bytes per row), on
/// all cores.
fn par_rows(out: &mut [u8], stride: usize, f: impl Fn(u32, &mut [u8]) + Sync) {
    let rows = out.len() / stride.max(1);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(rows.max(1));
    let per = rows.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (i, chunk) in out.chunks_mut(per * stride).enumerate() {
            let f = &f;
            s.spawn(move || {
                for (j, row) in chunk.chunks_mut(stride).enumerate() {
                    f((i * per + j) as u32, row);
                }
            });
        }
    });
}

/// Pre-draws the background (fill + shadow) as a YUV frame at the output
/// size. It only changes when the background settings change.
pub fn draw_background(
    bg: &Background,
    w: u32,
    h: u32,
    src_w: u32,
    src_h: u32,
    wallpaper: Option<&[u8]>,
) -> Vec<u8> {
    // Draw in RGB at full size first, then convert.
    let mut rgb = vec![0f32; (w * h * 3) as usize];
    let l = layout(bg, w, h, src_w, src_h);
    let blur = (l.h * 0.05).max(2.0);
    let drop = l.h * 0.02;
    let shadow = bg.shadow && !bg.is_none();
    std::thread::scope(|s| {
        let rows_per = (h as usize).div_ceil(4).max(1);
        for (ci, chunk) in rgb.chunks_mut(rows_per * w as usize * 3).enumerate() {
            let l = &l;
            s.spawn(move || {
                for (ri, row) in chunk.chunks_mut(w as usize * 3).enumerate() {
                    let y = (ci * rows_per + ri) as u32;
                    for x in 0..w {
                        let mut c = match &bg.fill {
                            Fill::None => [0.0, 0.0, 0.0],
                            Fill::Solid(c) => [c[0] as f32, c[1] as f32, c[2] as f32],
                            Fill::Gradient(a, b) => {
                                let t = ((x as f32 / w as f32) + (y as f32 / h as f32)) / 2.0;
                                [
                                    a[0] as f32 + (b[0] as f32 - a[0] as f32) * t,
                                    a[1] as f32 + (b[1] as f32 - a[1] as f32) * t,
                                    a[2] as f32 + (b[2] as f32 - a[2] as f32) * t,
                                ]
                            }
                            Fill::Wallpaper(_) => match wallpaper {
                                Some(px) if px.len() == (w * h * 4) as usize => {
                                    let j = ((y * w + x) * 4) as usize;
                                    [px[j] as f32, px[j + 1] as f32, px[j + 2] as f32]
                                }
                                _ => [40.0, 44.0, 52.0],
                            },
                        };
                        if shadow {
                            let d = rounded_sdf(x as f32 + 0.5, y as f32 + 0.5 - drop, l, l.radius);
                            let t = (1.0 - (d / blur)).clamp(0.0, 1.0);
                            let a = 0.45 * t * t;
                            for ch in &mut c {
                                *ch *= 1.0 - a;
                            }
                        }
                        let i = x as usize * 3;
                        row[i..i + 3].copy_from_slice(&c);
                    }
                }
            });
        }
    });
    let mut out = vec![0u8; Yuv::size(w, h)];
    let [(yp, _, _), (up, cw, ch), (vp, _, _)] = Yuv::planes_mut(&mut out, w, h);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 3;
            yp[y * w as usize + x] = rgb_to_yuv(rgb[i], rgb[i + 1], rgb[i + 2]).0 as u8;
        }
    }
    for y in 0..ch as usize {
        for x in 0..cw as usize {
            // Average the 2×2 block.
            let mut acc = [0f32; 3];
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let i = ((2 * y + dy) * w as usize + 2 * x + dx) * 3;
                acc[0] += rgb[i];
                acc[1] += rgb[i + 1];
                acc[2] += rgb[i + 2];
            }
            let (_, u, v) = rgb_to_yuv(acc[0] / 4.0, acc[1] / 4.0, acc[2] / 4.0);
            up[y * cw as usize + x] = u as u8;
            vp[y * cw as usize + x] = v as u8;
        }
    }
    out
}

/// Fixed-point fractions use 8 bits.
const FRAC: i32 = 256;

/// Renders one output frame (YUV 4:2:0, `w`×`h`) from a source frame
/// (YUV 4:2:0, `src_w`×`src_h`), on top of a pre-drawn background.
#[allow(clippy::too_many_arguments)]
pub fn render(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    background: &[u8],
    bg: &Background,
    cam: Camera,
    w: u32,
    h: u32,
    out: &mut [u8],
) {
    let l = layout(bg, w, h, src_w, src_h);
    let s = cam.scale.max(1.0);
    let (fw, fh) = (w as f32, h as f32);
    // Camera centre in frame pixels, kept so the view stays inside the frame.
    let half_w = fw / (2.0 * s);
    let half_h = fh / (2.0 * s);
    let cx = (l.x + cam.cx * l.w).clamp(half_w, fw - half_w);
    let cy = (l.y + cam.cy * l.h).clamp(half_h, fh - half_h);
    let view = View {
        x0: cx - half_w,
        y0: cy - half_h,
        inv: 1.0 / s,
    };
    let has_bg = background.len() == Yuv::size(w, h);
    let src_planes = Yuv::planes(src, src_w, src_h);
    let empty: [(&[u8], u32, u32); 3] = [(&[], 0, 0), (&[], 0, 0), (&[], 0, 0)];
    let bg_planes = if has_bg { Yuv::planes(background, w, h) } else { empty };
    let fills = [16u8, 128, 128];
    for (p, (dst, pw, ph)) in Yuv::planes_mut(out, w, h).into_iter().enumerate() {
        // Chroma planes are half size: scale everything by their ratio.
        let k = pw as f32 / w as f32;
        let (sp0, mut sw, mut sh) = src_planes[p];
        let bgp = bg_planes[p].0;
        // Bilinear sampling skips source pixels when shrinking more than
        // 2×, which makes text jagged and shimmery. Halve the source with a
        // box filter first until the step is at most 2× (a mipmap).
        let mut mip: Option<Vec<u8>> = None;
        while sw >= 4 && sh >= 4 && (sw as f32 / (l.w * k)) * view.inv > 2.0 {
            let (v, nw, nh) = halve(mip.as_deref().unwrap_or(sp0), sw, sh);
            (sw, sh) = (nw, nh);
            mip = Some(v);
        }
        let sp = mip.as_deref().unwrap_or(sp0);
        draw_plane(
            dst,
            pw,
            ph,
            sp,
            sw,
            sh,
            bgp,
            fills[p],
            &l.scaled(k),
            View {
                x0: view.x0 * k,
                y0: view.y0 * k,
                inv: view.inv,
            },
        );
    }
}

#[derive(Clone, Copy)]
struct View {
    x0: f32,
    y0: f32,
    inv: f32,
}

/// Draws one plane. Output pixel (ox, oy) shows frame point
/// (x0 + (ox+0.5)·inv, y0 + (oy+0.5)·inv).
#[allow(clippy::too_many_arguments)]
fn draw_plane(
    dst: &mut [u8],
    w: u32,
    h: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    bg: &[u8],
    fill: u8,
    l: &Layout,
    v: View,
) {
    let (w_us, sw_us) = (w as usize, sw as usize);
    // Column tables, the same for every row.
    let mut inside_x = vec![false; w_us];
    let mut sx0 = vec![0u32; w_us];
    let mut sx1 = vec![0u32; w_us];
    let mut fx = vec![0i32; w_us];
    let mut bgx = vec![0u32; w_us];
    let su = sw as f32 / l.w;
    for ox in 0..w_us {
        let fxp = v.x0 + (ox as f32 + 0.5) * v.inv;
        inside_x[ox] = fxp >= l.x && fxp < l.x + l.w;
        let u = ((fxp - l.x) * su - 0.5).clamp(0.0, (sw.max(1) - 1) as f32);
        sx0[ox] = u as u32;
        sx1[ox] = (u as u32 + 1).min(sw.saturating_sub(1));
        fx[ox] = ((u - u.floor()) * FRAC as f32) as i32;
        bgx[ox] = (fxp.max(0.0) as u32).min(w - 1);
    }
    let sv = sh as f32 / l.h;
    let rounded = l.radius > 0.5;
    let corner_band = l.radius + v.inv;
    let identity_bg = v.inv == 1.0 && v.x0 == 0.0 && v.y0 == 0.0;

    par_rows(dst, w_us, |oy, row| {
        let fyp = v.y0 + (oy as f32 + 0.5) * v.inv;
        let in_y = fyp >= l.y && fyp < l.y + l.h;
        // Background row.
        if !bg.is_empty() {
            if identity_bg {
                let start = oy as usize * w_us;
                row.copy_from_slice(&bg[start..start + w_us]);
            } else {
                let by = (fyp.max(0.0) as usize).min(h as usize - 1) * w_us;
                for ox in 0..w_us {
                    row[ox] = bg[by + bgx[ox] as usize];
                }
            }
        } else {
            row.fill(fill);
        }
        if !in_y || src.is_empty() {
            return;
        }
        let vv = ((fyp - l.y) * sv - 0.5).clamp(0.0, (sh.max(1) - 1) as f32);
        let y0 = vv as usize;
        let y1 = (y0 + 1).min(sh as usize - 1);
        let fy = ((vv - vv.floor()) * FRAC as f32) as i32;
        let (r0, r1) = (&src[y0 * sw_us..(y0 + 1) * sw_us], &src[y1 * sw_us..(y1 + 1) * sw_us]);
        // Rows near the top or bottom edge need rounded-corner coverage.
        let near_edge = rounded && (fyp < l.y + corner_band || fyp > l.y + l.h - corner_band);
        for ox in 0..w_us {
            if !inside_x[ox] {
                continue;
            }
            let (a, b) = (sx0[ox] as usize, sx1[ox] as usize);
            let f = fx[ox];
            let top = r0[a] as i32 * (FRAC - f) + r0[b] as i32 * f;
            let bot = r1[a] as i32 * (FRAC - f) + r1[b] as i32 * f;
            let val = ((top * (FRAC - fy) + bot * fy) >> 16) as u8;
            if near_edge {
                let fxp = v.x0 + (ox as f32 + 0.5) * v.inv;
                if fxp < l.x + corner_band || fxp > l.x + l.w - corner_band {
                    let d = rounded_sdf(fxp, fyp, l, l.radius);
                    let cover = (0.5 - d / v.inv).clamp(0.0, 1.0);
                    row[ox] = (val as f32 * cover + row[ox] as f32 * (1.0 - cover)) as u8;
                    continue;
                }
            }
            row[ox] = val;
        }
    });
}

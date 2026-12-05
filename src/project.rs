//! The edits made to a recording: trim, zooms and background.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// How long a zoom takes to ease in and out, in seconds.
pub const ZOOM_RAMP: f64 = 0.7;
pub const MIN_ZOOM_LEN: f64 = 0.5;

#[derive(Debug, Clone, PartialEq)]
pub struct Zoom {
    pub start: f64,
    pub end: f64,
    /// 1.0 = no zoom.
    pub scale: f32,
    /// Point to zoom into, as a fraction of the video (0..1).
    pub cx: f32,
    pub cy: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    /// No background: the video fills the frame.
    None,
    Solid([u8; 3]),
    /// Top-left colour, bottom-right colour.
    Gradient([u8; 3], [u8; 3]),
    Wallpaper(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Background {
    pub fill: Fill,
    /// Space around the video, as a fraction of the frame (0..0.25).
    pub padding: f32,
    /// Corner radius as a fraction of the video height (0..0.1).
    pub radius: f32,
    pub shadow: bool,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            fill: Fill::None,
            padding: 0.08,
            radius: 0.025,
            shadow: true,
        }
    }
}

impl Background {
    pub fn is_none(&self) -> bool {
        matches!(self.fill, Fill::None)
    }

    /// Identifies what the pre-drawn background depends on.
    pub fn key(&self, w: u32, h: u32, src_w: u32, src_h: u32) -> u64 {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", self.fill).hash(&mut s);
        self.padding.to_bits().hash(&mut s);
        self.radius.to_bits().hash(&mut s);
        self.shadow.hash(&mut s);
        (w, h, src_w, src_h).hash(&mut s);
        s.finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub start: f64,
    pub end: f64,
    pub zooms: Vec<Zoom>,
    pub bg: Background,
}

/// The visible part of the frame: centre and zoom factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub scale: f32,
    pub cx: f32,
    pub cy: f32,
}

fn ease(t: f64) -> f64 {
    // easeInOutCubic
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

impl Project {
    pub fn new(duration: f64) -> Self {
        Self {
            start: 0.0,
            end: duration,
            zooms: Vec::new(),
            bg: Background::default(),
        }
    }

    /// Changes whenever anything that affects the rendered picture changes.
    pub fn render_key(&self) -> u64 {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}{:?}", self.zooms, self.bg).hash(&mut s);
        s.finish()
    }

    /// Where the camera is at time `t` (seconds, in the original video).
    pub fn camera(&self, t: f64) -> Camera {
        let none = Camera {
            scale: 1.0,
            cx: 0.5,
            cy: 0.5,
        };
        for z in &self.zooms {
            if t < z.start || t > z.end {
                continue;
            }
            let ramp = ZOOM_RAMP.min((z.end - z.start) / 2.0);
            let k = ease(((t - z.start) / ramp).min((z.end - t) / ramp)) as f32;
            return Camera {
                scale: 1.0 + (z.scale - 1.0) * k,
                cx: 0.5 + (z.cx - 0.5) * k,
                cy: 0.5 + (z.cy - 0.5) * k,
            };
        }
        none
    }

    /// Adds a zoom at `t` that fits in the free space around it.
    /// Returns its index, or None if there is no room.
    pub fn add_zoom(&mut self, t: f64, duration: f64) -> Option<usize> {
        let prev_end = self
            .zooms
            .iter()
            .filter(|z| z.end <= t)
            .map(|z| z.end)
            .fold(0.0, f64::max);
        let next_start = self
            .zooms
            .iter()
            .filter(|z| z.start > t)
            .map(|z| z.start)
            .fold(duration, f64::min);
        if self.zooms.iter().any(|z| t >= z.start && t <= z.end) {
            return None;
        }
        let start = t.max(prev_end);
        // Long enough to see and grab on the timeline: a twelfth of the
        // video, between 3 and 25 seconds.
        let len = (duration / 12.0).clamp(3.0, 25.0);
        let end = (start + len).min(next_start);
        if end - start < MIN_ZOOM_LEN {
            return None;
        }
        self.zooms.push(Zoom {
            start,
            end,
            scale: 1.8,
            cx: 0.5,
            cy: 0.5,
        });
        self.zooms
            .sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
        self.zooms.iter().position(|z| z.start == start)
    }

    /// Moves/resizes zoom `i`, keeping it inside the video and clear of its
    /// neighbours.
    pub fn set_zoom_span(&mut self, i: usize, start: f64, end: f64, duration: f64) {
        let lo = if i > 0 { self.zooms[i - 1].end } else { 0.0 };
        let hi = self.zooms.get(i + 1).map(|z| z.start).unwrap_or(duration);
        let mut s = start.max(lo);
        let mut e = end.min(hi);
        if e - s < MIN_ZOOM_LEN {
            if start != self.zooms[i].start {
                s = e - MIN_ZOOM_LEN;
            } else {
                e = s + MIN_ZOOM_LEN;
            }
        }
        if s < lo || e > hi {
            return;
        }
        self.zooms[i].start = s;
        self.zooms[i].end = e;
    }
}

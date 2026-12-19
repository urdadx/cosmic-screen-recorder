//! Drawn over a full-screen still of the chosen screen: drag a rectangle to
//! pick the part of the screen to record.
//!
//! Drawing is done on the CPU, so the still is made once at the window's
//! exact pixel size (see [`fit_rgba`]) and drawn without any scaling; this
//! canvas only adds a shade outside the area, its border and its size.

use cosmic::iced::mouse::{self, Button, Cursor, Interaction};
use cosmic::iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke, Text};
use cosmic::iced::{Color, Point, Rectangle, Size};

/// A rectangle in screen-still pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    /// Smaller than this (in pixels) is treated as no selection.
    pub const MIN: f32 = 16.0;

    pub fn usable(&self) -> bool {
        self.w >= Self::MIN && self.h >= Self::MIN
    }
}

pub struct AreaPicker {
    /// Size of the still, in pixels; it is drawn centred and scaled to fit.
    pub frame_w: f32,
    pub frame_h: f32,
    pub area: Option<Area>,
}

/// Where a `frame_w`×`frame_h` still is drawn in `bounds` (contain fit).
pub fn fit(frame_w: f32, frame_h: f32, bounds: Size) -> Rectangle {
    let k = (bounds.width / frame_w).min(bounds.height / frame_h);
    let (w, h) = (frame_w * k, frame_h * k);
    Rectangle::new(Point::new((bounds.width - w) / 2.0, (bounds.height - h) / 2.0), Size::new(w, h))
}

/// Scales an RGBA picture to fit inside `max_w`×`max_h` pixels, keeping its
/// shape. Returns the new size and pixels.
pub fn fit_rgba(src: &[u8], w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32, Vec<u8>) {
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    let (nw, nh) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
    if (nw, nh) == (w, h) {
        return (w, h, src.to_vec());
    }
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; nw as usize * nh as usize * 4];
    // Bilinear, done once.
    for y in 0..nh as usize {
        let sy = ((y as f64 + 0.5) * h as f64 / nh as f64 - 0.5).clamp(0.0, (h - 1) as f64);
        let (y0, fy) = (sy as usize, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..nw as usize {
            let sx = ((x as f64 + 0.5) * w as f64 / nw as f64 - 0.5).clamp(0.0, (w - 1) as f64);
            let (x0, fx) = (sx as usize, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..4 {
                let p = |xx: usize, yy: usize| src[(yy * w + xx) * 4 + c] as f64;
                let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                let bottom = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                out[(y * nw as usize + x) * 4 + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
            }
        }
    }
    (nw, nh, out)
}

/// Where `area` of the still is drawn in `bounds`.
pub fn on_screen(frame_w: f32, frame_h: f32, bounds: Size, area: Area) -> Rectangle {
    let pic = fit(frame_w, frame_h, bounds);
    let k = pic.width / frame_w;
    Rectangle::new(
        Point::new(pic.x + area.x * k, pic.y + area.y * k),
        Size::new(area.w * k, area.h * k),
    )
}

#[derive(Default)]
pub struct State {
    /// Where the drag started, in still pixels.
    from: Option<Point>,
}

#[derive(Debug, Clone, Copy)]
pub struct SetArea(pub Area);

impl AreaPicker {
    fn picture(&self, bounds: Size) -> Rectangle {
        fit(self.frame_w, self.frame_h, bounds)
    }

    /// Converts a widget point to still pixels, kept inside the still.
    fn to_frame(&self, p: Point, bounds: Size) -> Point {
        let pic = self.picture(bounds);
        let k = pic.width / self.frame_w;
        Point::new(
            ((p.x - pic.x) / k).clamp(0.0, self.frame_w),
            ((p.y - pic.y) / k).clamp(0.0, self.frame_h),
        )
    }

    fn span(a: Point, b: Point) -> Area {
        Area {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            w: (a.x - b.x).abs(),
            h: (a.y - b.y).abs(),
        }
    }
}

impl<Message> canvas::Program<Message, cosmic::Theme> for AreaPicker
where
    Message: From<SetArea>,
{
    type State = State;

    fn update(&self, state: &mut State, event: &Event, bounds: Rectangle, cursor: Cursor) -> Option<Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(Button::Left)) => {
                let p = cursor.position_in(bounds)?;
                let p = self.to_frame(p, bounds.size());
                state.from = Some(p);
                Some(Action::publish(SetArea(Self::span(p, p)).into()).and_capture())
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let from = state.from?;
                let p = cursor.position()?;
                let p = self.to_frame(Point::new(p.x - bounds.x, p.y - bounds.y), bounds.size());
                Some(Action::publish(SetArea(Self::span(from, p)).into()).and_capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(Button::Left)) if state.from.is_some() => {
                state.from = None;
                Some(Action::capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &State,
        renderer: &cosmic::Renderer,
        _theme: &cosmic::Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let pic = self.picture(bounds.size());
        let shade = Color::from_rgba(0.0, 0.0, 0.0, 0.5);
        let Some(area) = self.area.filter(|a| a.w > 0.0 && a.h > 0.0) else {
            f.fill_rectangle(pic.position(), pic.size(), shade);
            return vec![f.into_geometry()];
        };
        let a = on_screen(self.frame_w, self.frame_h, bounds.size(), area);
        // Shade everything outside the chosen area.
        f.fill_rectangle(pic.position(), Size::new(pic.width, a.y - pic.y), shade);
        f.fill_rectangle(
            Point::new(pic.x, a.y + a.height),
            Size::new(pic.width, pic.y + pic.height - a.y - a.height),
            shade,
        );
        f.fill_rectangle(Point::new(pic.x, a.y), Size::new(a.x - pic.x, a.height), shade);
        f.fill_rectangle(
            Point::new(a.x + a.width, a.y),
            Size::new(pic.x + pic.width - a.x - a.width, a.height),
            shade,
        );
        f.stroke(
            &Path::rectangle(a.position(), a.size()),
            Stroke::default().with_color(Color::WHITE).with_width(2.0),
        );
        // Size, under the area (or inside it when there is no room below).
        let label_y = if a.y + a.height + 24.0 < pic.y + pic.height {
            a.y + a.height + 6.0
        } else {
            a.y + a.height - 22.0
        };
        f.fill_text(Text {
            content: format!("{} \u{00d7} {}", area.w.round() as u32, area.h.round() as u32),
            position: Point::new(a.x + 4.0, label_y),
            color: Color::WHITE,
            size: 14.0.into(),
            ..Text::default()
        });
        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, _state: &State, bounds: Rectangle, cursor: Cursor) -> Interaction {
        if cursor.is_over(bounds) {
            Interaction::Crosshair
        } else {
            Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_shape() {
        let src = vec![200u8; 1920 * 1080 * 4];
        let (w, h, px) = fit_rgba(&src, 1920, 1080, 2560, 1600);
        assert_eq!((w, h), (2560, 1440));
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(px.iter().all(|&v| v == 200));
        let (w, h, _) = fit_rgba(&src, 1920, 1080, 1920, 1080);
        assert_eq!((w, h), (1920, 1080));
    }
}

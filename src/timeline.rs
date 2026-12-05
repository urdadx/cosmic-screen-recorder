//! The timeline: a clip track with trim handles, a zoom track with zoom
//! blocks, and the playhead.

use std::time::{Duration, Instant};

use cosmic::iced::mouse::{self, Button, Cursor, Interaction};
use cosmic::iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke, Text};
use cosmic::iced::{Color, Pixels, Point, Rectangle, Size};

use crate::project::{Zoom, MIN_ZOOM_LEN};

pub const HEIGHT: f32 = 100.0;
const MARGIN: f32 = 10.0;
const RULER: (f32, f32) = (0.0, 18.0);
const CLIP: (f32, f32) = (22.0, 54.0);
const ZOOMS: (f32, f32) = (62.0, 94.0);
const GRAB: f32 = 7.0;

#[derive(Debug, Clone)]
pub enum Edit {
    Seek(f64),
    /// Seek and clear the zoom selection.
    SeekDeselect(f64),
    TrimStart(f64),
    TrimEnd(f64),
    Select(Option<usize>),
    ZoomSpan(usize, f64, f64),
    AddZoom(f64),
}

pub struct Timeline<'a> {
    pub duration: f64,
    pub pos: f64,
    pub start: f64,
    pub end: f64,
    pub zooms: &'a [Zoom],
    pub selected: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
enum Drag {
    Playhead,
    TrimStart,
    TrimEnd,
    /// Zoom index, time under the cursor minus zoom start, zoom length.
    Move(usize, f64, f64),
    ZoomStart(usize),
    ZoomEnd(usize),
}

#[derive(Default)]
pub struct State {
    drag: Option<Drag>,
    last_click: Option<(Instant, Point)>,
}

#[derive(Clone, Copy)]
enum Hit {
    TrimStart,
    TrimEnd,
    Clip,
    ZoomStart(usize),
    ZoomEnd(usize),
    ZoomBody(usize),
    ZoomEmpty,
    Ruler,
}

const ACCENT: Color = Color::from_rgb(0.39, 0.73, 0.94);
const ZOOM: Color = Color::from_rgb(0.95, 0.62, 0.30);

impl Timeline<'_> {
    fn x(&self, t: f64, w: f32) -> f32 {
        MARGIN + (t / self.duration.max(0.001)) as f32 * (w - 2.0 * MARGIN)
    }

    fn t(&self, x: f32, w: f32) -> f64 {
        (((x - MARGIN) / (w - 2.0 * MARGIN).max(1.0)) as f64 * self.duration).clamp(0.0, self.duration)
    }

    fn hit(&self, p: Point, w: f32) -> Hit {
        if p.y >= CLIP.0 && p.y <= CLIP.1 {
            let (sx, ex) = (self.x(self.start, w), self.x(self.end, w));
            if (p.x - sx).abs() <= GRAB {
                return Hit::TrimStart;
            }
            if (p.x - ex).abs() <= GRAB {
                return Hit::TrimEnd;
            }
            return Hit::Clip;
        }
        if p.y >= ZOOMS.0 - 4.0 {
            for (i, z) in self.zooms.iter().enumerate() {
                let (zx, ze) = (self.x(z.start, w), self.x(z.end, w));
                if p.x >= zx - GRAB / 2.0 && p.x <= ze + GRAB / 2.0 {
                    if (p.x - zx).abs() <= GRAB {
                        return Hit::ZoomStart(i);
                    }
                    if (p.x - ze).abs() <= GRAB {
                        return Hit::ZoomEnd(i);
                    }
                    return Hit::ZoomBody(i);
                }
            }
            return Hit::ZoomEmpty;
        }
        Hit::Ruler
    }

    fn drag_to(&self, drag: Drag, t: f64) -> Edit {
        match drag {
            Drag::Playhead => Edit::Seek(t),
            Drag::TrimStart => Edit::TrimStart(t.min(self.end - MIN_ZOOM_LEN.min(0.2))),
            Drag::TrimEnd => Edit::TrimEnd(t.max(self.start + MIN_ZOOM_LEN.min(0.2))),
            Drag::Move(i, grab, len) => {
                let s = (t - grab).clamp(0.0, (self.duration - len).max(0.0));
                Edit::ZoomSpan(i, s, s + len)
            }
            Drag::ZoomStart(i) => Edit::ZoomSpan(i, t, self.zooms[i].end),
            Drag::ZoomEnd(i) => Edit::ZoomSpan(i, self.zooms[i].start, t),
        }
    }
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl<Message> canvas::Program<Message, cosmic::Theme> for Timeline<'_>
where
    Message: From<Edit>,
{
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        let w = bounds.width;
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(Button::Left)) => {
                let p = cursor.position_in(bounds)?;
                let t = self.t(p.x, w);
                let double = state
                    .last_click
                    .is_some_and(|(at, q)| at.elapsed() < Duration::from_millis(400) && q.distance(p) < 6.0);
                state.last_click = Some((Instant::now(), p));
                let hit = self.hit(p, w);
                if double && matches!(hit, Hit::ZoomEmpty) {
                    return Some(Action::publish(Edit::AddZoom(t).into()).and_capture());
                }
                let (drag, first) = match hit {
                    Hit::TrimStart => (Drag::TrimStart, None),
                    Hit::TrimEnd => (Drag::TrimEnd, None),
                    Hit::Clip | Hit::Ruler => (Drag::Playhead, Some(Edit::Seek(t))),
                    Hit::ZoomEmpty => (Drag::Playhead, Some(Edit::SeekDeselect(t))),
                    Hit::ZoomStart(i) => (Drag::ZoomStart(i), Some(Edit::Select(Some(i)))),
                    Hit::ZoomEnd(i) => (Drag::ZoomEnd(i), Some(Edit::Select(Some(i)))),
                    Hit::ZoomBody(i) => {
                        let z = &self.zooms[i];
                        (Drag::Move(i, t - z.start, z.end - z.start), Some(Edit::Select(Some(i))))
                    }
                };
                state.drag = Some(drag);
                match first {
                    Some(e) => Some(Action::publish(e.into()).and_capture()),
                    None => Some(Action::capture()),
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let drag = state.drag?;
                let p = cursor.position()?;
                let t = self.t(p.x - bounds.x, w);
                Some(Action::publish(self.drag_to(drag, t).into()).and_capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(Button::Left)) => {
                let drag = state.drag.take()?;
                if matches!(drag, Drag::Playhead) {
                    let p = cursor.position()?;
                    let t = self.t(p.x - bounds.x, w);
                    return Some(Action::publish(Edit::Seek(t).into()).and_capture());
                }
                Some(Action::capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &State,
        renderer: &cosmic::Renderer,
        theme: &cosmic::Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let dark = theme.cosmic().is_dark;
        let text_color = if dark {
            Color::from_rgba(1.0, 1.0, 1.0, 0.7)
        } else {
            Color::from_rgba(0.0, 0.0, 0.0, 0.7)
        };
        let track = if dark {
            Color::from_rgba(1.0, 1.0, 1.0, 0.06)
        } else {
            Color::from_rgba(0.0, 0.0, 0.0, 0.06)
        };
        let full_w = w - 2.0 * MARGIN;

        // Ruler ticks.
        let step = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0]
            .into_iter()
            .find(|s| (self.duration / s) as f32 * 60.0 <= full_w)
            .unwrap_or(600.0);
        let mut t = 0.0;
        while t <= self.duration + 0.001 {
            let x = self.x(t, w);
            f.fill_rectangle(Point::new(x, RULER.1 - 5.0), Size::new(1.0, 5.0), text_color);
            f.fill_text(Text {
                content: clock(t),
                position: Point::new(x + 3.0, RULER.0 + 1.0),
                color: text_color,
                size: Pixels(11.0),
                ..Text::default()
            });
            t += step;
        }

        // Clip track: kept part bright, trimmed parts dim.
        let (sx, ex) = (self.x(self.start, w), self.x(self.end, w));
        let ch = CLIP.1 - CLIP.0;
        f.fill(
            &Path::rounded_rectangle(Point::new(MARGIN, CLIP.0), Size::new(full_w, ch), 6.0.into()),
            track,
        );
        f.fill(
            &Path::rounded_rectangle(Point::new(sx, CLIP.0), Size::new((ex - sx).max(1.0), ch), 6.0.into()),
            Color { a: 0.35, ..ACCENT },
        );
        f.stroke(
            &Path::rounded_rectangle(Point::new(sx, CLIP.0), Size::new((ex - sx).max(1.0), ch), 6.0.into()),
            Stroke::default().with_color(ACCENT).with_width(2.0),
        );
        for x in [sx, ex] {
            f.fill(
                &Path::rounded_rectangle(Point::new(x - 4.0, CLIP.0 - 2.0), Size::new(8.0, ch + 4.0), 3.0.into()),
                ACCENT,
            );
            f.fill_rectangle(Point::new(x - 0.75, CLIP.0 + ch / 2.0 - 6.0), Size::new(1.5, 12.0), Color::WHITE);
        }

        // Zoom track.
        let zh = ZOOMS.1 - ZOOMS.0;
        f.fill(
            &Path::rounded_rectangle(Point::new(MARGIN, ZOOMS.0), Size::new(full_w, zh), 6.0.into()),
            track,
        );
        if self.zooms.is_empty() {
            f.fill_text(Text {
                content: "Double-click here to add a zoom".into(),
                position: Point::new(MARGIN + 10.0, ZOOMS.0 + zh / 2.0 - 7.0),
                color: Color { a: 0.45, ..text_color },
                size: Pixels(12.0),
                ..Text::default()
            });
        }
        for (i, z) in self.zooms.iter().enumerate() {
            let (zx, ze) = (self.x(z.start, w), self.x(z.end, w));
            let rect = Path::rounded_rectangle(Point::new(zx, ZOOMS.0), Size::new((ze - zx).max(2.0), zh), 6.0.into());
            let selected = self.selected == Some(i);
            f.fill(&rect, Color { a: if selected { 0.85 } else { 0.5 }, ..ZOOM });
            if selected {
                f.stroke(&rect, Stroke::default().with_color(Color::WHITE).with_width(2.0));
            }
            if ze - zx > 40.0 {
                f.fill_text(Text {
                    content: format!("{:.1}\u{d7}", z.scale),
                    position: Point::new(zx + 8.0, ZOOMS.0 + zh / 2.0 - 7.0),
                    color: Color::WHITE,
                    size: Pixels(12.0),
                    ..Text::default()
                });
            }
        }

        // Playhead.
        let px = self.x(self.pos, w);
        f.fill_rectangle(Point::new(px - 1.0, RULER.1 - 2.0), Size::new(2.0, HEIGHT - RULER.1), Color::WHITE);
        f.fill(
            &Path::new(|b| {
                b.move_to(Point::new(px - 6.0, RULER.1 - 8.0));
                b.line_to(Point::new(px + 6.0, RULER.1 - 8.0));
                b.line_to(Point::new(px, RULER.1));
                b.close();
            }),
            Color::WHITE,
        );

        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, state: &State, bounds: Rectangle, cursor: Cursor) -> Interaction {
        match state.drag {
            Some(Drag::Move(..)) => return Interaction::Grabbing,
            Some(Drag::Playhead) => return Interaction::Pointer,
            Some(_) => return Interaction::ResizingHorizontally,
            None => {}
        }
        let Some(p) = cursor.position_in(bounds) else {
            return Interaction::default();
        };
        match self.hit(p, bounds.width) {
            Hit::TrimStart | Hit::TrimEnd | Hit::ZoomStart(_) | Hit::ZoomEnd(_) => {
                Interaction::ResizingHorizontally
            }
            Hit::ZoomBody(_) => Interaction::Grab,
            _ => Interaction::Pointer,
        }
    }
}

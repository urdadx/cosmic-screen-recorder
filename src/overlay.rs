//! Drawn over the preview while a zoom is selected: shows the area the zoom
//! will show, and lets you drag or click to move it.

use cosmic::iced::mouse::{self, Button, Cursor, Interaction};
use cosmic::iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke};
use cosmic::iced::{Color, Point, Rectangle, Size};

use crate::render::Layout;

pub struct FocusBox {
    /// Rendered frame size; the picture is centred and scaled to fit.
    pub frame_w: f32,
    pub frame_h: f32,
    /// Where the video sits in the rendered frame.
    pub layout: Layout,
    pub scale: f32,
    pub cx: f32,
    pub cy: f32,
}

#[derive(Default)]
pub struct State {
    dragging: bool,
}

impl FocusBox {
    /// Where the frame is drawn inside the widget (contain fit).
    fn picture(&self, bounds: Size) -> Rectangle {
        let k = (bounds.width / self.frame_w).min(bounds.height / self.frame_h);
        let (w, h) = (self.frame_w * k, self.frame_h * k);
        Rectangle::new(Point::new((bounds.width - w) / 2.0, (bounds.height - h) / 2.0), Size::new(w, h))
    }

    /// The zoomed area in widget coordinates.
    fn area(&self, bounds: Size) -> Rectangle {
        let pic = self.picture(bounds);
        let k = pic.width / self.frame_w;
        let (hw, hh) = (self.frame_w / (2.0 * self.scale), self.frame_h / (2.0 * self.scale));
        let l = &self.layout;
        let cx = (l.x + self.cx * l.w).clamp(hw, self.frame_w - hw);
        let cy = (l.y + self.cy * l.h).clamp(hh, self.frame_h - hh);
        Rectangle::new(
            Point::new(pic.x + (cx - hw) * k, pic.y + (cy - hh) * k),
            Size::new(2.0 * hw * k, 2.0 * hh * k),
        )
    }

    /// Converts a widget point to a focus point (fraction of the video).
    fn focus_at(&self, p: Point, bounds: Size) -> (f32, f32) {
        let pic = self.picture(bounds);
        let k = pic.width / self.frame_w;
        let fx = (p.x - pic.x) / k;
        let fy = (p.y - pic.y) / k;
        let l = &self.layout;
        (((fx - l.x) / l.w).clamp(0.0, 1.0), ((fy - l.y) / l.h).clamp(0.0, 1.0))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SetFocus(pub f32, pub f32);

impl<Message> canvas::Program<Message, cosmic::Theme> for FocusBox
where
    Message: From<SetFocus>,
{
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(Button::Left)) => {
                let p = cursor.position_in(bounds)?;
                state.dragging = true;
                let (x, y) = self.focus_at(p, bounds.size());
                Some(Action::publish(SetFocus(x, y).into()).and_capture())
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging => {
                let p = cursor.position()?;
                let p = Point::new(p.x - bounds.x, p.y - bounds.y);
                let (x, y) = self.focus_at(p, bounds.size());
                Some(Action::publish(SetFocus(x, y).into()).and_capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(Button::Left)) if state.dragging => {
                state.dragging = false;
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
        let a = self.area(bounds.size());
        let shade = Color::from_rgba(0.0, 0.0, 0.0, 0.45);
        // Darken everything outside the zoomed area.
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
            &Path::rounded_rectangle(a.position(), a.size(), 4.0.into()),
            Stroke::default().with_color(Color::WHITE).with_width(2.0),
        );
        let c = a.center();
        f.fill(&Path::circle(c, 4.0), Color::WHITE);
        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, state: &State, bounds: Rectangle, cursor: Cursor) -> Interaction {
        if state.dragging {
            Interaction::Grabbing
        } else if cursor.is_over(bounds) {
            Interaction::Crosshair
        } else {
            Interaction::default()
        }
    }
}

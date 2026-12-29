//! The dragged pick's canvas: a press on the photograph, then how far above it the pointer is until
//! the button comes up, wherever the pointer goes. It draws nothing and decides nothing: which
//! slider moves, and by how much, is [`crate::app`]'s.
use crate::app::message::{Message, pointer::PointerMessage};
use iced::{
    Point, Rectangle, Renderer,
    mouse::{self, Cursor},
    widget::canvas::{self, Action, Event, Geometry},
};
use luxforge_ui::Theme;

/// The canvas over the whole surface; `pixel` finds the view pixel under a point of it.
pub(crate) struct DragPickCanvas<P> {
    pub(crate) pixel: P,
    /// Something is open over the canvas, so a press there is that thing's.
    pub(crate) covered: bool,
}

fn publish(message: PointerMessage) -> Option<Action<Message>> {
    Some(Action::publish(Message::Pointer(message)).and_capture())
}

impl<P: Fn(Point) -> Option<(u32, u32)>> canvas::Program<Message, Theme> for DragPickCanvas<P> {
    /// The height of the press, in window points, while its button is down.
    type State = Option<f32>;

    fn update(
        &self,
        pressed: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if !self.covered => {
                let (x, y) = (self.pixel)(cursor.position_in(bounds)?)?;
                *pressed = Some(cursor.position()?.y);
                publish(PointerMessage::Picked { x, y })
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let up = (*pressed)? - cursor.position()?.y;
                publish(PointerMessage::Dragged { up })
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                pressed.take()?;
                publish(PointerMessage::DragEnded)
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _: &Self::State,
        _: &Renderer,
        _: &Theme,
        _: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        Vec::new()
    }

    fn mouse_interaction(
        &self,
        pressed: &Self::State,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        let over = !self.covered
            && cursor
                .position_in(bounds)
                .is_some_and(|point| (self.pixel)(point).is_some());
        if pressed.is_some() {
            mouse::Interaction::ResizingVertically
        } else if over {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvas::Program;
    use iced::Size;

    /// A press on the photograph is a pick, its moves say how far above it the pointer is, off the
    /// photograph too, and the release ends it; a press off the photograph or under a sheet is not
    /// the canvas's.
    #[test]
    fn a_press_reports_how_far_the_pointer_goes_above_it_until_release() {
        let pixel = |point: Point| (point.x < 100.0).then_some((point.x as u32, point.y as u32));
        let bounds = Rectangle::new(Point::new(10.0, 20.0), Size::new(200.0, 200.0));
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let moved = Event::Mouse(mouse::Event::CursorMoved {
            position: Point::ORIGIN,
        });
        let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let at = |x, y| Cursor::Available(Point::new(x, y));
        let mut canvas = DragPickCanvas {
            pixel,
            covered: false,
        };
        let mut state = None;
        let mut send = |canvas: &DragPickCanvas<_>, event, cursor| {
            canvas
                .update(&mut state, event, bounds, cursor)
                .and_then(|action| action.into_inner().0)
        };
        assert!(send(&canvas, &moved, at(30.0, 90.0)).is_none());
        assert!(send(&canvas, &press, at(150.0, 90.0)).is_none());
        assert!(matches!(
            send(&canvas, &press, at(30.0, 90.0)),
            Some(Message::Pointer(PointerMessage::Picked { x: 20, y: 70 }))
        ));
        assert!(matches!(
            send(&canvas, &moved, at(400.0, 5.0)),
            Some(Message::Pointer(PointerMessage::Dragged { up })) if up == 85.0
        ));
        assert!(matches!(
            send(&canvas, &release, at(400.0, 5.0)),
            Some(Message::Pointer(PointerMessage::DragEnded))
        ));
        assert!(send(&canvas, &moved, at(30.0, 90.0)).is_none());
        canvas.covered = true;
        assert!(send(&canvas, &press, at(30.0, 90.0)).is_none());
    }
}

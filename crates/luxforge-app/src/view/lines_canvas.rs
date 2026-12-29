//! The canvas straight lines are drawn on ([`crate::app::draw_lines`]): a drag adds one, a drag
//! from an end moves that end, and a secondary press on a line removes it. It places every point on
//! the content and publishes whole changes; what they do to the photograph is the app's.
use crate::{
    app::{
        draw_lines::{Ends, LinesData},
        message::{Message, pointer::PointerMessage},
    },
    view::mask_canvas::Placement,
};
use iced::{
    Color, Point, Rectangle, Renderer,
    mouse::{self, Cursor},
    widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke},
};
use luxforge_ui::Theme;

/// How near an end or a line a press catches it, in points.
const CATCH: f32 = 10.0;
/// The shortest drag that is a line, in points.
const LEAST: f32 = 12.0;
const END_RADIUS: f32 = 4.5;
const UNDER_INK: Color = Color::from_rgba(0.0, 0.0, 0.0, 0.55);

/// A line being drawn, or an end being moved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Drag {
    /// The line whose end moves, and whether it is the first; `None` for a new line.
    moves: Option<(usize, bool)>,
    /// The end that stays and the one under the pointer, on the content.
    fixed: [f64; 2],
    free: [f64; 2],
}

pub(crate) struct LinesCanvas<'a> {
    placement: Placement,
    data: LinesData<'a>,
    /// Something is open over the canvas, so a press there is that thing's.
    covered: bool,
}

/// The pointer in canvas points, even once a drag has left the bounds.
fn local(cursor: Cursor, bounds: Rectangle) -> Option<Point> {
    let point = cursor.position()?;
    Some(Point::new(point.x - bounds.x, point.y - bounds.y))
}

fn distance_to_line(point: Point, [a, b]: [Point; 2]) -> f32 {
    let along = b - a;
    let length = along.x * along.x + along.y * along.y;
    let from = point - a;
    let t = if length == 0.0 {
        0.0
    } else {
        ((from.x * along.x + from.y * along.y) / length).clamp(0.0, 1.0)
    };
    point.distance(a + along * t)
}

impl<'a> LinesCanvas<'a> {
    pub(crate) fn new(placement: Placement, data: LinesData<'a>, covered: bool) -> Self {
        Self {
            placement,
            data,
            covered,
        }
    }

    fn content(&self, point: Point) -> Option<[f64; 2]> {
        self.placement.content_point(point).map(|(x, y)| [x, y])
    }

    fn drawn(&self, ends: &Ends) -> Option<[Point; 2]> {
        let place = |[x, y]: [f64; 2]| self.placement.canvas_point_unbounded(x, y);
        Some([place(ends[0])?, place(ends[1])?])
    }

    /// The end nearest `point` that a press there catches: its line, and whether it is the first.
    fn end_at(&self, point: Point) -> Option<(usize, bool)> {
        self.data
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, ends)| Some((index, self.drawn(ends)?)))
            .flat_map(|(index, [a, b])| [((index, true), a), ((index, false), b)])
            .map(|(end, at)| (end, at.distance(point)))
            .filter(|(_, distance)| *distance <= CATCH)
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(end, _)| end)
    }

    fn line_at(&self, point: Point) -> Option<usize> {
        self.data
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, ends)| Some((index, distance_to_line(point, self.drawn(ends)?))))
            .filter(|(_, distance)| *distance <= CATCH)
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(index, _)| index)
    }

    fn publish(message: PointerMessage) -> Option<Action<Message>> {
        Some(Action::publish(Message::Pointer(message)).and_capture())
    }

    fn stroke(&self, frame: &mut Frame, ends: &Ends, accent: Color) {
        let Some([a, b]) = self.drawn(ends) else {
            return;
        };
        let line = Path::line(a, b);
        frame.stroke(
            &line,
            Stroke::default().with_color(UNDER_INK).with_width(3.5),
        );
        frame.stroke(&line, Stroke::default().with_color(accent).with_width(1.5));
        for end in [a, b] {
            frame.fill(&Path::circle(end, END_RADIUS + 1.0), UNDER_INK);
            frame.fill(&Path::circle(end, END_RADIUS), Color::WHITE);
        }
    }
}

impl Drag {
    /// The line this drag leaves, its ends in the order they were drawn.
    fn ends(&self) -> Ends {
        match self.moves {
            Some((_, true)) => [self.free, self.fixed],
            _ => [self.fixed, self.free],
        }
    }
}

impl canvas::Program<Message, Theme> for LinesCanvas<'_> {
    type State = Option<Drag>;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if !self.covered => {
                let point = cursor.position_in(bounds)?;
                // The photograph just changed under the lines: the press waits for its place.
                if !self.data.placed {
                    return Some(Action::capture());
                }
                *state = match self.end_at(point) {
                    Some((index, first)) => {
                        let [a, b] = self.data.lines[index];
                        let (fixed, free) = if first { (b, a) } else { (a, b) };
                        Some(Drag {
                            moves: Some((index, first)),
                            fixed,
                            free,
                        })
                    }
                    None => self.content(point).map(|at| Drag {
                        moves: None,
                        fixed: at,
                        free: at,
                    }),
                };
                Some(Action::request_redraw().and_capture())
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) if !self.covered => {
                let index = self.line_at(cursor.position_in(bounds)?)?;
                *state = None;
                Self::publish(PointerMessage::LineRemoved(index))
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let drag = state.as_mut()?;
                // Off the photograph the end stays where it left it.
                if let Some(at) = local(cursor, bounds).and_then(|point| self.content(point)) {
                    drag.free = at;
                }
                Some(Action::request_redraw().and_capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let ends = state.as_ref()?.ends();
                let moves = state.take()?.moves;
                let long = self
                    .drawn(&ends)
                    .is_some_and(|[a, b]| a.distance(b) >= LEAST);
                let same =
                    moves.is_some_and(|(index, _)| self.data.lines.get(index) == Some(&ends));
                if !long || same {
                    return Some(Action::request_redraw().and_capture());
                }
                Self::publish(PointerMessage::LineDrawn {
                    replaces: moves.map(|(index, _)| index),
                    ends,
                })
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let accent = theme.palette().accent;
        let moving = state.and_then(|drag| drag.moves).map(|(index, _)| index);
        for (index, ends) in self.data.lines.iter().enumerate() {
            if Some(index) != moving {
                self.stroke(&mut frame, ends, accent);
            }
        }
        if let Some(drag) = state {
            self.stroke(&mut frame, &drag.ends(), accent);
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if state.is_some_and(|drag| drag.moves.is_some()) {
            return mouse::Interaction::Grabbing;
        }
        match cursor.position_in(bounds).filter(|_| !self.covered) {
            Some(point) if state.is_none() && self.end_at(point).is_some() => {
                mouse::Interaction::Grab
            }
            Some(_) => mouse::Interaction::Crosshair,
            None => mouse::Interaction::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{brush::ContentMap, view::canvas_view::CanvasView};
    use canvas::Program;
    use iced::Size;

    /// A drag draws a line on the content, one from an end moves that end alone, a speck is
    /// nothing, and a secondary press takes the line under it away.
    #[test]
    fn drags_draw_and_move_lines_and_a_secondary_press_removes_one() {
        let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let map = ContentMap::from_affine((400, 200), (400, 200), identity, identity).unwrap();
        let bounds = Rectangle::new(Point::new(10.0, 20.0), Size::new(400.0, 200.0));
        let view = CanvasView::fit((400.0, 200.0), bounds.size()).unwrap();
        let lines = [[[0.25, 0.25], [0.25, 0.75]]];
        let canvas = |placed, covered| {
            LinesCanvas::new(
                Placement {
                    map: map.clone(),
                    view,
                    scale_factor: 1.0,
                },
                LinesData {
                    map: &map,
                    lines: &lines,
                    placed,
                },
                covered,
            )
        };
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let away = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
        let moved = Event::Mouse(mouse::Event::CursorMoved {
            position: Point::ORIGIN,
        });
        let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        // Canvas points, the bounds standing at (10, 20).
        let drag = |canvas: &LinesCanvas<'_>, from: (f32, f32), to: (f32, f32)| {
            let at = |(x, y): (f32, f32)| Cursor::Available(Point::new(x + 10.0, y + 20.0));
            let mut state = None;
            canvas.update(&mut state, &press, bounds, at(from));
            canvas.update(&mut state, &moved, bounds, at(to));
            canvas
                .update(&mut state, &release, bounds, at(to))
                .and_then(|action| action.into_inner().0)
        };
        let open = canvas(true, false);
        assert!(matches!(
            drag(&open, (200.0, 50.0), (300.0, 60.0)),
            Some(Message::Pointer(PointerMessage::LineDrawn { replaces: None, ends }))
                if ends == [[0.5, 0.25], [0.75, 0.3]].map(|end: [f64; 2]| end)
                    || (ends[1][1] - 0.3).abs() < 1e-6
        ));
        assert!(matches!(
            drag(&open, (103.0, 48.0), (120.0, 40.0)),
            Some(Message::Pointer(PointerMessage::LineDrawn { replaces: Some(0), ends }))
                if ends[1] == [0.25, 0.75] && (ends[0][0] - 0.3).abs() < 1e-6
        ));
        assert!(drag(&open, (200.0, 50.0), (204.0, 50.0)).is_none());
        assert!(drag(&canvas(false, false), (200.0, 50.0), (300.0, 60.0)).is_none());
        assert!(drag(&canvas(true, true), (200.0, 50.0), (300.0, 60.0)).is_none());
        let remove = |x: f32| {
            open.update(
                &mut None,
                &away,
                bounds,
                Cursor::Available(Point::new(x, 120.0)),
            )
            .and_then(|action| action.into_inner().0)
        };
        assert!(matches!(
            remove(115.0),
            Some(Message::Pointer(PointerMessage::LineRemoved(0)))
        ));
        assert!(remove(200.0).is_none());
    }
}

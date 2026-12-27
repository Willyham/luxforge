//! The gestures over the photograph that change the view and never an edit: a drag that pans, a
//! modified wheel that zooms, and a double-click. And [`press_at`], one press over content reported
//! where it lands.
//!
//! [`photo_gestures`] wraps the whole canvas region, the scrollable included, so its points are the
//! window's own and a scrollbar, a comparison's divider or a tool's canvas under it can keep a
//! press: a free drag starts only from a press the content did not take. While the pan key is held
//! it is the other way round, and the press never reaches the content.
//!
//! It publishes nothing while the pointer only moves. Where the pointer is is written to a cell the
//! host reads when a key asks for it, so crossing the photograph rebuilds no view.

use super::decorator::{Decoration, decorate};
use crate::{Element, Theme};
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, mouse};
use iced::{Event, Point, Rectangle, Renderer, Size, Vector, keyboard, window};
use std::cell::Cell;
use std::rc::Rc;

/// Where the pointer is over the photograph's region, in the window's logical pixels; `None` off it
/// or over something drawn above it. Plain numbers, so a host's model can hold it without Iced.
pub type PointerCell = Rc<Cell<Option<(f32, f32)>>>;

/// The logarithmic zoom of one wheel line: about a sixth more or less.
const ZOOM_PER_LINE: f32 = 0.15;
/// How many pixels of a precise wheel make one line, as Iced's scrollable counts them.
const PIXELS_PER_LINE: f32 = 60.0;

/// What a drag over the photograph does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhotoDrag {
    /// Nothing here: every press belongs to the content.
    #[default]
    None,
    /// A press the content leaves pans, and a double-click is reported.
    Free,
    /// The pan key is held: every press pans, whatever tool is under it.
    Held,
}

#[derive(Debug, Clone, Default)]
pub struct PhotoGesturesModel {
    pub drag: PhotoDrag,
    /// The photograph's size at a percentage zoom, which pans only where it is larger than the
    /// region. `None` at Fit.
    pub zoomed: Option<Size>,
    pub pointer: Option<PointerCell>,
}

/// What a gesture asks of the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PhotoGesture {
    /// Scroll by this much, in logical pixels.
    Pan(Vector),
    /// Zoom by a logarithmic increment about a window point.
    Zoom { delta: f32, at: Point },
    /// A double-click at a window point.
    DoubleClick(Point),
}

/// `content`, the photograph's whole region, with its view gestures.
pub fn photo_gestures<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    model: PhotoGesturesModel,
    on_gesture: impl Fn(PhotoGesture) -> M + 'a,
) -> Element<'a, M> {
    decorate(content, Gestures { model, on_gesture })
}

/// `content` with `on_press`, while there is one, answering a left press it did not take: the
/// message for a point relative to the content, or nothing. The wrapper is there either way, so
/// the content keeps its state when the presses start or stop being listened to.
pub fn press_at<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    on_press: Option<impl Fn(Point) -> Option<M> + 'a>,
) -> Element<'a, M> {
    decorate(content, PressAt { on_press })
}

struct Gestures<F> {
    model: PhotoGesturesModel,
    on_gesture: F,
}

#[derive(Default)]
struct GestureState {
    modifiers: keyboard::Modifiers,
    /// Where a drag that pans last was.
    pan_from: Option<Point>,
    click: Option<mouse::Click>,
}

impl<F> Gestures<F> {
    /// What a gesture makes of `event`, before the content sees it: what to publish, and whether
    /// the content must not see it at all.
    fn before(
        &self,
        state: &mut GestureState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> (Option<PhotoGesture>, bool) {
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                state.modifiers = *modifiers;
            }
            Event::Window(window::Event::Unfocused) => state.pan_from = None,
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if state.modifiers.command() => {
                if let Some(at) = cursor.position_over(bounds) {
                    let lines = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => *y,
                        mouse::ScrollDelta::Pixels { y, .. } => y / PIXELS_PER_LINE,
                    };
                    let zoom = PhotoGesture::Zoom {
                        delta: lines * ZOOM_PER_LINE,
                        at,
                    };
                    return ((lines != 0.0).then_some(zoom), true);
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if self.model.drag == PhotoDrag::Held =>
            {
                if let Some(at) = cursor.position_over(bounds) {
                    state.pan_from = self.pannable(bounds).then_some(at);
                    return (None, true);
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let (Some(from), Some(to)) = (state.pan_from, cursor.land().position()) {
                    state.pan_from = Some(to);
                    return ((from != to).then_some(PhotoGesture::Pan(from - to)), true);
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                state.pan_from = None;
            }
            _ => {}
        }
        (None, false)
    }

    /// A left press the content left alone.
    fn free_press(
        &self,
        state: &mut GestureState,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<PhotoGesture> {
        let at = cursor
            .position_over(bounds)
            .filter(|_| self.model.drag == PhotoDrag::Free)?;
        let click = mouse::Click::new(at, mouse::Button::Left, state.click);
        state.click = Some(click);
        if click.kind() == mouse::click::Kind::Double {
            return Some(PhotoGesture::DoubleClick(at));
        }
        state.pan_from = self.pannable(bounds).then_some(at);
        None
    }

    fn pannable(&self, region: Rectangle) -> bool {
        self.model
            .zoomed
            .is_some_and(|size| size.width > region.width || size.height > region.height)
    }
}

impl<'a, M, F: Fn(PhotoGesture) -> M> Decoration<'a, M, Theme, Renderer> for Gestures<F> {
    type State = GestureState;

    fn update(
        &mut self,
        content: &mut Element<'a, M>,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if let Some(pointer) = &self.model.pointer {
            pointer.set(cursor.position_over(bounds).map(|at| (at.x, at.y)));
        }
        let state: &mut GestureState = tree.state.downcast_mut();
        let (gesture, taken) = self.before(state, event, bounds, cursor);
        if let Some(gesture) = gesture {
            shell.publish((self.on_gesture)(gesture));
        }
        if taken {
            shell.capture_event();
            return;
        }
        content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !shell.is_event_captured()
            && let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(gesture) = self.free_press(tree.state.downcast_mut(), bounds, cursor)
        {
            shell.publish((self.on_gesture)(gesture));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        content: &Element<'a, M>,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<GestureState>().pan_from.is_some() {
            mouse::Interaction::Grabbing
        } else if self.model.drag == PhotoDrag::Held && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Grab
        } else {
            content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            )
        }
    }
}

struct PressAt<F> {
    on_press: Option<F>,
}

impl<'a, M, F: Fn(Point) -> Option<M>> Decoration<'a, M, Theme, Renderer> for PressAt<F> {
    type State = ();

    fn update(
        &mut self,
        content: &mut Element<'a, M>,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !shell.is_event_captured()
            && let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(on_press) = &self.on_press
            && let Some(point) = cursor.position_in(layout.bounds())
            && let Some(message) = on_press(point)
        {
            shell.publish(message);
            shell.capture_event();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGION: Rectangle = Rectangle {
        x: 200.0,
        y: 50.0,
        width: 1000.0,
        height: 700.0,
    };

    fn gestures(drag: PhotoDrag, zoomed: Option<Size>) -> Gestures<()> {
        Gestures {
            model: PhotoGesturesModel {
                drag,
                zoomed,
                pointer: None,
            },
            on_gesture: (),
        }
    }

    fn at(x: f32, y: f32) -> mouse::Cursor {
        mouse::Cursor::Available(Point::new(x, y))
    }

    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }

    fn moved() -> Event {
        Event::Mouse(mouse::Event::CursorMoved {
            position: Point::ORIGIN,
        })
    }

    fn released() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }

    const LARGE: Option<Size> = Some(Size::new(3000.0, 2000.0));

    /// A press the content left pans by the pointer's travel, outside the region too, until it
    /// comes up; a photograph that fits its region pans nowhere.
    #[test]
    fn a_free_drag_pans_a_photograph_larger_than_its_region() {
        let free = gestures(PhotoDrag::Free, LARGE);
        let mut state = GestureState::default();
        assert_eq!(
            free.before(&mut state, &press(), REGION, at(400.0, 300.0)),
            (None, false),
            "the content sees the press first"
        );
        assert_eq!(free.free_press(&mut state, REGION, at(400.0, 300.0)), None);
        assert_eq!(
            free.before(&mut state, &moved(), REGION, at(390.0, 305.0)),
            (Some(PhotoGesture::Pan(Vector::new(10.0, -5.0))), true)
        );
        assert_eq!(
            free.before(&mut state, &moved(), REGION, at(90.0, 305.0)),
            (Some(PhotoGesture::Pan(Vector::new(300.0, 0.0))), true)
        );
        free.before(&mut state, &released(), REGION, at(90.0, 305.0));
        assert_eq!(
            free.before(&mut state, &moved(), REGION, at(400.0, 300.0)),
            (None, false)
        );
        for zoomed in [None, Some(Size::new(500.0, 400.0))] {
            let fitted = gestures(PhotoDrag::Free, zoomed);
            let mut state = GestureState::default();
            fitted.free_press(&mut state, REGION, at(400.0, 300.0));
            assert_eq!(state.pan_from, None);
        }
    }

    /// With the pan key held the press never reaches a tool's canvas, at Fit as at a percentage.
    /// Without it, in a tool, every press is the tool's.
    #[test]
    fn a_held_pan_takes_the_press_from_the_tool_and_a_tool_keeps_its_own() {
        for (zoomed, pans) in [(LARGE, true), (None, false)] {
            let held = gestures(PhotoDrag::Held, zoomed);
            let mut state = GestureState::default();
            assert_eq!(
                held.before(&mut state, &press(), REGION, at(400.0, 300.0)),
                (None, true)
            );
            assert_eq!(state.pan_from.is_some(), pans);
        }
        let tool = gestures(PhotoDrag::None, LARGE);
        let mut state = GestureState::default();
        assert_eq!(
            tool.before(&mut state, &press(), REGION, at(400.0, 300.0)),
            (None, false)
        );
        assert_eq!(tool.free_press(&mut state, REGION, at(400.0, 300.0)), None);
        assert_eq!(state.pan_from, None);
    }

    /// The wheel zooms about the pointer only with the modifier held, and only over the region;
    /// otherwise the content scrolls.
    #[test]
    fn a_modified_wheel_zooms_about_the_pointer() {
        let free = gestures(PhotoDrag::Free, LARGE);
        let mut state = GestureState::default();
        let wheel = |delta| Event::Mouse(mouse::Event::WheelScrolled { delta });
        let line = wheel(mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 });
        assert_eq!(
            free.before(&mut state, &line, REGION, at(400.0, 300.0)),
            (None, false)
        );
        let held = Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::COMMAND,
        ));
        free.before(&mut state, &held, REGION, at(400.0, 300.0));
        let zoom = |delta| {
            let at = Point::new(400.0, 300.0);
            (Some(PhotoGesture::Zoom { delta, at }), true)
        };
        let over = at(400.0, 300.0);
        assert_eq!(free.before(&mut state, &line, REGION, over), zoom(0.15));
        let pixels = wheel(mouse::ScrollDelta::Pixels { x: 3.0, y: -60.0 });
        assert_eq!(free.before(&mut state, &pixels, REGION, over), zoom(-0.15));
        assert_eq!(
            free.before(&mut state, &line, REGION, at(20.0, 300.0)),
            (None, false)
        );
    }
}

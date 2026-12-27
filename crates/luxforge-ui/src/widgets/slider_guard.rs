//! The rail's own pointer over Iced's slider, which draws the handle and answers the arrow keys.
//!
//! Iced's slider reads the pointer over the rail's whole width but draws the handle inside its own
//! radius, and jumps the handle to every press, so pressing a handle would move it. The guard takes
//! the presses instead and reads them on the scale the handle is drawn on:
//!
//! - A press on the handle takes hold of it where it was pressed, and publishes nothing until the
//!   pointer moves.
//! - A press elsewhere on the rail puts the handle under the pointer, except with Option held,
//!   where it stays and a fine drag starts from it.
//! - Option while dragging moves the handle by a tenth of the pointer's travel, on the fine step,
//!   from where it stood; letting Option go keeps the handle there too. Shift snaps to the ×10 step.
//!
//! A gesture that published nothing ends without a release. Panel scrolling never edits, and a
//! disabled rail starts nothing, though it still follows the modifiers and lets a gesture end.

use super::decorator::Decoration;
use super::wheel::FINE;
use crate::{Element, Theme, geometry, theme};
use iced::advanced::{Clipboard, Layout, Shell, mouse, widget::Tree};
use iced::{
    Event, Rectangle, Renderer,
    keyboard::{self, Key, key::Named},
    touch,
};

pub(super) struct SliderGuard<'a, M> {
    pub enabled: bool,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub shift_step: f64,
    pub fine_step: f64,
    pub on_value: Box<dyn Fn(f64) -> M + 'a>,
    pub on_release: M,
}

#[derive(Default)]
pub(super) struct GuardState {
    modifiers: keyboard::Modifiers,
    /// An arrow key is stepping the value.
    stepping: bool,
    grab: Option<Grab>,
}

/// A held handle: where it stands and how the pointer holds it, in points from the rail's left
/// edge.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Grab {
    /// The handle's rail fraction before any step snaps it, so slow drags lose nothing.
    fraction: f64,
    /// How far right of the handle's centre the pointer holds it.
    offset: f32,
    /// The pointer's last position.
    x: f32,
    /// This gesture has published a value, so its end is published too.
    published: bool,
}

impl Grab {
    /// A press at `x` on a rail `width` wide whose handle stands at `fraction`.
    fn new(x: f32, width: f32, fraction: f64, fine: bool) -> Self {
        let offset = x - geometry::handle_center(width, theme::THUMB_RADIUS, fraction);
        let (fraction, offset) = if fine || offset.abs() <= theme::THUMB_RADIUS {
            (fraction, offset)
        } else {
            (geometry::fraction_at(width, theme::THUMB_RADIUS, x), 0.0)
        };
        Self {
            fraction,
            offset,
            x,
            published: false,
        }
    }

    /// The pointer moved to `x`: the fraction the handle now stands at.
    fn moved(&mut self, x: f32, width: f32, fine: bool) -> f64 {
        let radius = theme::THUMB_RADIUS;
        if fine {
            let travel = (width - 2.0 * radius).max(1.0);
            let by = f64::from((x - self.x) * FINE / travel);
            self.fraction = (self.fraction + by).clamp(0.0, 1.0);
            self.offset = x - geometry::handle_center(width, radius, self.fraction);
        } else {
            self.fraction = geometry::fraction_at(width, radius, x - self.offset);
        }
        self.x = x;
        self.fraction
    }
}

impl<M: Clone> SliderGuard<'_, M> {
    /// The value at `fraction` of the rail, on the step the modifiers choose. Both ends are always
    /// reached exactly.
    fn value_at(&self, fraction: f64, modifiers: keyboard::Modifiers) -> f64 {
        if fraction <= 0.0 {
            return self.min;
        }
        if fraction >= 1.0 {
            return self.max;
        }
        let step = if modifiers.alt() {
            self.fine_step
        } else if modifiers.shift() {
            self.shift_step
        } else {
            self.step
        };
        let raw = fraction * (self.max - self.min);
        let from_min = if step > 0.0 {
            (raw / step).round() * step
        } else {
            raw
        };
        (self.min + from_min).min(self.max)
    }

    /// Publishes the held handle's value when it differs from the one shown.
    fn publish(&mut self, state: &mut GuardState, shell: &mut Shell<'_, M>) {
        let Some(grab) = &mut state.grab else {
            return;
        };
        let value = self.value_at(grab.fraction, state.modifiers);
        if (value - self.value).abs() > f64::EPSILON {
            grab.published = true;
            self.value = value;
            shell.publish((self.on_value)(value));
        }
    }

    /// Handles one pointer event, or a change of the modifiers its drags read, and answers whether
    /// it was the rail's. A press starts a gesture only while the rail is enabled; the modifiers
    /// and a gesture's end are heard either way, so neither goes stale nor is a draft left open
    /// by a rail disabled for a moment.
    fn pointer(
        &mut self,
        state: &mut GuardState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        shell: &mut Shell<'_, M>,
    ) -> bool {
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                state.modifiers = *modifiers;
                false
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. })
                if self.enabled =>
            {
                let Some(position) = cursor.position_over(bounds) else {
                    return false;
                };
                let fraction = geometry::fraction_from_value(self.min, self.max, self.value);
                let grab = Grab::new(
                    position.x - bounds.x,
                    bounds.width,
                    fraction,
                    state.modifiers.alt(),
                );
                let jumped = grab.fraction != fraction;
                state.grab = Some(grab);
                if jumped {
                    self.publish(state, shell);
                }
                true
            }
            Event::Mouse(mouse::Event::CursorMoved { .. })
            | Event::Touch(touch::Event::FingerMoved { .. })
                if self.enabled =>
            {
                let (Some(grab), Some(position)) = (&mut state.grab, cursor.land().position())
                else {
                    return false;
                };
                let x = position.x - bounds.x;
                // A move that leaves the pointer where it was, or only takes it up or down, must
                // not snap a value that lies between two steps.
                if x != grab.x {
                    grab.moved(x, bounds.width, state.modifiers.alt());
                    self.publish(state, shell);
                }
                true
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                if state.grab.take().is_some_and(|grab| grab.published) {
                    shell.publish(self.on_release.clone());
                }
                false
            }
            _ => false,
        }
    }
}

/// Whether Iced's slider sees `event`: never a press, which is the guard's, nor the wheel, which it
/// would take as an edit with Ctrl held; and nothing else while disabled but the modifiers, whose
/// changes it would otherwise miss.
fn forwards_to_slider(event: &Event, enabled: bool) -> bool {
    match event {
        Event::Keyboard(keyboard::Event::ModifiersChanged(_)) => true,
        Event::Mouse(mouse::Event::WheelScrolled { .. } | mouse::Event::ButtonPressed(_))
        | Event::Touch(touch::Event::FingerPressed { .. }) => false,
        _ => enabled,
    }
}

impl<'a, M: Clone + 'a> Decoration<'a, M, Theme, Renderer> for SliderGuard<'a, M> {
    type State = GuardState;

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
        let state = tree.state.downcast_mut::<GuardState>();
        if self.pointer(state, event, layout.bounds(), cursor, shell) {
            shell.capture_event();
        }
        if matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyReleased {
                key: Key::Named(Named::ArrowUp | Named::ArrowDown),
                ..
            })
        ) && state.stepping
        {
            state.stepping = false;
            shell.publish(self.on_release.clone());
            shell.capture_event();
            return;
        }
        // The wheel stays uncaptured, so the containing panel may scroll.
        if !forwards_to_slider(event, self.enabled) {
            return;
        }
        if matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::ArrowUp | Named::ArrowDown),
                ..
            })
        ) && cursor.is_over(layout.bounds())
        {
            state.stepping = true;
        }
        let modifiers = state.modifiers;
        if modifiers.alt() && cursor.is_over(layout.bounds()) {
            match event {
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(Named::ArrowUp),
                    ..
                }) => {
                    shell.publish((self.on_value)(
                        (self.value + self.fine_step).clamp(self.min, self.max),
                    ));
                    shell.capture_event();
                    return;
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(Named::ArrowDown),
                    ..
                }) => {
                    shell.publish((self.on_value)(
                        (self.value - self.fine_step).clamp(self.min, self.max),
                    ));
                    shell.capture_event();
                    return;
                }
                _ => {}
            }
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
        if !self.enabled {
            mouse::Interaction::None
        } else if tree.state.downcast_ref::<GuardState>().grab.is_some() {
            // Winit has no closed hand on Windows, where Iced's slider shows the pointer too.
            if cfg!(target_os = "windows") {
                mouse::Interaction::Pointer
            } else {
                mouse::Interaction::Grabbing
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Point;

    const RAIL: Rectangle = Rectangle {
        x: 100.0,
        y: 50.0,
        width: 276.0,
        height: theme::SLIDER_RAIL_HEIGHT,
    };

    #[derive(Debug, Clone, PartialEq)]
    enum Message {
        Value(f64),
        Release,
    }

    /// Exposure's rail over `value`, with the state its tree keeps between views.
    struct Rail {
        value: f64,
        enabled: bool,
        state: GuardState,
    }

    impl Rail {
        fn at(value: f64) -> Self {
            Self {
                value,
                enabled: true,
                state: GuardState::default(),
            }
        }

        fn hold(&mut self, modifiers: keyboard::Modifiers) {
            let changed = Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers));
            assert_eq!(self.send(changed, 0.0), []);
        }

        /// One event with the pointer at `x` along the rail; the value it publishes is what the
        /// next view shows, as the host's would be.
        fn send(&mut self, event: Event, x: f32) -> Vec<Message> {
            let mut published = Vec::new();
            let mut shell = Shell::new(&mut published);
            let mut guard = SliderGuard {
                enabled: self.enabled,
                value: self.value,
                min: -5.0,
                max: 5.0,
                step: 0.01,
                shift_step: 0.1,
                fine_step: 0.001,
                on_value: Box::new(Message::Value),
                on_release: Message::Release,
            };
            guard.pointer(
                &mut self.state,
                &event,
                RAIL,
                mouse::Cursor::Available(RAIL.position() + iced::Vector::new(x, 6.0)),
                &mut shell,
            );
            self.value = guard.value;
            published
        }

        fn press(&mut self, x: f32) -> Vec<Message> {
            self.send(
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                x,
            )
        }

        fn drag(&mut self, x: f32) -> Vec<Message> {
            self.send(
                Event::Mouse(mouse::Event::CursorMoved {
                    position: Point::ORIGIN,
                }),
                x,
            )
        }

        fn release(&mut self) -> Vec<Message> {
            self.send(
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                0.0,
            )
        }

        fn thumb(&self) -> f32 {
            geometry::handle_center(
                RAIL.width,
                theme::THUMB_RADIUS,
                geometry::fraction_from_value(-5.0, 5.0, self.value),
            )
        }
    }

    /// Anywhere on the thumb, at either end of the rail and between two steps: a press, a move that
    /// goes nowhere and the release publish nothing, so a click or the first half of a double-click
    /// commits nothing.
    #[test]
    fn pressing_the_thumb_never_changes_the_value() {
        for value in [-5.0, 2.5, 2.5037, 5.0] {
            for off in [-6.5, 0.0, 6.5] {
                let mut rail = Rail::at(value);
                let x = rail.thumb() + off;
                assert_eq!(rail.press(x), [], "{value} pressed {off} from its centre");
                assert_eq!(rail.drag(x), [], "{value}");
                assert_eq!(rail.release(), [], "{value}");
            }
        }
    }

    /// The thumb keeps the distance it was grabbed at, and follows on the scale it is drawn on.
    #[test]
    fn a_drag_keeps_the_grab_offset_and_ends_with_one_release() {
        let mut rail = Rail::at(0.0);
        let held = rail.thumb() + 5.0;
        rail.press(held);
        // 65.5 pt is a quarter of the 262 pt the thumb travels.
        assert_eq!(rail.drag(held + 65.5), [Message::Value(2.5)]);
        assert_eq!(rail.drag(held + 500.0), [Message::Value(5.0)]);
        assert_eq!(rail.drag(held), [Message::Value(0.0)]);
        assert_eq!(rail.release(), [Message::Release]);
        assert_eq!(rail.drag(held + 65.5), [], "the thumb is let go");
    }

    #[test]
    fn a_press_on_the_rail_puts_the_thumb_under_the_pointer() {
        let mut rail = Rail::at(0.0);
        let x = geometry::handle_center(RAIL.width, theme::THUMB_RADIUS, 0.75);
        assert_eq!(rail.press(x), [Message::Value(2.5)]);
        assert!((rail.thumb() - x).abs() < 1e-3);
        assert_eq!(rail.release(), [Message::Release]);
    }

    /// Option moves the thumb a tenth as far, on the fine step, from where it stood, and neither
    /// pressing nor letting go of it moves the thumb.
    #[test]
    fn option_drags_at_a_tenth_speed_without_a_jump() {
        let mut rail = Rail::at(0.0);
        let x = rail.thumb();
        rail.press(x);
        rail.drag(x + 65.5);
        assert_eq!(rail.value, 2.5);
        rail.hold(keyboard::Modifiers::ALT);
        rail.drag(x + 65.5 + 26.2);
        assert!((rail.value - 2.6).abs() < 1e-9, "{}", rail.value);
        rail.hold(keyboard::Modifiers::empty());
        rail.drag(x + 65.5 + 52.4);
        assert!((rail.value - 3.6).abs() < 1e-9, "{}", rail.value);
        // A press on the rail with Option held leaves the thumb where it is.
        rail.release();
        rail.hold(keyboard::Modifiers::ALT);
        assert_eq!(rail.press(10.0), []);
        rail.drag(10.0 + 26.2);
        assert!((rail.value - 3.7).abs() < 1e-9, "{}", rail.value);
    }

    #[test]
    fn shift_snaps_to_the_coarse_step() {
        let mut rail = Rail::at(0.0);
        let x = rail.thumb();
        rail.press(x);
        rail.hold(keyboard::Modifiers::SHIFT);
        rail.drag(x + 10.0);
        assert!((rail.value - 0.4).abs() < 1e-9, "{}", rail.value);
    }

    /// A rail disabled under a gesture pauses it, and still hears it end.
    #[test]
    fn a_disabled_rail_starts_nothing_and_ends_a_gesture() {
        let mut rail = Rail::at(0.0);
        rail.enabled = false;
        assert_eq!(rail.press(200.0), []);
        assert_eq!(rail.drag(210.0), []);
        rail.enabled = true;
        rail.press(200.0);
        rail.enabled = false;
        assert_eq!(rail.drag(250.0), []);
        assert_eq!(rail.release(), [Message::Release]);
        rail.enabled = true;
        assert_eq!(rail.drag(250.0), []);
    }

    /// Shift let go while the rail is disabled is not still held once it is enabled again.
    #[test]
    fn a_disabled_rail_follows_the_modifiers() {
        let mut rail = Rail::at(0.0);
        rail.hold(keyboard::Modifiers::SHIFT);
        rail.enabled = false;
        rail.hold(keyboard::Modifiers::empty());
        rail.enabled = true;
        let x = rail.thumb();
        rail.press(x);
        rail.drag(x + 10.0);
        assert!((rail.value - 0.38).abs() < 1e-9, "{}", rail.value);
        // Iced's slider, which steps with Shift on the arrows, hears it too.
        let released = Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::empty(),
        ));
        assert!(forwards_to_slider(&released, false));
    }

    #[test]
    fn the_wheel_and_presses_never_reach_iced_slider_and_a_disabled_rail_is_inert() {
        let wheel = Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
        });
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let up = Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::ArrowUp),
            modified_key: Key::Named(Named::ArrowUp),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::ArrowUp),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        });
        for enabled in [true, false] {
            assert!(!forwards_to_slider(&wheel, enabled));
            assert!(!forwards_to_slider(&press, enabled));
            assert_eq!(forwards_to_slider(&up, enabled), enabled);
        }
    }
}

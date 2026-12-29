//! The crop frame canvas: it draws the draft and turns pointer events into draft gestures.
//!
//! The canvas owns no editing state. It borrows the draft for one `view` call, maps pointer
//! positions into box space and publishes messages; every change to the draft happens in
//! [`crate::app`]'s update, so the same gestures are reachable from the API without
//! simulating a pointer.
//!
//! The input stage under the frame is drawn by the photo surface, turned and dimmed as
//! [`stage_turn`] places it. That rotation is the GPU's display filter, not the reference sampler:
//! the committed render is the reference. The canvas never rasterizes a pixel itself.
use crate::{
    app::message::{Message, crop::CropMessage, crop::CropPointer},
    crop_draft::{Corner, CropDraft, Handle},
    state::canvas::CropGuides,
    view::canvas_view::CanvasView,
};
use iced::{
    Color, Point, Rectangle, Renderer, Size,
    mouse::{self, Cursor},
    widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke},
};
use luxforge_ui::Theme;

/// The hit radius of a handle in logical pixels: a corner answers inside a 16 pt square, larger than
/// its drawn 9 pt square, and an edge along its whole length.
const HIT_RADIUS: f32 = 8.0;
/// How much of the source stays visible outside the crop rectangle.
const DIM_OPACITY: f32 = 0.35;

/// What a drag on the image does right now. The app decides, from Space and the panel's guide
/// toggle, so the mode is observable state rather than a hidden canvas mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Handles, sides and moving the composition.
    Frame,
    /// Space is held: the drag scrolls the surrounding scrollable and never touches the draft.
    Pan,
    /// The panel's Straighten toggle is on: the drag draws a levelling guide.
    Guide,
}

/// The canvas's own ephemeral pointer bookkeeping. It holds no editing state: only where a Space
/// drag last was, so the next move can be expressed as a scroll delta.
#[derive(Debug, Default)]
pub(crate) struct Interaction {
    pan_from: Option<Point>,
}

/// Where the photo surface draws the crop layer's input stage under this canvas: the unrotated
/// stage at the display scale, centred on the box centre, turned by the draft angle about that
/// centre, at full opacity inside the crop rectangle and dimmed outside it. The rotation is the
/// geometry contract's own matrix, so a positive angle turns the stage clockwise on screen with no
/// sign flip, and the turned stage's bounding box is the box this canvas draws the frame in.
pub(crate) fn stage_turn(draft: &CropDraft, view: CanvasView) -> luxforge_ui::Turn {
    let (box_width, box_height) = draft.box_size();
    let centre = view.canvas_point(box_width / 2.0, box_height / 2.0);
    let (stage_width, stage_height) = draft.stage_size();
    let size = Size::new(
        stage_width as f32 * view.scale,
        stage_height as f32 * view.scale,
    );
    let (x, y, width, height) = draft.frame();
    luxforge_ui::Turn {
        rect: Rectangle::new(
            Point::new(centre.x - size.width / 2.0, centre.y - size.height / 2.0),
            size,
        ),
        angle: draft.angle().to_radians() as f32,
        bright: view.canvas_rect(x, y, width, height),
        dim: DIM_OPACITY,
    }
}

/// The crop frame over one truncated preview. Borrowed from the app for the duration of `view`.
pub(crate) struct CropCanvas<'a> {
    draft: &'a CropDraft,
    /// The crop box as it is drawn in this canvas: the shared canvas view, over box pixels.
    view: CanvasView,
    mode: Mode,
    /// Option (Alt) is held, so a handle scales uniformly about the centre.
    option: bool,
    /// The guides inside the frame, and which way round they are drawn.
    guides: (CropGuides, u8),
}

impl<'a> CropCanvas<'a> {
    pub(crate) fn new(
        draft: &'a CropDraft,
        view: CanvasView,
        mode: Mode,
        option: bool,
        guides: (CropGuides, u8),
    ) -> Self {
        Self {
            draft,
            view,
            mode,
            option,
            guides,
        }
    }

    /// What a press at this canvas point would grab.
    fn handle_at(&self, point: Point) -> Handle {
        match self.mode {
            Mode::Guide => Handle::Guide,
            Mode::Pan => Handle::Move,
            Mode::Frame => self.draft.hit(
                self.view.stage_point(point),
                self.view.tolerance(HIT_RADIUS),
            ),
        }
    }

    fn pointer(&self, pointer: CropPointer) -> Action<Message> {
        Action::publish(Message::Crop(CropMessage::Pointer(pointer))).and_capture()
    }
}

/// The pointer position in canvas-local logical pixels, even once a drag has left the bounds.
fn local(cursor: Cursor, bounds: Rectangle) -> Option<Point> {
    cursor
        .position()
        .map(|point| Point::new(point.x - bounds.x, point.y - bounds.y))
}

impl canvas::Program<Message, Theme> for CropCanvas<'_> {
    type State = Interaction;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let point = cursor.position_in(bounds)?;
                if self.mode == Mode::Pan {
                    state.pan_from = Some(point);
                    return Some(Action::capture());
                }
                let handle = self.handle_at(point);
                let (x, y) = self.view.stage_point(point);
                Some(self.pointer(CropPointer::Begin { handle, x, y }))
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let point = local(cursor, bounds)?;
                if let Some(from) = state.pan_from {
                    state.pan_from = Some(point);
                    // A Space drag scrolls the surface; the draft is untouched.
                    return Some(
                        Action::publish(Message::Crop(CropMessage::Pan {
                            dx: from.x - point.x,
                            dy: from.y - point.y,
                        }))
                        .and_capture(),
                    );
                }
                if !self.draft.dragging() {
                    return None;
                }
                let (x, y) = self.view.stage_point(point);
                Some(self.pointer(CropPointer::Drag {
                    x,
                    y,
                    option: self.option,
                }))
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.pan_from.take().is_some() {
                    return Some(Action::capture());
                }
                if !self.draft.dragging() {
                    return None;
                }
                Some(self.pointer(CropPointer::End))
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let (x, y, width, height) = self.draft.frame();
        let rect = self.view.canvas_rect(x, y, width, height);
        let border = Color::from_rgba(1.0, 1.0, 1.0, 0.9);
        let guides = Color::from_rgba(1.0, 1.0, 1.0, 0.35);
        frame.stroke_rectangle(
            rect.position(),
            rect.size(),
            Stroke::default().with_color(border).with_width(1.0),
        );
        for line in guide_lines(self.guides.0, self.guides.1, rect) {
            let path = Path::new(|path| {
                for (index, point) in line.iter().enumerate() {
                    if index == 0 {
                        path.move_to(*point);
                    } else {
                        path.line_to(*point);
                    }
                }
            });
            frame.stroke(&path, Stroke::default().with_color(guides).with_width(1.0));
        }
        // Eight handles, drawn at the same size whatever the zoom: a square on each corner and a bar
        // along each edge at its midpoint, as the crop board draws them.
        for (point, size) in handle_shapes(self.draft.handle_points()) {
            let centre = self.view.canvas_point(point.0, point.1);
            frame.fill(
                &Path::rounded_rectangle(
                    Point::new(centre.x - size.width / 2.0, centre.y - size.height / 2.0),
                    size,
                    luxforge_ui::theme::CROP_CORNER_RADIUS.into(),
                ),
                Color::WHITE,
            );
        }
        if let Some((from, to)) = self.draft.guide_line() {
            frame.stroke(
                &Path::line(
                    self.view.canvas_point(from.0, from.1),
                    self.view.canvas_point(to.0, to.1),
                ),
                Stroke::default()
                    .with_color(Color::from_rgb(1.0, 0.85, 0.2))
                    .with_width(2.0),
            );
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if state.pan_from.is_some() {
            return mouse::Interaction::Grabbing;
        }
        if self.mode == Mode::Pan {
            return mouse::Interaction::Grab;
        }
        if self.mode == Mode::Guide {
            return mouse::Interaction::Crosshair;
        }
        let Some(point) = cursor.position_in(bounds) else {
            return mouse::Interaction::None;
        };
        cursor_for(self.handle_at(point))
    }
}

/// The guides inside `rect`, each a polyline. They are laid out in the unit square and stretched to
/// the frame, but for the diagonals, which keep 45 degrees, and the grid, whose cells stay square.
/// `turn` mirrors the triangles, and the spiral across (its low bit) and down (its high one).
fn guide_lines(guides: CropGuides, turn: u8, rect: Rectangle) -> Vec<Vec<Point>> {
    let at = |x: f32, y: f32| Point::new(rect.x + rect.width * x, rect.y + rect.height * y);
    let crossed = |steps: [f32; 2]| -> Vec<Vec<Point>> {
        steps
            .into_iter()
            .flat_map(|step| {
                [
                    vec![at(step, 0.0), at(step, 1.0)],
                    vec![at(0.0, step), at(1.0, step)],
                ]
            })
            .collect()
    };
    let (width, height) = (rect.width, rect.height);
    let short = width.min(height);
    if short <= 0.0 {
        return Vec::new();
    }
    match guides {
        CropGuides::None => Vec::new(),
        CropGuides::Thirds => crossed([1.0 / 3.0, 2.0 / 3.0]),
        CropGuides::GoldenRatio => crossed([1.0 - 1.0 / GOLDEN, 1.0 / GOLDEN]),
        CropGuides::Diagonals => {
            let (x, y) = (short / width, short / height);
            vec![
                vec![at(0.0, 0.0), at(x, y)],
                vec![at(1.0, 0.0), at(1.0 - x, y)],
                vec![at(0.0, 1.0), at(x, 1.0 - y)],
                vec![at(1.0, 1.0), at(1.0 - x, 1.0 - y)],
            ]
        }
        CropGuides::Triangles => {
            // The foot, along the diagonal, of the perpendicular from each other corner.
            let foot = width * width / (width * width + height * height);
            let mirror = |x: f32, y: f32| at(if turn & 1 == 1 { 1.0 - x } else { x }, y);
            vec![
                vec![mirror(0.0, 0.0), mirror(1.0, 1.0)],
                vec![mirror(1.0, 0.0), mirror(foot, foot)],
                vec![mirror(0.0, 1.0), mirror(1.0 - foot, 1.0 - foot)],
            ]
        }
        CropGuides::GoldenSpiral => {
            const TURNS: usize = 9;
            const STEPS: usize = 16;
            // What is left of a golden rectangle, each turn taking a square off its left, top,
            // right or bottom and a quarter circle through it.
            let (mut x, mut y, mut w, mut h) = (0.0f32, 0.0f32, GOLDEN, 1.0f32);
            let mut line = Vec::with_capacity(TURNS * STEPS + 1);
            for turn_of in 0..TURNS {
                let side = w.min(h);
                let (centre, from) = match turn_of % 4 {
                    0 => ((x + side, y + side), 180.0f32),
                    1 => ((x, y + side), 270.0),
                    2 => ((x + w - side, y), 0.0),
                    _ => ((x + side, y + h - side), 90.0),
                };
                for step in usize::from(turn_of > 0)..=STEPS {
                    let angle = (from + 90.0 * step as f32 / STEPS as f32).to_radians();
                    let (px, py) = (
                        (centre.0 + side * angle.cos()) / GOLDEN,
                        centre.1 + side * angle.sin(),
                    );
                    line.push(at(
                        if turn & 1 == 1 { 1.0 - px } else { px },
                        if turn & 2 == 2 { 1.0 - py } else { py },
                    ));
                }
                match turn_of % 4 {
                    0 => (x, w) = (x + side, w - side),
                    1 => (y, h) = (y + side, h - side),
                    2 => w -= side,
                    _ => h -= side,
                }
            }
            vec![line]
        }
        CropGuides::Grid => {
            const CELLS: f32 = 6.0;
            let cell = short / CELLS;
            let along = |length: f32| {
                let half = (length / 2.0 / cell - 1e-3).floor() as i32;
                (-half..=half).map(move |step| 0.5 + step as f32 * cell / length)
            };
            along(width)
                .map(|x| vec![at(x, 0.0), at(x, 1.0)])
                .chain(along(height).map(|y| vec![at(0.0, y), at(1.0, y)]))
                .collect()
        }
    }
}

const GOLDEN: f32 = 1.618_034;

/// The cursor one handle deserves.
fn cursor_for(handle: Handle) -> mouse::Interaction {
    match handle {
        Handle::Corner(Corner::TopLeft | Corner::BottomRight) => {
            mouse::Interaction::ResizingDiagonallyDown
        }
        Handle::Corner(Corner::TopRight | Corner::BottomLeft) => {
            mouse::Interaction::ResizingDiagonallyUp
        }
        Handle::Side(_) if handle.across() => mouse::Interaction::ResizingHorizontally,
        Handle::Side(_) => mouse::Interaction::ResizingVertically,
        Handle::Move => mouse::Interaction::Move,
        Handle::Guide => mouse::Interaction::Crosshair,
    }
}

/// Each handle's centre in box pixels, from [`CropDraft::handle_points`], with its drawn size in
/// logical pixels: a [`luxforge_ui::theme::CROP_CORNER`] square on each corner, then a
/// [`luxforge_ui::theme::CROP_EDGE_LENGTH`] × [`luxforge_ui::theme::CROP_EDGE_THICKNESS`] bar lying
/// along each edge (left, right, top, bottom) at its midpoint.
fn handle_shapes(points: [(f64, f64); 8]) -> [((f64, f64), Size); 8] {
    use luxforge_ui::theme::{CROP_CORNER, CROP_EDGE_LENGTH, CROP_EDGE_THICKNESS};
    let corner = Size::new(CROP_CORNER, CROP_CORNER);
    let upright = Size::new(CROP_EDGE_THICKNESS, CROP_EDGE_LENGTH);
    let lying = Size::new(CROP_EDGE_LENGTH, CROP_EDGE_THICKNESS);
    let sizes = [
        corner, corner, corner, corner, upright, upright, lying, lying,
    ];
    std::array::from_fn(|index| (points[index], sizes[index]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_is_placed_so_its_rotated_bounds_are_the_box() {
        // Iced rotates about the bounds centre and reports the rotated bounding box, which is
        // exactly the geometry contract's box: place the unrotated stage on the box centre.
        for angle in [0.0, 7.0, -22.5, 45.0] {
            let mut draft = CropDraft::upright(480, 320);
            draft.set_angle(angle);
            assert_eq!(draft.angle(), angle);
            let (box_width, box_height) = draft.box_size();
            let view = CanvasView::percent(100.0, 1.0).expect("a percent view");
            let turn = stage_turn(&draft, view);
            assert_eq!(turn.angle, angle.to_radians() as f32, "{angle}");
            assert_eq!(turn.dim, DIM_OPACITY);
            // Full opacity is exactly the crop rectangle, drawn where the frame is drawn.
            let (x, y, width, height) = draft.frame();
            assert_eq!(turn.bright, view.canvas_rect(x, y, width, height));
            let bounds = turn.rect;
            assert_eq!(bounds.width, 480.0, "{angle}");
            assert_eq!(bounds.height, 320.0, "{angle}");
            let centre = bounds.center();
            // Canvas coordinates are f32, so agreement is checked to a thousandth of a pixel.
            assert!(
                (f64::from(centre.x) - box_width / 2.0).abs() < 1e-3
                    && (f64::from(centre.y) - box_height / 2.0).abs() < 1e-3,
                "{angle}: the image centre {centre:?} is not the box centre"
            );
            // The corners of the rotated image land where the box mapping puts them.
            for (u, v) in [(0.0, 0.0), (480.0, 0.0), (0.0, 320.0), (480.0, 320.0)] {
                let (x, y) = draft.to_box(u, v);
                let rotated = rotate_about(
                    Point::new(bounds.x + u as f32, bounds.y + v as f32),
                    centre,
                    angle,
                );
                assert!(
                    (f64::from(rotated.x) - x).abs() < 1e-3
                        && (f64::from(rotated.y) - y).abs() < 1e-3,
                    "{angle}: ({u}, {v}) drew at {rotated:?}, not ({x}, {y})"
                );
            }
        }
    }

    /// The rotation iced's image shader applies: the geometry contract's matrix, unchanged, which is
    /// clockwise on a y-down screen.
    fn rotate_about(point: Point, centre: Point, degrees: f64) -> Point {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let dx = f64::from(point.x - centre.x);
        let dy = f64::from(point.y - centre.y);
        Point::new(
            centre.x + (cos * dx - sin * dy) as f32,
            centre.y + (sin * dx + cos * dy) as f32,
        )
    }

    /// Every guide stays inside the frame whatever its shape, the triangles' shorter lines meet the
    /// diagonal squarely, and the spiral is one unbroken curve that starts in a corner.
    #[test]
    fn guides_stay_in_the_frame_and_keep_their_shape() {
        for size in [Size::new(300.0, 200.0), Size::new(120.0, 480.0)] {
            let rect = Rectangle::new(Point::new(40.0, 10.0), size);
            let outer = rect.expand(0.01);
            for guides in CropGuides::ALL {
                for turn in 0..CropGuides::TURNS {
                    let lines = guide_lines(guides, turn, rect);
                    assert_eq!(lines.is_empty(), guides == CropGuides::None);
                    assert!(
                        lines.iter().flatten().all(|point| outer.contains(*point)),
                        "{guides:?} {turn}: {lines:?}"
                    );
                }
            }
            let along = |line: &[Point]| (line[1].x - line[0].x, line[1].y - line[0].y);
            let triangles = guide_lines(CropGuides::Triangles, 1, rect);
            let diagonal = along(&triangles[0]);
            for line in &triangles[1..] {
                let side = along(line);
                assert!((diagonal.0 * side.0 + diagonal.1 * side.1).abs() < 0.5);
            }
            let spiral = &guide_lines(CropGuides::GoldenSpiral, 0, rect)[0];
            assert!(spiral[0].distance(Point::new(rect.x, rect.y + rect.height)) < 0.01);
            assert!(
                spiral
                    .windows(2)
                    .all(|pair| pair[0].distance(pair[1]) < size.height.max(size.width) / 8.0)
            );
        }
    }

    #[test]
    fn the_frame_answers_pointers() {
        use canvas::Program;
        let draft = CropDraft::upright(480, 320);
        let view = CanvasView::percent(100.0, 1.0).expect("a percent view");
        let bounds = Rectangle::new(Point::new(0.0, 0.0), Size::new(480.0, 320.0));
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let cursor = Cursor::Available(Point::new(10.0, 10.0));
        let canvas = CropCanvas::new(&draft, view, Mode::Frame, false, Default::default());
        let mut state = Interaction::default();
        assert!(canvas.update(&mut state, &press, bounds, cursor).is_some());
        assert_ne!(
            canvas.mouse_interaction(&state, bounds, cursor),
            mouse::Interaction::None
        );
    }

    #[test]
    fn every_handle_has_a_drawn_position_and_a_cursor() {
        // The neutral draft's frame is the whole 480 × 320 stage.
        let draft = CropDraft::upright(480, 320);
        let points = draft.handle_points();
        assert_eq!(points.len(), 8);
        assert!(points.contains(&(0.0, 0.0)));
        assert!(points.contains(&(480.0, 320.0)));
        assert!(points.contains(&(0.0, 160.0)), "the left edge midpoint");
        assert!(points.contains(&(240.0, 320.0)), "the bottom edge midpoint");
        assert_eq!(
            cursor_for(Handle::Corner(Corner::TopLeft)),
            mouse::Interaction::ResizingDiagonallyDown
        );
        // Each side's handle is the one a press on its midpoint grabs.
        let side = |point: (f64, f64)| draft.hit(point, 1.0);
        assert_eq!(
            cursor_for(side((240.0, 0.0))),
            mouse::Interaction::ResizingVertically
        );
        assert_eq!(
            cursor_for(side((0.0, 160.0))),
            mouse::Interaction::ResizingHorizontally
        );
        assert_eq!(cursor_for(Handle::Move), mouse::Interaction::Move);
        assert_eq!(cursor_for(Handle::Guide), mouse::Interaction::Crosshair);
    }

    /// The board's handles: 9 pt corner squares and 22 × 5 pt bars lying along each edge, and a
    /// press anywhere on a drawn handle still grabs it.
    #[test]
    fn handles_are_corner_squares_and_edge_bars_inside_their_hit_areas() {
        // The handle points of a 100 × 50 rectangle at (10, 20).
        let shapes = handle_shapes([
            (10.0, 20.0),
            (110.0, 20.0),
            (10.0, 70.0),
            (110.0, 70.0),
            (10.0, 45.0),
            (110.0, 45.0),
            (60.0, 20.0),
            (60.0, 70.0),
        ]);
        assert_eq!(shapes.len(), 8);
        for (_, size) in &shapes[..4] {
            assert_eq!(*size, Size::new(9.0, 9.0));
        }
        // Left and right bars stand upright; top and bottom bars lie flat.
        assert_eq!(shapes[4], ((10.0, 45.0), Size::new(5.0, 22.0)));
        assert_eq!(shapes[5], ((110.0, 45.0), Size::new(5.0, 22.0)));
        assert_eq!(shapes[6], ((60.0, 20.0), Size::new(22.0, 5.0)));
        assert_eq!(shapes[7], ((60.0, 70.0), Size::new(22.0, 5.0)));
        // At 100% a logical pixel is a box pixel, so the drawn extents compare directly.
        let draft = CropDraft::upright(480, 320);
        let view = CanvasView::percent(100.0, 1.0).expect("a percent view");
        for ((x, y), size) in handle_shapes(draft.handle_points()) {
            for (dx, dy) in [(-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (1.0, -1.0)] {
                let point = (
                    x + dx * f64::from(size.width) / 2.0,
                    y + dy * f64::from(size.height) / 2.0,
                );
                assert_ne!(
                    draft.hit(point, view.tolerance(HIT_RADIUS)),
                    Handle::Move,
                    "the drawn edge of the handle at ({x}, {y}) is outside its hit area"
                );
            }
        }
    }
}

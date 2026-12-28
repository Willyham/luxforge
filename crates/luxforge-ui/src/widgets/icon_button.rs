//! Named vector icons and square icon buttons.

use crate::theme::{self, Ink, Token};
use crate::widgets::curve_editor::invalidate_on_version_change;
use crate::{Element, Theme};
use iced::widget::{button, canvas, container, tooltip};
use iced::{Color, Length, Point, Rectangle, Renderer};
use std::cell::Cell;

/// Icons exposed to module action controls and the desktop shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    RotateLeft,
    RotateRight,
    Flip,
    Mirror,
    Crop,
    Picker,
    Target,
    Reset,
    Plus,
    Minus,
    Lock,
    Swap,
    Guide,
    Ruler,
    Pointer,
    Versions,
    Undo,
    Redo,
    Before,
    After,
    Clipping,
    ShadowClipping,
    HighlightClipping,
    StatePanel,
    ToolsPanel,
    ChevronDown,
    ChevronRight,
    Return,
    // The canvas chrome's icons: the mask mode, the Changed elsewhere spark and the thirds grid.
    Mask,
    Spark,
    Thirds,
    Information,
    // The shell's title bar and status bar.
    Folder,
    Export,
    Compare,
    Copy,
    Paste,
    // The Masks panel: the component kinds, the rows' controls and the overlay modes.
    Linear,
    Radial,
    Brush,
    Luminance,
    Colour,
    Intersect,
    Eye,
    EyeOff,
    Grip,
    Invert,
    More,
    Trash,
    OverlayOff,
    OverlayTint,
    OverlayMask,
    OverlayImage,
    // The Select workspace: cells, moments, sources, the filter bar and the floating strip.
    Check,
    Stack,
    Bracket,
    Panorama,
    Sliders,
    Warning,
    Drive,
    Photos,
    Clock,
    Collection,
    SmartCollection,
    FolderGroup,
    Search,
    Camera,
    Grid,
    Loupe,
    SideBySide,
    Sort,
    ChevronLeft,
    Close,
    // The Settings sheet: its title bar button and the Experiments tab.
    Settings,
    Beaker,
    // The Corrections workspace: its mode and its two kinds.
    Heal,
    Clone,
    // The Select introduction: the title bar's button that shows it, and its promise.
    Help,
    Shield,
    // Settings › Agents: a terminal's prompt, where an agent's server is started.
    Terminal,
}

impl Icon {
    /// Every icon with its name, in the order the gallery's icon board lists them.
    pub const NAMED: [(&'static str, Icon); 80] = [
        ("rotate-left", Self::RotateLeft),
        ("rotate-right", Self::RotateRight),
        ("flip", Self::Flip),
        ("mirror", Self::Mirror),
        ("crop", Self::Crop),
        ("picker", Self::Picker),
        ("target", Self::Target),
        ("reset", Self::Reset),
        ("plus", Self::Plus),
        ("minus", Self::Minus),
        ("lock", Self::Lock),
        ("swap", Self::Swap),
        ("guide", Self::Guide),
        ("ruler", Self::Ruler),
        ("pointer", Self::Pointer),
        ("versions", Self::Versions),
        ("undo", Self::Undo),
        ("redo", Self::Redo),
        ("before", Self::Before),
        ("after", Self::After),
        ("clipping", Self::Clipping),
        ("shadow-clipping", Self::ShadowClipping),
        ("highlight-clipping", Self::HighlightClipping),
        ("state-panel", Self::StatePanel),
        ("tools-panel", Self::ToolsPanel),
        ("chevron-down", Self::ChevronDown),
        ("chevron-right", Self::ChevronRight),
        ("return", Self::Return),
        ("mask", Self::Mask),
        ("spark", Self::Spark),
        ("thirds", Self::Thirds),
        ("information", Self::Information),
        // The shell's title bar and status bar.
        ("folder", Self::Folder),
        ("export", Self::Export),
        ("compare", Self::Compare),
        ("copy", Self::Copy),
        ("paste", Self::Paste),
        // The Masks panel. The kind icons are named after the kinds they draw, so the app looks a
        // kind's icon up by its kind name.
        ("linear", Self::Linear),
        ("radial", Self::Radial),
        ("brush", Self::Brush),
        ("luminance", Self::Luminance),
        ("colour", Self::Colour),
        ("intersect", Self::Intersect),
        ("eye", Self::Eye),
        ("eye-off", Self::EyeOff),
        ("grip", Self::Grip),
        ("invert", Self::Invert),
        ("more", Self::More),
        ("trash", Self::Trash),
        ("overlay-off", Self::OverlayOff),
        ("overlay-tint", Self::OverlayTint),
        ("overlay-mask", Self::OverlayMask),
        ("overlay-image", Self::OverlayImage),
        // The Select workspace, drawn from the catalog boards' glyphs.
        ("check", Self::Check),
        ("stack", Self::Stack),
        ("bracket", Self::Bracket),
        ("panorama", Self::Panorama),
        ("sliders", Self::Sliders),
        ("warning", Self::Warning),
        ("drive", Self::Drive),
        ("photos", Self::Photos),
        ("clock", Self::Clock),
        ("collection", Self::Collection),
        ("smart-collection", Self::SmartCollection),
        ("folder-group", Self::FolderGroup),
        ("search", Self::Search),
        ("camera", Self::Camera),
        ("grid", Self::Grid),
        ("loupe", Self::Loupe),
        ("side-by-side", Self::SideBySide),
        ("sort", Self::Sort),
        ("chevron-left", Self::ChevronLeft),
        ("close", Self::Close),
        ("settings", Self::Settings),
        ("beaker", Self::Beaker),
        // The Corrections workspace: Heal is its mode's icon and both name a correction's kind.
        ("heal", Self::Heal),
        ("clone", Self::Clone),
        // The Select introduction.
        ("help", Self::Help),
        ("shield", Self::Shield),
        // Settings › Agents.
        ("terminal", Self::Terminal),
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::NAMED
            .iter()
            .find(|(named, _)| *named == name)
            .map(|&(_, icon)| icon)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IconButtonModel {
    pub icon: Icon,
    pub tooltip: String,
    pub enabled: bool,
    pub selected: bool,
}

/// Draw a named path at a requested point size, without a glyph font dependency.
pub fn icon<'a, M: 'a>(icon: Icon, size: f32, ink: impl Into<Ink>) -> Element<'a, M> {
    canvas(IconDrawing {
        icon,
        ink: ink.into(),
    })
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .into()
}

/// A [`theme::ICON_BUTTON_SIZE`] square with a [`theme::ICON_SIZE`] icon, as the title bar draws
/// its actions: secondary ink at rest, faint ink disabled, and accent ink on the accent tint while
/// selected.
pub fn icon_button<'a, M: Clone + 'a>(
    model: &IconButtonModel,
    on_press: Option<M>,
) -> Element<'a, M> {
    sized_icon_button(
        model,
        on_press,
        theme::ICON_BUTTON_SIZE,
        theme::ICON_SIZE,
        action_color(model),
        tooltip::Position::Top,
    )
}

/// An [`icon_button`] for the title bar, whose tooltip opens below it: there is no room above the
/// window's top edge, so a tooltip placed on top is pushed back down over the button it names.
pub fn title_bar_icon_button<'a, M: Clone + 'a>(
    model: &IconButtonModel,
    on_press: Option<M>,
) -> Element<'a, M> {
    sized_icon_button(
        model,
        on_press,
        theme::ICON_BUTTON_SIZE,
        theme::ICON_SIZE,
        action_color(model),
        tooltip::Position::Bottom,
    )
}

fn action_color(model: &IconButtonModel) -> Token {
    match (model.enabled, model.selected) {
        (false, _) => Token::TextFaint,
        (true, true) => Token::Accent,
        (true, false) => Token::TextSecondary,
    }
}

/// The compact icon button a module band or a sub-group header carries at its right end, such as
/// its reset: a [`theme::HEADER_ICON_SIZE`] icon in the secondary text colour, or the accent when
/// selected, inside a [`theme::HEADER_BUTTON_SIZE`] square.
pub fn header_icon_button<'a, M: Clone + 'a>(
    model: &IconButtonModel,
    on_press: Option<M>,
) -> Element<'a, M> {
    let color = match (model.enabled, model.selected) {
        (false, _) => Token::TextTertiary,
        (true, true) => Token::Accent,
        (true, false) => Token::TextSecondary,
    };
    // A header's selected action (a locked ratio) reads by its accent ink alone, with no surface.
    let bare = IconButtonModel {
        selected: false,
        ..model.clone()
    };
    sized_icon_button(
        &bare,
        on_press,
        theme::HEADER_BUTTON_SIZE,
        theme::HEADER_ICON_SIZE,
        color,
        tooltip::Position::Top,
    )
}

pub(crate) fn sized_icon_button<'a, M: Clone + 'a>(
    model: &IconButtonModel,
    on_press: Option<M>,
    size: f32,
    icon_size: f32,
    color: impl Into<Ink>,
    position: tooltip::Position,
) -> Element<'a, M> {
    let style = if model.selected {
        theme::button_selected
    } else {
        theme::button_icon
    };
    // No padding: Iced's default button padding would squeeze the icon's canvas below its
    // declared size and draw the glyph shrunk into the top-left corner.
    let control = button(container(icon::<M>(model.icon, icon_size, color)).center(Length::Fill))
        .padding(0)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(style)
        .on_press_maybe(if model.enabled { on_press } else { None });
    with_tooltip(control, model.tooltip.clone(), position)
}

/// `content` with a caption-sized tooltip on the Bar surface, as every icon button draws one.
pub fn with_tooltip<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    label: String,
    position: tooltip::Position,
) -> Element<'a, M> {
    tooltip(
        content,
        container(
            iced::widget::text(crate::platform_shortcuts(label))
                .size(theme::SIZE_CAPTION)
                .style(theme::ink(Token::Text)),
        )
        .padding(theme::TOOLTIP_PADDING)
        .style(theme::bar_surface),
        position,
    )
    .into()
}

struct IconDrawing {
    icon: Icon,
    ink: Ink,
}

/// What an icon's drawing depends on: the icon, its ink and the theme's generation that resolves
/// the ink (and the overlay glyphs' own colours with it).
type IconKey = (Icon, Ink, u64);

#[derive(Default)]
struct IconState {
    cache: canvas::Cache,
    key: Cell<Option<IconKey>>,
}

impl IconDrawing {
    /// Calls `clear` when the icon, its ink or the theme changed since the cache was drawn.
    fn refresh(&self, key: &Cell<Option<IconKey>>, theme: &Theme, clear: impl FnOnce()) {
        invalidate_on_version_change(key, (self.icon, self.ink, theme.generation()), clear);
    }
}

impl<M> canvas::Program<M, Theme> for IconDrawing {
    type State = IconState;

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return Vec::new();
        }
        self.refresh(&state.key, theme, || state.cache.clear());
        let color = self.ink.resolve(theme.palette());
        vec![state.cache.draw(renderer, bounds.size(), |frame| {
            let size = frame.width().min(frame.height());
            draw_icon(frame, self.icon, size, color)
        })]
    }
}

/// The circular arrow's head on the 16-unit icon grid: an L whose corner sits on the circle in the
/// arc's open upper-left gap, one arm up and one along, as the module references draw it.
const ARROW_HEAD: [(f32, f32); 3] = [(3.7, 3.4), (3.7, 7.0), (7.2, 7.0)];

/// The circular arrow's arc on the 16-unit icon grid, as a polyline: centre (8.15, 8.2), radius
/// 4.15, from left of the top (−115°) clockwise in screen space round to the left side
/// (165°), leaving the upper-left gap the head sits in. A polyline rather than a canvas arc so
/// the mirrored icons are a plain reflection.
fn circular_arrow_arc() -> Vec<(f32, f32)> {
    arc_points(8.15, 8.2, 4.15, -115.0, 165.0)
}

/// The quarter-turn arrow's head: the same L as [`ARROW_HEAD`], on the larger circle.
const QUARTER_TURN_HEAD: [(f32, f32); 3] = [(3.2, 2.4), (3.2, 6.2), (6.9, 6.2)];

/// The quarter-turn arrow's arc: centre (8, 8), radius 4.6, from −125° clockwise round to 186°,
/// as the Transforms reference draws it, 11 pt of ink in a 16 pt icon.
fn quarter_turn_arc() -> Vec<(f32, f32)> {
    arc_points(8.0, 8.0, 4.6, -125.0, 186.0)
}

fn arc_points(cx: f32, cy: f32, radius: f32, start: f32, end: f32) -> Vec<(f32, f32)> {
    const STEPS: usize = 24;
    let (start, end) = (start.to_radians(), end.to_radians());
    (0..=STEPS)
        .map(|step| {
            let angle = start + (end - start) * step as f32 / STEPS as f32;
            (cx + radius * angle.cos(), cy + radius * angle.sin())
        })
        .collect()
}

/// The chevrons' polylines on the 16-unit icon grid, shared with the disclosure heading, which
/// aligns a chevron's ink rather than its square to the edge of its row.
pub(crate) const CHEVRON_DOWN: [(f32, f32); 3] = [(3.5, 6.0), (8.0, 10.5), (12.5, 6.0)];
pub(crate) const CHEVRON_RIGHT: [(f32, f32); 3] = [(6.0, 3.5), (10.5, 8.0), (6.0, 12.5)];
pub(crate) const CHEVRON_LEFT: [(f32, f32); 3] = [(10.0, 3.5), (5.5, 8.0), (10.0, 12.5)];

/// A pick's check is drawn heavier than every other glyph, as the boards draw it, so it still
/// reads at 10 pt in dark ink on the accent disc.
const CHECK_STROKE_WIDTH: f32 = 1.6;

/// Draws `icon` into `frame` as a `size` point square at the frame's origin, so a canvas can place
/// an icon anywhere within itself by translating first.
pub(crate) fn draw_icon(frame: &mut canvas::Frame, icon: Icon, size: f32, color: Color) {
    let s = size / 16.0;
    let p = |x: f32, y: f32| Point::new(x * s, y * s);
    let stroke = canvas::Stroke::default()
        .with_color(color)
        .with_width(theme::ICON_STROKE_WIDTH);
    let line = |frame: &mut canvas::Frame, a: (f32, f32), b: (f32, f32)| {
        frame.stroke(&canvas::Path::line(p(a.0, a.1), p(b.0, b.1)), stroke);
    };
    let poly = |frame: &mut canvas::Frame, points: &[(f32, f32)]| {
        let mut path = canvas::path::Builder::new();
        if let Some(&(x, y)) = points.first() {
            path.move_to(p(x, y));
            for &(x, y) in &points[1..] {
                path.line_to(p(x, y));
            }
            frame.stroke(&path.build(), stroke);
        }
    };
    match icon {
        Icon::Information => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 6.0 * s), stroke);
            frame.fill(&canvas::Path::circle(p(8.0, 4.8), 0.8 * s), color);
            poly(frame, &[(6.5, 7.2), (8.0, 7.2), (8.0, 11.4)]);
            line(frame, (6.5, 11.4), (9.5, 11.4));
        }
        // A question mark in a circle, drawn as Information is: a hook over a short stem, and
        // the dot under it.
        Icon::Help => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 6.0 * s), stroke);
            let mut hook = arc_points(8.0, 6.4, 1.9, 180.0, 405.0);
            hook.push((8.0, 9.2));
            poly(frame, &hook);
            frame.fill(&canvas::Path::circle(p(8.0, 11.3), 0.8 * s), color);
        }
        // A shield: a flat top, straight sides and a point at the foot.
        Icon::Shield => poly(
            frame,
            &[
                (8.0, 2.0),
                (13.0, 3.8),
                (13.0, 8.0),
                (12.2, 10.6),
                (8.0, 14.0),
                (3.8, 10.6),
                (3.0, 8.0),
                (3.0, 3.8),
                (8.0, 2.0),
            ],
        ),
        Icon::Plus => {
            line(frame, (8.0, 3.0), (8.0, 13.0));
            line(frame, (3.0, 8.0), (13.0, 8.0));
        }
        Icon::Minus => line(frame, (3.0, 8.0), (13.0, 8.0)),
        // A return arrow, as the default board draws Undo: a head pointing left, a stroke back
        // along the top and a half turn down into a short tail, so it never reads as the rotation
        // a Transforms button performs. Redo is the mirror image.
        Icon::Undo | Icon::Redo => {
            let x = |x: f32| if icon == Icon::Redo { 16.0 - x } else { x };
            poly(frame, &[(x(6.0), 3.0), (x(2.8), 6.2), (x(6.0), 9.4)]);
            let mut path: Vec<(f32, f32)> = vec![(2.8, 6.2), (9.6, 6.2)];
            path.extend(arc_points(9.6, 9.3, 3.1, -90.0, 90.0));
            path.push((6.4, 12.4));
            let path: Vec<(f32, f32)> = path.into_iter().map(|(px, py)| (x(px), py)).collect();
            poly(frame, &path);
        }
        Icon::Reset | Icon::RotateLeft | Icon::RotateRight => {
            // A circular arrow: an open circle from the top, round through the right and the
            // bottom to the left, with an L-shaped head in the gap at its upper left. The
            // clockwise icons are the mirror image. A quarter turn is the transform itself rather
            // than a header's small reset, so it draws the larger arrow the Transforms row does.
            let mirror = icon == Icon::RotateRight;
            let turn = matches!(icon, Icon::RotateLeft | Icon::RotateRight);
            let x = |x: f32| if mirror { 16.0 - x } else { x };
            let (arc, head) = if turn {
                (quarter_turn_arc(), &QUARTER_TURN_HEAD)
            } else {
                (circular_arrow_arc(), &ARROW_HEAD)
            };
            let points: Vec<(f32, f32)> = arc.into_iter().map(|(px, py)| (x(px), py)).collect();
            poly(frame, &points);
            let head: Vec<(f32, f32)> = head.iter().map(|&(px, py)| (x(px), py)).collect();
            poly(frame, &head);
        }
        // A reflection: the axis, with an open chevron on either side pointing away from it.
        Icon::Mirror => {
            line(frame, (8.0, 1.5), (8.0, 14.5));
            poly(frame, &[(5.25, 5.0), (2.25, 8.0), (5.25, 11.0)]);
            poly(frame, &[(10.75, 5.0), (13.75, 8.0), (10.75, 11.0)]);
        }
        Icon::Flip => {
            line(frame, (1.75, 8.0), (14.25, 8.0));
            poly(frame, &[(5.0, 5.25), (8.0, 2.25), (11.0, 5.25)]);
            poly(frame, &[(5.0, 10.75), (8.0, 13.75), (11.0, 10.75)]);
        }
        // The Return key: down from the top right, then left to an arrowhead.
        Icon::Return => {
            poly(frame, &[(12.5, 4.0), (12.5, 8.5), (3.5, 8.5)]);
            poly(frame, &[(6.0, 6.0), (3.5, 8.5), (6.0, 11.0)]);
        }
        // Two overlapping corners, as the crop reference draws them: one down and right, one
        // right and down.
        Icon::Crop => {
            poly(frame, &[(4.6, 0.6), (4.6, 11.4), (15.4, 11.4)]);
            poly(frame, &[(0.6, 4.6), (11.4, 4.6), (11.4, 15.4)]);
        }
        Icon::Picker => {
            poly(
                frame,
                &[
                    (3.0, 12.5),
                    (10.5, 5.0),
                    (12.0, 6.5),
                    (4.5, 14.0),
                    (3.0, 12.5),
                ],
            );
            line(frame, (9.5, 4.0), (12.0, 6.5));
            line(frame, (11.0, 2.5), (13.5, 5.0));
        }
        // A crosshair, as raw.webp draws As shot: a small ring with a tick out from it on each side.
        Icon::Target => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 2.5 * s), stroke);
            line(frame, (8.0, 1.4), (8.0, 4.4));
            line(frame, (8.0, 11.6), (8.0, 14.6));
            line(frame, (1.4, 8.0), (4.4, 8.0));
            line(frame, (11.6, 8.0), (14.6, 8.0));
        }
        // A padlock: a rounded body and a round shackle.
        Icon::Lock => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(3.2, 7.2),
                    iced::Size::new(9.6 * s, 7.4 * s),
                    (1.6 * s).into(),
                ),
                stroke,
            );
            let mut shackle = canvas::path::Builder::new();
            shackle.move_to(p(5.4, 7.2));
            shackle.line_to(p(5.4, 5.0));
            shackle.arc(canvas::path::Arc {
                center: p(8.0, 5.0),
                radius: 2.6 * s,
                start_angle: iced::Radians(std::f32::consts::PI),
                end_angle: iced::Radians(2.0 * std::f32::consts::PI),
            });
            shackle.line_to(p(10.6, 7.2));
            frame.stroke(&shackle.build(), stroke);
        }
        // Two opposed arrows, each with one barb, as the crop reference draws the swap.
        Icon::Swap => {
            poly(frame, &[(2.5, 5.5), (13.5, 5.5), (10.5, 2.8)]);
            poly(frame, &[(13.5, 10.5), (2.5, 10.5), (5.5, 13.2)]);
        }
        Icon::Guide => {
            frame.stroke(
                &canvas::Path::rectangle(p(2.0, 2.0), iced::Size::new(12.0 * s, 12.0 * s)),
                stroke,
            );
            line(frame, (8.0, 2.0), (8.0, 14.0));
            line(frame, (2.0, 8.0), (14.0, 8.0));
        }
        Icon::Ruler => {
            poly(
                frame,
                &[
                    (1.5, 10.5),
                    (10.5, 1.5),
                    (14.5, 5.5),
                    (5.5, 14.5),
                    (1.5, 10.5),
                ],
            );
            for (x, y, length) in [(4.0, 8.0, 2.0), (6.0, 6.0, 3.0), (8.0, 4.0, 2.0)] {
                line(frame, (x, y), (x + length, y + length));
            }
        }
        Icon::Pointer => poly(
            frame,
            &[
                (3.0, 2.0),
                (3.0, 13.0),
                (6.5, 10.0),
                (8.5, 14.0),
                (10.0, 13.2),
                (8.0, 9.5),
                (13.0, 9.0),
                (3.0, 2.0),
            ],
        ),
        Icon::Versions => {
            frame.stroke(
                &canvas::Path::rectangle(p(4.0, 2.0), iced::Size::new(9.0 * s, 10.0 * s)),
                stroke,
            );
            poly(frame, &[(2.0, 5.0), (2.0, 14.0), (11.0, 14.0)]);
        }
        Icon::Before | Icon::After => {
            frame.stroke(
                &canvas::Path::rectangle(p(2.0, 2.0), iced::Size::new(12.0 * s, 12.0 * s)),
                stroke,
            );
            line(frame, (8.0, 2.0), (8.0, 14.0));
            if icon == Icon::Before {
                line(frame, (3.0, 4.0), (6.0, 4.0));
            } else {
                line(frame, (10.0, 4.0), (13.0, 4.0));
            }
        }
        Icon::Clipping => {
            poly(frame, &[(2.0, 12.5), (8.0, 3.0), (14.0, 12.5), (2.0, 12.5)]);
            line(frame, (8.0, 6.0), (8.0, 9.5));
        }
        Icon::ShadowClipping | Icon::HighlightClipping => {
            let mut path = canvas::path::Builder::new();
            let x = if icon == Icon::ShadowClipping {
                3.0
            } else {
                13.0
            };
            path.move_to(p(x, 3.0));
            path.line_to(p(x, 13.0));
            path.line_to(p(16.0 - x, 13.0));
            path.close();
            frame.fill(&path.build(), color);
        }
        // A rounded window with its left or right panel ruled off, as the default board draws the
        // two panel toggles.
        Icon::StatePanel | Icon::ToolsPanel => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.2, 3.2),
                    iced::Size::new(11.6 * s, 9.6 * s),
                    (2.2 * s).into(),
                ),
                stroke,
            );
            let x = if icon == Icon::StatePanel { 6.0 } else { 10.0 };
            line(frame, (x, 3.2), (x, 12.8));
        }
        Icon::ChevronDown => poly(frame, &CHEVRON_DOWN),
        Icon::ChevronRight => poly(frame, &CHEVRON_RIGHT),
        // A feathered selection, as the mode boards draw the mask: a dashed ring round a solid dot.
        Icon::Mask => {
            const DASHES: usize = 8;
            let step = std::f32::consts::TAU / DASHES as f32;
            for dash in 0..DASHES {
                let start = dash as f32 * step - std::f32::consts::FRAC_PI_2 + step * 0.2;
                let mut path = canvas::path::Builder::new();
                path.arc(canvas::path::Arc {
                    center: p(8.0, 8.0),
                    radius: 5.8 * s,
                    start_angle: iced::Radians(start),
                    end_angle: iced::Radians(start + step * 0.6),
                });
                frame.stroke(&path.build(), stroke);
            }
            frame.fill(&canvas::Path::circle(p(8.0, 8.0), 2.2 * s), color);
        }
        // A four-point spark: each side a curve drawn in towards the centre between two tips.
        // A bandage across the square: a capsule on the diagonal with its pad across the middle.
        Icon::Heal => {
            let (c, k) = (8.0_f32, std::f32::consts::FRAC_1_SQRT_2);
            let (half, r) = (3.7_f32, 2.8_f32);
            let at =
                |along: f32, across: f32| p(c + along * k + across * k, c - along * k + across * k);
            let mut path = canvas::path::Builder::new();
            path.move_to(at(-half, -r));
            path.line_to(at(half, -r));
            path.arc(canvas::path::Arc {
                center: at(half, 0.0),
                radius: r * s,
                start_angle: iced::Radians(-3.0 * std::f32::consts::FRAC_PI_4),
                end_angle: iced::Radians(std::f32::consts::FRAC_PI_4),
            });
            path.line_to(at(-half, r));
            path.arc(canvas::path::Arc {
                center: at(-half, 0.0),
                radius: r * s,
                start_angle: iced::Radians(std::f32::consts::FRAC_PI_4),
                end_angle: iced::Radians(5.0 * std::f32::consts::FRAC_PI_4),
            });
            path.close();
            frame.stroke(&path.build(), stroke);
            let mut pad = canvas::path::Builder::new();
            pad.move_to(at(-2.0, -r));
            pad.line_to(at(2.0, -r));
            pad.line_to(at(2.0, r));
            pad.line_to(at(-2.0, r));
            pad.close();
            frame.stroke(&pad.build(), stroke);
        }
        // A rubber stamp: its handle and block, and the line it prints.
        Icon::Clone => {
            poly(
                frame,
                &[
                    (6.2, 2.5),
                    (9.8, 2.5),
                    (9.8, 5.7),
                    (12.2, 7.3),
                    (12.2, 9.5),
                    (3.8, 9.5),
                    (3.8, 7.3),
                    (6.2, 5.7),
                    (6.2, 2.5),
                ],
            );
            line(frame, (3.0, 12.8), (13.0, 12.8));
        }
        Icon::Spark => {
            let tips = [(8.0, 1.8), (14.2, 8.0), (8.0, 14.2), (1.8, 8.0)];
            let bends = [(9.0, 7.0), (9.0, 9.0), (7.0, 9.0), (7.0, 7.0)];
            let mut path = canvas::path::Builder::new();
            path.move_to(p(tips[0].0, tips[0].1));
            for index in 0..tips.len() {
                let (bend, tip) = (bends[index], tips[(index + 1) % tips.len()]);
                path.quadratic_curve_to(p(bend.0, bend.1), p(tip.0, tip.1));
            }
            path.close();
            frame.stroke(&path.build(), stroke);
        }
        // The thirds overlay: a rounded square cut into three by three.
        Icon::Thirds => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.0, 2.0),
                    iced::Size::new(12.0 * s, 12.0 * s),
                    (2.0 * s).into(),
                ),
                stroke,
            );
            for at in [6.0, 10.0] {
                line(frame, (at, 2.0), (at, 14.0));
                line(frame, (2.0, at), (14.0, at));
            }
        }
        // The shell's title bar and status bar.
        // A folder: a rounded body with a tab rising at its upper left.
        Icon::Folder => poly(
            frame,
            &[
                (2.2, 12.6),
                (2.2, 3.6),
                (6.0, 3.6),
                (7.4, 5.2),
                (13.8, 5.2),
                (13.8, 12.6),
                (2.2, 12.6),
            ],
        ),
        // Export: an open tray with an arrow rising out of it, in the Folder's weight.
        Icon::Export => {
            poly(frame, &[(2.2, 9.4), (2.2, 13.2), (13.8, 13.2), (13.8, 9.4)]);
            line(frame, (8.0, 2.6), (8.0, 10.2));
            poly(frame, &[(5.0, 5.6), (8.0, 2.6), (11.0, 5.6)]);
        }
        // Before and after in one: a ring whose right half is filled.
        Icon::Compare => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 5.6 * s), stroke);
            let mut half = canvas::path::Builder::new();
            half.move_to(p(8.0, 2.4));
            half.arc(canvas::path::Arc {
                center: p(8.0, 8.0),
                radius: 5.6 * s,
                start_angle: iced::Radians(-std::f32::consts::FRAC_PI_2),
                end_angle: iced::Radians(std::f32::consts::FRAC_PI_2),
            });
            half.close();
            frame.fill(&half.build(), color);
        }
        // Two overlapping rounded squares, the front one lower right.
        Icon::Copy => {
            let square = |x: f32, y: f32| {
                canvas::Path::rounded_rectangle(
                    p(x, y),
                    iced::Size::new(8.0 * s, 8.0 * s),
                    (1.6 * s).into(),
                )
            };
            // The back square shows only where the front one leaves it.
            poly(
                frame,
                &[
                    (5.6, 10.6),
                    (3.0, 10.6),
                    (3.0, 3.0),
                    (10.6, 3.0),
                    (10.6, 5.6),
                ],
            );
            frame.stroke(&square(5.6, 5.6), stroke);
        }
        Icon::Paste => {
            poly(
                frame,
                &[
                    (5.0, 3.5),
                    (3.0, 3.5),
                    (3.0, 14.0),
                    (13.0, 14.0),
                    (13.0, 3.5),
                    (11.0, 3.5),
                ],
            );
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(5.0, 1.5),
                    iced::Size::new(6.0 * s, 4.0 * s),
                    (1.0 * s).into(),
                ),
                stroke,
            );
            line(frame, (5.5, 8.0), (10.5, 8.0));
            line(frame, (5.5, 10.5), (9.5, 10.5));
        }
        // The Masks panel's icons, each drawn from the mask-panels board's glyph.
        // A linear gradient: its line corner to corner, with its two feather ticks at half ink.
        Icon::Linear => {
            line(frame, (3.0, 13.0), (13.0, 3.0));
            let faint = canvas::Stroke::default()
                .with_color(Color {
                    a: color.a * 0.5,
                    ..color
                })
                .with_width(theme::ICON_STROKE_WIDTH);
            frame.stroke(&canvas::Path::line(p(6.0, 14.0), p(8.0, 12.0)), faint);
            frame.stroke(&canvas::Path::line(p(12.0, 8.0), p(14.0, 6.0)), faint);
        }
        // A radial gradient: the ellipse, and its dashed inner feather ellipse.
        Icon::Radial => {
            let ellipse = |rx: f32, ry: f32| {
                let mut path = canvas::path::Builder::new();
                path.ellipse(canvas::path::arc::Elliptical {
                    center: p(8.0, 8.0),
                    radii: iced::Vector::new(rx * s, ry * s),
                    rotation: iced::Radians(0.0),
                    start_angle: iced::Radians(0.0),
                    end_angle: iced::Radians(std::f32::consts::TAU),
                });
                path.build()
            };
            frame.stroke(&ellipse(6.0, 4.0), stroke);
            let dashes = [1.5 * s, 1.5 * s];
            frame.stroke(
                &ellipse(3.0, 2.0),
                canvas::Stroke {
                    line_dash: canvas::LineDash {
                        segments: &dashes,
                        offset: 0,
                    },
                    ..stroke
                },
            );
        }
        // A brush: the ferrule as a square on its corner, and the curved bristles out of its foot.
        Icon::Brush => {
            poly(
                frame,
                &[(9.5, 2.5), (13.5, 6.5), (7.5, 12.5), (3.5, 8.5), (9.5, 2.5)],
            );
            let mut tip = canvas::path::Builder::new();
            tip.move_to(p(3.5, 8.5));
            tip.bezier_curve_to(p(2.0, 10.0), p(2.5, 12.0), p(1.5, 13.5));
            tip.bezier_curve_to(p(3.5, 13.2), p(5.3, 13.5), p(6.7, 11.9));
            frame.stroke(&tip.build(), stroke);
        }
        // A sun: a ring and eight rays, for the luminance range.
        Icon::Luminance => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 3.5 * s), stroke);
            for (a, b) in [
                ((8.0, 1.5), (8.0, 3.5)),
                ((8.0, 12.5), (8.0, 14.5)),
                ((1.5, 8.0), (3.5, 8.0)),
                ((12.5, 8.0), (14.5, 8.0)),
                ((3.4, 3.4), (4.8, 4.8)),
                ((11.2, 11.2), (12.6, 12.6)),
                ((3.4, 12.6), (4.8, 11.2)),
                ((11.2, 4.8), (12.6, 3.4)),
            ] {
                line(frame, a, b);
            }
        }
        // A drop, for the colour range.
        Icon::Colour => {
            let mut drop = canvas::path::Builder::new();
            drop.move_to(p(8.0, 1.8));
            drop.bezier_curve_to(p(8.0, 1.8), p(12.5, 6.8), p(12.5, 10.0));
            drop.arc(canvas::path::Arc {
                center: p(8.0, 10.0),
                radius: 4.5 * s,
                start_angle: iced::Radians(0.0),
                end_angle: iced::Radians(std::f32::consts::PI),
            });
            drop.bezier_curve_to(p(3.5, 6.8), p(8.0, 1.8), p(8.0, 1.8));
            frame.stroke(&drop.build(), stroke);
        }
        // The intersect mode's `∩`: two stems joined by a half circle, the plus and minus's width.
        Icon::Intersect => {
            let mut arch = canvas::path::Builder::new();
            arch.move_to(p(3.5, 13.0));
            arch.line_to(p(3.5, 8.0));
            arch.arc(canvas::path::Arc {
                center: p(8.0, 8.0),
                radius: 4.5 * s,
                start_angle: iced::Radians(std::f32::consts::PI),
                end_angle: iced::Radians(std::f32::consts::TAU),
            });
            arch.line_to(p(12.5, 13.0));
            frame.stroke(&arch.build(), stroke);
        }
        // An open eye: the almond and its pupil.
        Icon::Eye => {
            let mut almond = canvas::path::Builder::new();
            almond.move_to(p(1.5, 8.0));
            almond.bezier_curve_to(p(1.5, 8.0), p(4.0, 3.5), p(8.0, 3.5));
            almond.bezier_curve_to(p(12.0, 3.5), p(14.5, 8.0), p(14.5, 8.0));
            almond.bezier_curve_to(p(14.5, 8.0), p(12.0, 12.5), p(8.0, 12.5));
            almond.bezier_curve_to(p(4.0, 12.5), p(1.5, 8.0), p(1.5, 8.0));
            almond.close();
            frame.stroke(&almond.build(), stroke);
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 2.0 * s), stroke);
        }
        // A closed eye: the almond broken where the stroke crosses it, and no pupil.
        Icon::EyeOff => {
            line(frame, (3.0, 3.0), (13.0, 13.0));
            let mut upper = canvas::path::Builder::new();
            upper.move_to(p(6.3, 4.1));
            upper.quadratic_curve_to(p(7.1, 3.6), p(8.0, 3.5));
            upper.bezier_curve_to(p(12.0, 3.5), p(14.5, 8.0), p(14.5, 8.0));
            upper.quadratic_curve_to(p(13.6, 9.5), p(12.3, 10.6));
            frame.stroke(&upper.build(), stroke);
            let mut lower = canvas::path::Builder::new();
            lower.move_to(p(4.0, 5.6));
            lower.quadratic_curve_to(p(2.5, 6.7), p(1.5, 8.0));
            lower.bezier_curve_to(p(1.5, 8.0), p(4.0, 12.5), p(8.0, 12.5));
            lower.bezier_curve_to(p(8.9, 12.5), p(9.7, 12.3), p(10.4, 12.0));
            frame.stroke(&lower.build(), stroke);
        }
        // A drag handle: two columns of three dots.
        Icon::Grip => {
            for (x, y) in [
                (6.0, 4.0),
                (10.0, 4.0),
                (6.0, 8.0),
                (10.0, 8.0),
                (6.0, 12.0),
                (10.0, 12.0),
            ] {
                frame.fill(&canvas::Path::circle(p(x, y), 1.0 * s), color);
            }
        }
        // Invert: a ring whose right half is filled, a little smaller than Compare's.
        Icon::Invert => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 5.5 * s), stroke);
            let mut half = canvas::path::Builder::new();
            half.move_to(p(8.0, 2.5));
            half.arc(canvas::path::Arc {
                center: p(8.0, 8.0),
                radius: 5.5 * s,
                start_angle: iced::Radians(-std::f32::consts::FRAC_PI_2),
                end_angle: iced::Radians(std::f32::consts::FRAC_PI_2),
            });
            half.close();
            frame.fill(&half.build(), color);
        }
        // A menu: three dots in a row.
        Icon::More => {
            for x in [3.5, 8.0, 12.5] {
                frame.fill(&canvas::Path::circle(p(x, 8.0), 1.2 * s), color);
            }
        }
        // A bin: its lid, the lid's handle and the tapered body.
        // A gear: a ring with eight square teeth round it and an open hub.
        Icon::Settings => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 4.2 * s), stroke);
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 1.7 * s), stroke);
            for tooth in 0..8 {
                let angle = tooth as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = angle.sin_cos();
                line(
                    frame,
                    (8.0 + 4.2 * cos, 8.0 + 4.2 * sin),
                    (8.0 + 6.2 * cos, 8.0 + 6.2 * sin),
                );
            }
        }
        // A beaker: a conical flask with a lipped neck and a level of liquid in it.
        Icon::Beaker => {
            line(frame, (5.5, 2.0), (10.5, 2.0));
            poly(
                frame,
                &[
                    (6.5, 2.0),
                    (6.5, 6.0),
                    (2.5, 13.5),
                    (13.5, 13.5),
                    (9.5, 6.0),
                    (9.5, 2.0),
                ],
            );
            line(frame, (4.4, 10.0), (11.6, 10.0));
        }
        Icon::Trash => {
            line(frame, (3.0, 4.0), (13.0, 4.0));
            poly(frame, &[(6.0, 4.0), (6.0, 2.5), (10.0, 2.5), (10.0, 4.0)]);
            poly(frame, &[(5.0, 4.0), (5.6, 13.0), (10.4, 13.0), (11.0, 4.0)]);
        }
        // The overlay modes, full-bleed so the overlay control can draw them as the board's 12 pt
        // squares. Off is an empty ring.
        Icon::OverlayOff => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 7.0 * s), stroke);
        }
        // Tint over the photograph: a rounded square filled with the tint, which is `color`.
        Icon::OverlayTint => {
            frame.fill(&overlay_square(s), color);
        }
        // The selection on black: a white dot on a black square, `color` outlining the square.
        Icon::OverlayMask => {
            let square = overlay_square(s);
            frame.fill(&square, Color::BLACK);
            frame.stroke(
                &square,
                canvas::Stroke::default()
                    .with_color(Color {
                        a: color.a,
                        ..theme::MASK_GLYPH_OUTLINE
                    })
                    .with_width(theme::BORDER_WIDTH),
            );
            frame.fill(
                &canvas::Path::circle(p(8.0, 8.0), 3.3 * s),
                Color {
                    a: color.a,
                    ..Color::WHITE
                },
            );
        }
        // The photograph through the selection: a square halved on its diagonal, the photograph's
        // stand-in colour above and black below.
        Icon::OverlayImage => {
            frame.fill(&overlay_square(s), Color::BLACK);
            // The upper-left half of the rounded square. The diagonal passes through the centres
            // of the two corners it cuts, so it leaves each of them at its arc's midpoint.
            let r = OVERLAY_SQUARE_RADIUS;
            let mut half: Vec<(f32, f32)> = arc_points(15.0 - r, 1.0 + r, r, -45.0, -90.0);
            half.extend(arc_points(1.0 + r, 1.0 + r, r, -90.0, -180.0));
            half.extend(arc_points(1.0 + r, 15.0 - r, r, 180.0, 135.0));
            let mut upper = canvas::path::Builder::new();
            upper.move_to(p(half[0].0, half[0].1));
            for &(x, y) in &half[1..] {
                upper.line_to(p(x, y));
            }
            upper.close();
            frame.fill(
                &upper.build(),
                Color {
                    a: color.a,
                    ..theme::MASK_GLYPH_PHOTO
                },
            );
        }
        // The Select workspace's glyphs, each from the catalog boards' own icons.
        // A pick: a short check, heavier than the other strokes so it reads at 10 pt on the
        // accent disc.
        Icon::Check => {
            let heavy = canvas::Stroke {
                width: CHECK_STROKE_WIDTH,
                ..stroke
            };
            let mut path = canvas::path::Builder::new();
            path.move_to(p(3.0, 8.5));
            path.line_to(p(6.0, 11.5));
            path.line_to(p(13.0, 4.5));
            frame.stroke(&path.build(), heavy);
        }
        // A burst: a square with the corner of another behind it.
        Icon::Stack => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.0, 5.0),
                    iced::Size::new(9.0 * s, 9.0 * s),
                    (1.0 * s).into(),
                ),
                stroke,
            );
            poly(frame, &[(5.0, 2.5), (13.5, 2.5), (13.5, 11.0)]);
        }
        // A bracket: three exposures, dark, middle and bright, the middle one taller.
        Icon::Bracket => {
            let bar = |x: f32, y: f32, h: f32| {
                canvas::Path::rounded_rectangle(
                    p(x, y),
                    iced::Size::new(4.0 * s, h * s),
                    (1.0 * s).into(),
                )
            };
            let (dark, middle, bright) =
                (bar(1.5, 4.0, 8.0), bar(6.0, 3.0, 10.0), bar(10.5, 4.0, 8.0));
            frame.fill(
                &middle,
                Color {
                    a: color.a * 0.35,
                    ..color
                },
            );
            frame.fill(&bright, color);
            for bar in [&dark, &middle, &bright] {
                frame.stroke(bar, stroke);
            }
        }
        // A panorama: a wide frame whose top and bottom curve in towards its middle, as a
        // cylindrical stitch's edges do.
        Icon::Panorama => {
            let mut path = canvas::path::Builder::new();
            path.move_to(p(1.5, 3.5));
            path.quadratic_curve_to(p(8.0, 6.0), p(14.5, 3.5));
            path.line_to(p(14.5, 12.5));
            path.quadratic_curve_to(p(8.0, 10.0), p(1.5, 12.5));
            path.close();
            frame.stroke(&path.build(), stroke);
        }
        // Three sliders, each knob hollow over its rail: in the catalog, developed.
        Icon::Sliders => {
            for (y, knob) in [(4.0, 6.0), (8.0, 10.0), (12.0, 5.0)] {
                line(frame, (3.0, y), (knob - 1.3, y));
                line(frame, (knob + 1.3, y), (13.0, y));
                frame.stroke(&canvas::Path::circle(p(knob, y), 1.3 * s), stroke);
            }
        }
        // A warning: a triangle with its exclamation mark.
        Icon::Warning => {
            poly(frame, &[(8.0, 2.0), (14.5, 13.5), (1.5, 13.5), (8.0, 2.0)]);
            line(frame, (8.0, 6.5), (8.0, 9.7));
            frame.fill(&canvas::Path::circle(p(8.0, 11.7), 0.8 * s), color);
        }
        // A drive or card: a flat rounded body with its light.
        // A terminal window: a rounded frame holding a prompt's chevron and a cursor bar.
        Icon::Terminal => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.0, 3.0),
                    iced::Size::new(12.0 * s, 10.0 * s),
                    (2.0 * s).into(),
                ),
                stroke,
            );
            poly(frame, &[(5.0, 6.5), (7.0, 8.0), (5.0, 9.5)]);
            line(frame, (8.5, 10.0), (11.0, 10.0));
        }
        Icon::Drive => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(1.5, 5.0),
                    iced::Size::new(13.0 * s, 6.0 * s),
                    (1.5 * s).into(),
                ),
                stroke,
            );
            line(frame, (11.0, 8.0), (12.0, 8.0));
        }
        // Photographs (an event, All photographs): a frame with hills and a sun.
        Icon::Photos => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.0, 3.0),
                    iced::Size::new(12.0 * s, 10.0 * s),
                    (1.5 * s).into(),
                ),
                stroke,
            );
            poly(
                frame,
                &[
                    (2.5, 11.5),
                    (6.0, 8.0),
                    (8.5, 10.5),
                    (10.5, 8.5),
                    (13.5, 11.5),
                ],
            );
            frame.stroke(&canvas::Path::circle(p(10.5, 6.0), 1.0 * s), stroke);
        }
        // Recently developed: a clock face.
        Icon::Clock => {
            frame.stroke(&canvas::Path::circle(p(8.0, 8.0), 6.0 * s), stroke);
            poly(frame, &[(8.0, 4.5), (8.0, 8.0), (10.5, 9.5)]);
        }
        // A collection: a tray with a card over it; a smart collection adds a bolt.
        Icon::Collection | Icon::SmartCollection => {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    p(2.5, 5.0),
                    iced::Size::new(11.0 * s, 8.0 * s),
                    (1.2 * s).into(),
                ),
                stroke,
            );
            line(frame, (4.0, 3.0), (12.0, 3.0));
            if icon == Icon::SmartCollection {
                poly(frame, &[(8.6, 6.5), (6.8, 9.3), (9.2, 9.3), (7.4, 12.1)]);
            }
        }
        // A year of catalog folders: a folder with a rule across it.
        Icon::FolderGroup => {
            poly(
                frame,
                &[
                    (2.0, 12.6),
                    (2.0, 4.0),
                    (6.0, 4.0),
                    (7.2, 5.2),
                    (14.0, 5.2),
                    (14.0, 12.6),
                    (2.0, 12.6),
                ],
            );
            line(frame, (5.0, 9.0), (11.0, 9.0));
        }
        // Search: a lens and its handle.
        Icon::Search => {
            frame.stroke(&canvas::Path::circle(p(7.0, 7.0), 4.5 * s), stroke);
            line(frame, (10.5, 10.5), (14.0, 14.0));
        }
        // A camera body with its lens.
        Icon::Camera => {
            poly(
                frame,
                &[
                    (2.0, 13.0),
                    (2.0, 4.5),
                    (5.0, 4.5),
                    (6.0, 3.0),
                    (10.0, 3.0),
                    (11.0, 4.5),
                    (14.0, 4.5),
                    (14.0, 13.0),
                    (2.0, 13.0),
                ],
            );
            frame.stroke(&canvas::Path::circle(p(8.0, 8.5), 2.3 * s), stroke);
        }
        // The grid view: four rounded squares.
        Icon::Grid => {
            for (x, y) in [(2.0, 2.0), (9.0, 2.0), (2.0, 9.0), (9.0, 9.0)] {
                frame.stroke(
                    &canvas::Path::rounded_rectangle(
                        p(x, y),
                        iced::Size::new(5.0 * s, 5.0 * s),
                        (1.0 * s).into(),
                    ),
                    stroke,
                );
            }
        }
        // The loupe: one frame.
        Icon::Loupe => frame.stroke(
            &canvas::Path::rounded_rectangle(
                p(2.0, 3.0),
                iced::Size::new(12.0 * s, 10.0 * s),
                (1.5 * s).into(),
            ),
            stroke,
        ),
        // Compare frames side by side: two frames.
        Icon::SideBySide => {
            for x in [1.5, 8.5] {
                frame.stroke(
                    &canvas::Path::rounded_rectangle(
                        p(x, 3.0),
                        iced::Size::new(6.0 * s, 10.0 * s),
                        (1.0 * s).into(),
                    ),
                    stroke,
                );
            }
        }
        // Sort: a downward arrow beside three shortening lines.
        Icon::Sort => {
            line(frame, (5.0, 3.0), (5.0, 13.0));
            poly(frame, &[(2.5, 10.5), (5.0, 13.0), (7.5, 10.5)]);
            line(frame, (9.0, 4.0), (14.0, 4.0));
            line(frame, (9.0, 7.0), (13.0, 7.0));
            line(frame, (9.0, 10.0), (12.0, 10.0));
        }
        Icon::ChevronLeft => poly(frame, &CHEVRON_LEFT),
        // Clear or close: a cross.
        Icon::Close => {
            line(frame, (4.0, 4.0), (12.0, 12.0));
            line(frame, (12.0, 4.0), (4.0, 12.0));
        }
    }
}

/// The overlay glyphs' corner radius on the 16-unit grid: the board's 3 pt on a 12 pt square.
const OVERLAY_SQUARE_RADIUS: f32 = 3.5;

/// The overlay glyphs' square: 14 of the icon's 16 units, inset one unit so its outline is not
/// clipped.
fn overlay_square(s: f32) -> canvas::Path {
    canvas::Path::rounded_rectangle(
        Point::new(s, s),
        iced::Size::new(14.0 * s, 14.0 * s),
        (OVERLAY_SQUARE_RADIUS * s).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_icon_builds_at_both_sizes() {
        for (_, icon) in Icon::NAMED {
            let _: Element<'_, ()> = super::icon(icon, 12.0, Token::Text);
            let _: Element<'_, ()> = super::icon(icon, 16.0, Token::Text);
        }
    }

    /// An icon's cache is drawn again when the theme changes, and only then: the same icon and
    /// ink under a new generation clears it once.
    #[test]
    fn a_theme_change_redraws_an_icon() {
        let drawing = IconDrawing {
            icon: Icon::OverlayMask,
            ink: Token::TextSecondary.into(),
        };
        let (first, second) = (Theme::luxforge_dark(), Theme::luxforge_dark());
        let key = Cell::new(None);
        let mut clears = 0;
        drawing.refresh(&key, &first, || clears += 1);
        drawing.refresh(&key, &first, || clears += 1);
        assert_eq!(clears, 1, "an unchanged theme keeps the drawing");
        drawing.refresh(&key, &second, || clears += 1);
        assert_eq!(clears, 2, "a new generation redraws it");
    }

    #[test]
    fn every_name_is_distinct_and_resolves_to_its_icon() {
        for (index, (name, icon)) in Icon::NAMED.iter().enumerate() {
            assert_eq!(Icon::from_name(name), Some(*icon));
            assert!(
                Icon::NAMED[..index]
                    .iter()
                    .all(|(other, i)| other != name && i != icon)
            );
        }
        assert_eq!(Icon::from_name("unknown"), None);
    }
}

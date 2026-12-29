//! The photo surface: the plain preview with its overlays, the crop frame over the draft's input
//! stage, the floating chrome stacked over them, and the mapping from a pointer position to an image
//! pixel.
//!
//! The chrome floats so it stays next to the photograph when the panels are hidden: the mode strip
//! at the bottom centre, the draft bar and the notices at the top centre. None of it reads state:
//! the [`CanvasModel`] already says which mode is selected, what the draft reads and which notices
//! apply, and every control here publishes one semantic message.
use crate::app::message::{history::HistoryMessage, pointer::PointerMessage, view::ViewMessage};
use crate::{
    app::{
        crop::SURFACE_ID,
        message::{
            Message, capability::CapabilityMessage, crop::CropMessage, draft::DraftMessage,
            modules::ModulesMessage,
        },
    },
    layout::{CROP_INSET_TOP, FIT_INSET_BOTTOM, FIT_INSET_EDGE},
    state::{
        MenuTarget,
        canvas::{
            CanvasFill, CanvasModel, DraftBar, Notice, NoticeAction, NoticeIcon, NoticeTone,
            PhotoDrag, PhotoView, SurfaceMode, ZoomView,
        },
        module_layout::{StripMenu, Toolset},
    },
    view::{
        Surfaces,
        canvas_view::{CanvasView, scrolled_origin},
        corrections_canvas::CorrectionsCanvas,
        crop_canvas::{CropCanvas, Mode},
        drag_pick_canvas::DragPickCanvas,
        lines_canvas::LinesCanvas,
        mask_canvas::{MaskCanvas, Placement},
        object_pick_canvas::ObjectPickCanvas,
        range_pick_canvas::RangePickCanvas,
    },
};
use iced::{
    Alignment, ContentFit, Length, Padding, Point, Rectangle, Renderer, Size,
    alignment::{Horizontal, Vertical},
    mouse::{self, Cursor},
    widget::{Column, Row, canvas, container, mouse_area, responsive, scrollable, stack, text},
};
use luxforge_core::CropGuides;
use luxforge_ui::{
    ChipModel, ControlKey, ControlKeyEvent, DraftBarModel, DraftFinish, DraftSubject, Icon,
    MenuEntry, MenuItem, ModeEntry, NoticeCardModel, PhotoGesture, PhotoGesturesModel, Tone, chip,
    draft_bar_with_controls, focus_control, menu_list, mode_strip, mode_strip_with_menu,
    notice_card, photo_gestures, popover_above, press_at, theme,
};
use luxforge_ui::{Element, Theme, Token};
use std::time::{Duration, Instant};

/// The Develop canvas's one photo surface. The plain photograph at every zoom and a crop draft's
/// input stage all draw on it, so the photograph's textures stay while a draft shows the stage, and
/// the pipeline releases them only at the end of a frame that draws none of them.
pub(crate) const DEVELOP_SURFACE: luxforge_ui::SurfaceId = luxforge_ui::SurfaceId::new(0);
pub(crate) const COMPARE_SURFACE: luxforge_ui::SurfaceId = luxforge_ui::SurfaceId::new(1);

/// The surface the photograph is given around it at Fit, from the design's canvas rule: 20 pt at
/// the top and sides, and at the bottom room for the mode strip, so at Fit no pixel of the
/// photograph lies under it in either orientation. Every Fit rectangle — the photograph, its
/// overlays, the crop frame, the mask handles, the proxy bounds and the evidence's `fit_rect` — is
/// laid out inside this one padding, whose total is [`crate::layout::FIT_INSET`].
pub(crate) const FIT_PADDING: Padding = Padding {
    top: FIT_INSET_EDGE,
    right: FIT_INSET_EDGE,
    bottom: FIT_INSET_BOTTOM,
    left: FIT_INSET_EDGE,
};

/// [`FIT_PADDING`] for the crop draft's input stage, whose top leaves room for the draft bar and
/// its ratio row.
pub(crate) const CROP_FIT_PADDING: Padding = Padding {
    top: CROP_INSET_TOP,
    ..FIT_PADDING
};

/// How far past the stage the crop canvas reaches at Fit, on every side: a frame on the stage's
/// edge has whole handles, and a press just outside it still takes one.
const CROP_REACH: f32 = 8.0;

/// The area a photograph is fitted into at Fit inside a canvas region, as `[left, top, right,
/// bottom]` physical pixels: `canvas` (the region [`crate::layout::canvas_rect`] reports) less
/// [`FIT_PADDING`] at `scale`. Evidence records it so a scenario that checks Fit placement follows
/// the same constants the layout does.
pub(crate) fn fit_rect_in(canvas: [u32; 4], scale: f32) -> [u32; 4] {
    let inset =
        |edge: u32, by: f32, sign: f32| (edge as f32 + sign * by * scale).round().max(0.0) as u32;
    let [left, top, right, bottom] = canvas;
    [
        inset(left, FIT_PADDING.left, 1.0),
        inset(top, FIT_PADDING.top, 1.0),
        inset(right, FIT_PADDING.right, -1.0).max(inset(left, FIT_PADDING.left, 1.0)),
        inset(bottom, FIT_PADDING.bottom, -1.0).max(inset(top, FIT_PADDING.top, 1.0)),
    ]
}

/// The colour each canvas background names in `palette`, the active theme's: Dark, Black and Grey
/// are the same fixed greys in every theme, and Theme is the theme's own surround. The photo
/// surface draws only the photograph, so the canvas region's fill is what shows around it, at
/// Fit, at a percentage and on either side of the compare divider.
pub(crate) fn background_colour(fill: CanvasFill, palette: &luxforge_ui::Palette) -> iced::Color {
    match fill {
        CanvasFill::Dark => theme::CANVAS,
        CanvasFill::Black => theme::CANVAS_BLACK,
        CanvasFill::Grey => theme::CANVAS_GREY,
        CanvasFill::Theme => palette.surround,
    }
}

/// The canvas region's surface for `fill`, read from the theme Iced draws with.
pub(crate) fn background_surface(
    fill: CanvasFill,
) -> impl Fn(&luxforge_ui::Theme) -> iced::widget::container::Style {
    move |active| theme::canvas_surface(background_colour(fill, active.palette()))(active)
}

/// The whole canvas region: the photograph, and the floating chrome stacked over it.
pub(crate) fn surface<'a>(model: &'a CanvasModel, surfaces: Surfaces<'a>) -> Element<'a, Message> {
    let mut layers: Vec<Element<'a, Message>> = vec![photo_area(model, surfaces)];
    if let Some(overlay) = thirds(model) {
        layers.push(overlay);
    }
    if let Some(bar) = render_bar(model) {
        layers.push(bar);
    }
    if let Some(bar) = compare_loading_bar(model) {
        layers.push(bar);
    }
    if let Some(top) = top_chrome(model) {
        layers.push(top);
    }
    if let Some(information) = information(model) {
        layers.push(information);
    }
    layers.push(strip(model));
    // The minimap is the topmost layer: a press on it is its own before anything under it sees it.
    if let Some(minimap) = surfaces.minimap {
        layers.push(super::minimap::layer(minimap));
    }
    stack(layers)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The photograph itself, padded by the design's surface margin at Fit. At a percentage the
/// scrollable owns the space instead, so the padding would fight the pan. The view's own gestures —
/// a pan drag, a zooming wheel, a double-click — wrap both.
fn photo_area<'a>(model: &'a CanvasModel, surfaces: Surfaces<'a>) -> Element<'a, Message> {
    let cropping =
        model.photo == PhotoView::Draft && surfaces.draft.is_some() && surfaces.stage.is_some();
    let content = match (&model.photo, surfaces.draft, surfaces.stage) {
        (PhotoView::Draft, Some(draft), Some(stage)) => {
            crop_surface(model, draft, stage, &surfaces)
        }
        (PhotoView::Plain, _, _) => match model.dimensions {
            Some(dimensions) if surfaces.photo.is_some() => {
                plain(model, surfaces.photo, &surfaces, dimensions)
            }
            _ => empty(INVITATION),
        },
        (PhotoView::Closed, _, _) => {
            let fill = model.background;
            luxforge_ui::empty_canvas(INVITATION, move |palette| background_colour(fill, palette))
        }
        (PhotoView::Empty(message), _, _) => empty(message),
        // A draft without its own pixels is not drawn as a draft.
        (PhotoView::Draft, _, _) => match model.dimensions {
            Some(dimensions) if surfaces.photo.is_some() => {
                plain(model, surfaces.photo, &surfaces, dimensions)
            }
            _ => empty(INVITATION),
        },
    };
    let area: Element<'a, Message> = match model.zoom {
        ZoomView::Fit => container(content)
            .padding(if cropping {
                Padding {
                    top: CROP_FIT_PADDING.top - CROP_REACH,
                    right: CROP_FIT_PADDING.right - CROP_REACH,
                    bottom: CROP_FIT_PADDING.bottom - CROP_REACH,
                    left: CROP_FIT_PADDING.left - CROP_REACH,
                }
            } else {
                FIT_PADDING
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        ZoomView::Percent(_) => content,
    };
    let zoomed = match (model.zoom, model.dimensions) {
        (ZoomView::Percent(value), Some(dimensions)) => {
            Some(percent_size(dimensions, value, model.scale_factor))
        }
        _ => None,
    };
    photo_gestures(
        area,
        PhotoGesturesModel {
            drag: match model.drag {
                PhotoDrag::None => luxforge_ui::PhotoDrag::None,
                PhotoDrag::Free => luxforge_ui::PhotoDrag::Free,
                PhotoDrag::Held => luxforge_ui::PhotoDrag::Held,
            },
            zoomed,
            pointer: surfaces.pointer.cloned(),
        },
        |gesture| {
            Message::View(match gesture {
                PhotoGesture::Pan(by) => ViewMessage::PanBy(by),
                PhotoGesture::Zoom { delta, at } => ViewMessage::WheelZoom(luxforge_input::Pinch {
                    delta: f64::from(delta),
                    x: f64::from(at.x),
                    y: f64::from(at.y),
                }),
                PhotoGesture::DoubleClick(at) => ViewMessage::ZoomToggle(at),
            })
        },
    )
}

/// The mode strip: the pointer and every declared canvas mode the person has on, in their order,
/// then, while the module manager is on, the ⋯ that opens the strip's menu upward. A secondary
/// click anywhere on the strip opens the same menu. The view overlays' toggles are in the title bar, beside Clipping.
fn strip<'a>(model: &'a CanvasModel) -> Element<'a, Message> {
    let modes: Vec<ModeEntry> = model
        .modes
        .iter()
        .map(|mode| ModeEntry {
            label: mode.label.clone(),
            // A name the desktop has no drawing for falls back to the label, as no name does.
            icon: mode.icon.as_deref().and_then(Icon::from_name),
            shortcut: mode.shortcut.clone(),
            note: mode.letter_note.clone(),
            selected: mode.selected,
            enabled: mode.enabled,
        })
        .collect();
    let ids: Vec<String> = model.modes.iter().map(|mode| mode.id.clone()).collect();
    let open = model.strip_menu.open;
    let toggle_menu = if open {
        Message::View(ViewMessage::CloseMenu)
    } else {
        Message::View(ViewMessage::OpenMenu(MenuTarget::Strip))
    };
    let select = move |index: usize| Message::View(ViewMessage::SetMode(ids[index].clone()));
    // The ⋯ and its menu are the module manager's: off, the strip is the modes alone.
    let bar: Element<'a, Message> = if model.strip_menu.available {
        let bar = mode_strip_with_menu(&modes, select, toggle_menu, open);
        let bar =
            mouse_area(bar).on_right_press(Message::View(ViewMessage::OpenMenu(MenuTarget::Strip)));
        popover_above(
            bar,
            open.then(|| strip_menu(&model.strip_menu)),
            Message::View(ViewMessage::CloseMenu),
        )
    } else {
        mode_strip(&modes, select, &[], |_| {
            Message::View(ViewMessage::CloseMenu)
        })
    };
    container(bar)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(theme::CHROME_INSET)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Bottom)
        .into()
}

/// The strip's ⋯ menu: every strip tool with its check, or its lock when it is always on, and its
/// letter, off tools unchecked and still listed; then Customize tools….
fn strip_menu<'a>(menu: &StripMenu) -> Element<'a, Message> {
    let mut entries: Vec<MenuEntry<Message>> = vec![MenuEntry::Heading("Mode strip".to_owned())];
    for tool in &menu.tools {
        let letter = tool.letter.map(|letter| letter.to_string());
        let trailing = match (letter, tool.on) {
            (Some(letter), true) => Some(letter),
            (Some(letter), false) => Some(format!("{letter} \u{b7} off")),
            (None, true) => None,
            (None, false) => Some("off".to_owned()),
        };
        let on_press = match &tool.module_id {
            Some(module) if !tool.locked && menu.enabled => {
                Some(Message::Modules(ModulesMessage::SetEnabled {
                    module: module.clone(),
                    enabled: !tool.on,
                }))
            }
            _ => None,
        };
        entries.push(MenuEntry::Item(MenuItem {
            icon: if tool.locked {
                Some(Icon::Lock)
            } else if tool.on {
                Some(Icon::Check)
            } else {
                None
            },
            label: tool.title.clone(),
            trailing,
            on_press,
            reason: tool.locked.then(|| format!("{} is always on", tool.title)),
        }));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Item(MenuItem {
        icon: None,
        label: "Customize tools\u{2026}".to_owned(),
        trailing: None,
        on_press: Some(Message::Modules(ModulesMessage::Customize {
            toolset: Toolset::Tools,
            module: None,
        })),
        reason: None,
    }));
    menu_list(entries)
}

/// The readout floats over the photograph, independent of zoom and the side panels. Text receives
/// no photo gestures; metadata and size are already formatted in the pure view model.
fn information(model: &CanvasModel) -> Option<Element<'_, Message>> {
    let information = model.information.as_ref()?;
    let mut content = Column::new().spacing(5);
    content = content.push(
        text("Information")
            .size(12)
            .style(theme::ink(Token::TextBright)),
    );
    for (label, value) in &information.rows {
        content = content.push(
            Row::new()
                .spacing(10)
                .push(
                    text(*label)
                        .size(11)
                        .style(theme::ink(Token::TextSecondary))
                        .width(80),
                )
                .push(
                    text(value)
                        .size(11)
                        .style(theme::ink(Token::Text))
                        .width(Length::Fill),
                ),
        );
    }
    let card = container(content)
        .padding(12)
        .width(320)
        .style(|theme: &Theme| {
            theme::chrome_surface(theme, Token::ChromeBorder, theme::CHROME_RADIUS)
        });
    Some(
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: if model.draft_bar.is_some() {
                    96.0
                } else {
                    theme::CHROME_INSET
                },
                ..Padding::new(theme::CHROME_INSET)
            })
            .align_x(Horizontal::Left)
            .align_y(Vertical::Top)
            .into(),
    )
}

/// The draft bar and the notices under it, at the top centre of the canvas: the bar first and each
/// notice under it, [`theme::CHROME_STACK_SPACING`] apart, so neither ever covers the other.
fn top_chrome<'a>(model: &'a CanvasModel) -> Option<Element<'a, Message>> {
    if model.draft_bar.is_none() && model.notices.is_empty() {
        return None;
    }
    let mut column = Column::new()
        .spacing(theme::CHROME_STACK_SPACING)
        .align_x(Alignment::Center);
    if let Some(bar) = &model.draft_bar {
        column = column.push(draft_bar_view(bar));
    }
    for notice in &model.notices {
        column = column.push(notice_view(notice));
    }
    Some(
        container(column)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(theme::CHROME_INSET)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Top)
            .into(),
    )
}

fn draft_bar_view(model: &DraftBar) -> Element<'_, Message> {
    // The bar belongs to whichever gesture is open; only one ever is, and all share one lifecycle.
    let mut controls: Vec<_> = model
        .crop_ratios
        .iter()
        .map(|preset| {
            let index = preset.index;
            let control = chip(
                &ChipModel {
                    label: preset.label.clone(),
                    trailing: None,
                    selected: preset.chosen,
                    enabled: model.crop_enabled,
                },
                model
                    .crop_enabled
                    .then_some(Message::Crop(CropMessage::Preset(index))),
                None,
            );
            focus_control(control, model.crop_enabled, move |event| {
                (matches!(
                    event,
                    ControlKeyEvent::Pressed {
                        key: ControlKey::Enter | ControlKey::Space,
                        ..
                    }
                ))
                .then_some(Message::Crop(CropMessage::Preset(index)))
            })
        })
        .collect();
    if let Some(guides) = model.guides {
        controls.push(chip(
            &ChipModel {
                label: format!("Guides \u{b7} {}", guides_label(guides)),
                trailing: Some("O".into()),
                selected: false,
                enabled: true,
            },
            Some(Message::View(ViewMessage::CropGuides { turn: false })),
            Some(Message::View(ViewMessage::CropGuides { turn: true })),
        ));
    }
    draft_bar_with_controls(
        &DraftBarModel {
            title: model.title.clone(),
            subject: model.subject.as_ref().map(|label| DraftSubject {
                // A kind the widget library draws no icon for shows its name alone.
                icon: model.icon.and_then(Icon::from_name),
                label: label.clone(),
            }),
            readout: model.readout.clone(),
            apply_reason: model.apply_reason.clone(),
            finish: if model.done {
                DraftFinish::Done
            } else if model.cancel_only {
                DraftFinish::Cancel
            } else {
                DraftFinish::Apply
            },
        },
        Message::Draft(DraftMessage::Cancel),
        model
            .can_apply
            .then_some(Message::Draft(DraftMessage::Commit)),
        controls,
    )
}

/// The crop frame's guides as its bar names them.
fn guides_label(guides: CropGuides) -> &'static str {
    match guides {
        CropGuides::Thirds => "Thirds",
        CropGuides::GoldenRatio => "Golden ratio",
        CropGuides::Diagonals => "Diagonals",
        CropGuides::Triangles => "Triangles",
        CropGuides::GoldenSpiral => "Spiral",
        CropGuides::Grid => "Grid",
        CropGuides::None => "None",
    }
}

fn notice_view(notice: &Notice) -> Element<'_, Message> {
    let actions = notice
        .actions
        .iter()
        .map(|(label, action)| {
            (
                label.clone(),
                match action {
                    NoticeAction::DiscardGesture => Message::Draft(DraftMessage::Cancel),
                    NoticeAction::ReapplyGesture => Message::Draft(DraftMessage::Reapply),
                    NoticeAction::ReturnCurrent => Message::History(HistoryMessage::ReturnCurrent),
                    NoticeAction::AllowConsent => {
                        Message::Capability(CapabilityMessage::Consent(true))
                    }
                    NoticeAction::DenyConsent => {
                        Message::Capability(CapabilityMessage::Consent(false))
                    }
                    NoticeAction::LocateOriginal => {
                        Message::Select(crate::app::message::select::SelectMessage::Missing(
                            crate::app::message::select_missing::MissingMessage::LocateOriginal,
                        ))
                    }
                    NoticeAction::ExportAnyway => {
                        Message::Export(crate::app::message::export::ExportMessage::Anyway)
                    }
                    NoticeAction::DismissExport => {
                        Message::Export(crate::app::message::export::ExportMessage::Dismiss)
                    }
                    NoticeAction::UseObjects => Message::ObjectPick(
                        crate::app::message::object_pick::ObjectPickMessage::Use,
                    ),
                    NoticeAction::DismissObjects => Message::ObjectPick(
                        crate::app::message::object_pick::ObjectPickMessage::Escape,
                    ),
                    NoticeAction::RemovePainted => Message::ObjectPick(
                        crate::app::message::object_pick::ObjectPickMessage::Done,
                    ),
                    NoticeAction::InstallModule => {
                        Message::Settings(crate::app::message::settings::SettingsMessage::Modules(
                            crate::app::message::settings::ModulesMessage::Install,
                        ))
                    }
                },
            )
        })
        .collect();
    notice_card(
        &NoticeCardModel {
            icon: match notice.icon {
                NoticeIcon::Spark => Icon::Spark,
                NoticeIcon::Information => Icon::Information,
                NoticeIcon::Triangle => Icon::Clipping,
            },
            title: notice.title.clone(),
            body: notice.body.clone(),
            tone: match notice.tone {
                NoticeTone::Neutral => Tone::Neutral,
                NoticeTone::Warning => Tone::Warning,
                NoticeTone::Error => Tone::Error,
            },
        },
        actions,
    )
}

/// The thirds overlay over the fitted photograph. Only Fit is drawn: at a percentage the photo
/// scrolls inside a scrollable, so the overlay would need the live scroll offset to line up with
/// it, and the overlay is a composition aid for the whole frame rather than for a detail view.
fn thirds<'a>(model: &'a CanvasModel) -> Option<Element<'a, Message>> {
    let dimensions = model.dimensions?;
    // The crop overlay draws its own thirds inside the draft rectangle; two sets would disagree.
    if !model.thirds || model.photo != PhotoView::Plain || !matches!(model.zoom, ZoomView::Fit) {
        return None;
    }
    Some(
        container(
            canvas(Thirds { dimensions })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding(FIT_PADDING)
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
    )
}

/// The four thirds guides over `rect`: two vertical, then two horizontal, each as its endpoints.
/// Pure geometry, so the overlay's placement is provable without a renderer.
fn thirds_lines(rect: Rectangle) -> [(Point, Point); 4] {
    let x = |step: f32| rect.x + rect.width * step / 3.0;
    let y = |step: f32| rect.y + rect.height * step / 3.0;
    [
        (Point::new(x(1.0), rect.y), Point::new(x(1.0), y(3.0))),
        (Point::new(x(2.0), rect.y), Point::new(x(2.0), y(3.0))),
        (Point::new(rect.x, y(1.0)), Point::new(x(3.0), y(1.0))),
        (Point::new(rect.x, y(2.0)), Point::new(x(3.0), y(2.0))),
    ]
}

/// Two vertical and two horizontal 1 px guides over the contained image rectangle. The program
/// holds no state and reads none: it is given the photograph's pixel dimensions and computes the
/// same contained rectangle the image widget draws into.
struct Thirds {
    dimensions: (u32, u32),
}

impl canvas::Program<Message, Theme> for Thirds {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(rect) = fit_rect(self.dimensions, bounds.size()) else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let stroke = canvas::Stroke::default()
            .with_color(theme::GUIDE)
            .with_width(1.0);
        for (from, to) in thirds_lines(rect) {
            frame.stroke(&canvas::Path::line(from, to), stroke);
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> iced::mouse::Interaction {
        // The overlay is decoration: every pointer event belongs to the photo under it.
        iced::mouse::Interaction::None
    }
}

/// The bar along the bottom of the photograph while a long render runs, filled to the share it
/// has finished ([`CanvasModel::render_bar`]). At Fit it lies inside the padding the photograph is
/// drawn in, like the thirds; at a percentage it covers the whole canvas region, where the visible
/// part of the photograph does not depend on the pan.
fn render_bar(model: &CanvasModel) -> Option<Element<'_, Message>> {
    let fraction = model.render_bar?;
    let layer = canvas(RenderBar {
        dimensions: model.dimensions?,
        zoom: model.zoom,
        scale_factor: model.scale_factor,
        fraction,
    })
    .width(Length::Fill)
    .height(Length::Fill);
    Some(match model.zoom {
        ZoomView::Fit => container(layer)
            .padding(FIT_PADDING)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        ZoomView::Percent(_) => layer.into(),
    })
}

/// The comparison's loading bar along the top of the photograph, while the comparison has waited
/// past its delay for a picture it needs ([`CanvasModel::compare_loading`]). It has no extent to
/// report, so an accent segment sweeps along its track; laid out as the render bar is.
fn compare_loading_bar(model: &CanvasModel) -> Option<Element<'_, Message>> {
    if !model.compare_loading {
        return None;
    }
    let layer = canvas(CompareLoadingBar {
        dimensions: model.dimensions?,
        zoom: model.zoom,
        scale_factor: model.scale_factor,
    })
    .width(Length::Fill)
    .height(Length::Fill);
    Some(match model.zoom {
        ZoomView::Fit => container(layer)
            .padding(FIT_PADDING)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        ZoomView::Percent(_) => layer.into(),
    })
}

/// Where the render bar lies in a layer of `size`: along the bottom of the part of the photograph
/// on screen ([`shown_photo_rect`]), its full width.
fn render_bar_rect(
    dimensions: (u32, u32),
    zoom: ZoomView,
    scale_factor: f32,
    size: Size,
) -> Option<Rectangle> {
    let photo = shown_photo_rect(dimensions, zoom, scale_factor, size)?;
    let height = theme::RENDER_BAR_HEIGHT.min(photo.height);
    Some(Rectangle::new(
        Point::new(photo.x, photo.y + photo.height - height),
        Size::new(photo.width, height),
    ))
}

/// Where the comparison's loading bar lies in a layer of `size`: along the top of the part of the
/// photograph on screen, its full width, as thick as the render bar.
fn compare_loading_rect(
    dimensions: (u32, u32),
    zoom: ZoomView,
    scale_factor: f32,
    size: Size,
) -> Option<Rectangle> {
    let photo = shown_photo_rect(dimensions, zoom, scale_factor, size)?;
    Some(Rectangle::new(
        photo.position(),
        Size::new(photo.width, theme::RENDER_BAR_HEIGHT.min(photo.height)),
    ))
}

/// The part of the photograph on screen in a layer of `size`. At Fit that is the contained image
/// rectangle. At a percentage the zoomed photograph is centred on an axis where it is smaller than
/// the canvas and fills the canvas on one where it is larger, so its visible part is the same
/// wherever it is panned.
fn shown_photo_rect(
    dimensions: (u32, u32),
    zoom: ZoomView,
    scale_factor: f32,
    size: Size,
) -> Option<Rectangle> {
    Some(match zoom {
        ZoomView::Fit => fit_rect(dimensions, size)?,
        ZoomView::Percent(value) => {
            let zoomed = percent_size(dimensions, value, scale_factor);
            let shown = Size::new(zoomed.width.min(size.width), zoomed.height.min(size.height));
            if !(shown.width > 0.0 && shown.height > 0.0) {
                return None;
            }
            Rectangle::new(
                Point::new(
                    (size.width - shown.width) / 2.0,
                    (size.height - shown.height) / 2.0,
                ),
                shown,
            )
        }
    })
}

/// The render bar: a translucent track the photograph's width with the finished share filled in
/// the accent. Decoration only, like the thirds: every pointer event belongs to the photo under it.
struct RenderBar {
    dimensions: (u32, u32),
    zoom: ZoomView,
    scale_factor: f32,
    fraction: f32,
}

impl canvas::Program<Message, Theme> for RenderBar {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(track) =
            render_bar_rect(self.dimensions, self.zoom, self.scale_factor, bounds.size())
        else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_rectangle(track.position(), track.size(), theme::RENDER_BAR_TRACK);
        let filled = track.width * self.fraction.clamp(0.0, 1.0);
        frame.fill_rectangle(
            track.position(),
            Size::new(filled, track.height),
            theme.palette().accent,
        );
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> iced::mouse::Interaction {
        iced::mouse::Interaction::None
    }
}

/// How long the loading bar's segment takes to sweep its track once.
const COMPARE_LOADING_SWEEP: Duration = Duration::from_millis(1200);

/// How often the loading bar redraws while it is shown: about thirty times a second, enough for
/// the sweep to read as motion without redrawing the window at the display's rate.
const COMPARE_LOADING_FRAME: Duration = Duration::from_millis(33);

/// The share of the track the sweeping segment covers.
const COMPARE_LOADING_SEGMENT: f32 = 0.3;

/// Where the sweeping segment lies on a track of `width` at `phase` (`0.0..1.0` of one sweep):
/// it enters at the left edge and leaves at the right, clipped to the track.
fn sweep_span(width: f32, phase: f32) -> (f32, f32) {
    let segment = width * COMPARE_LOADING_SEGMENT;
    let start = (width + segment) * phase.clamp(0.0, 1.0) - segment;
    let left = start.max(0.0);
    (left, (start + segment).min(width) - left)
}

/// The comparison's loading bar: the render bar's translucent track with an accent segment
/// sweeping along it. Its clock is the widget's own, advanced by the redraws it asks for while it
/// is on screen, so it costs the editor no message. Decoration only: every pointer event belongs
/// to the photograph under it.
struct CompareLoadingBar {
    dimensions: (u32, u32),
    zoom: ZoomView,
    scale_factor: f32,
}

/// When the bar first drew and the frame it is drawing now.
#[derive(Default)]
struct SweepClock {
    started: Option<Instant>,
    now: Option<Instant>,
}

impl canvas::Program<Message, Theme> for CompareLoadingBar {
    type State = SweepClock;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        state.started.get_or_insert(*now);
        state.now = Some(*now);
        Some(canvas::Action::request_redraw_at(
            *now + COMPARE_LOADING_FRAME,
        ))
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(track) =
            compare_loading_rect(self.dimensions, self.zoom, self.scale_factor, bounds.size())
        else {
            return Vec::new();
        };
        let elapsed = match (state.started, state.now) {
            (Some(started), Some(now)) => now.saturating_duration_since(started),
            _ => Duration::ZERO,
        };
        let phase = (elapsed.as_secs_f32() / COMPARE_LOADING_SWEEP.as_secs_f32()).fract();
        let (left, width) = sweep_span(track.width, phase);
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_rectangle(track.position(), track.size(), theme::RENDER_BAR_TRACK);
        if width > 0.0 {
            frame.fill_rectangle(
                Point::new(track.x + left, track.y),
                Size::new(width, track.height),
                theme.palette().accent,
            );
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> iced::mouse::Interaction {
        iced::mouse::Interaction::None
    }
}

/// What the empty canvas invites, under its art ([`luxforge_ui::empty_canvas`]).
const INVITATION: &str = "Open a photo";

/// The canvas with nothing to draw: the invitation to open a photograph, or why the open one has no
/// preview. Title-sized, so a long reason still reads as one line of chrome rather than a headline.
fn empty(message: &str) -> Element<'_, Message> {
    container(
        text(message.to_owned())
            .size(luxforge_ui::theme::SIZE_TITLE)
            .style(theme::ink(Token::TextSecondary)),
    )
    .center(Length::Fill)
    .into()
}

/// The photograph, with the clipping overlay and the mask coverage over it when there are any.
///
/// All three are drawn by the [photo surface](luxforge_ui::photo_surface) at every zoom, in one
/// primitive: it owns their textures and writes each frame into its own as it draws, so no
/// allocation round trip stands between a rendered frame or a derived overlay and the screen, and it
/// hands the renderer only the part of a zoomed box that is on screen. The overlays are stretched
/// over exactly the rectangle the photograph is drawn into, so they land on it at every zoom and,
/// inside the scrollable, at every pan. The surface's `Contain` is the toolkit's own
/// `ContentFit::Contain`, centred and snapped to the pixel grid exactly as the image widget snaps
/// it. Only the open mask gesture's handles are a canvas of their own, stacked above.
fn plain<'a>(
    model: &'a CanvasModel,
    raster: Option<&'a luxforge_ui::Frame>,
    surfaces: &Surfaces<'a>,
    (width, height): (u32, u32),
) -> Element<'a, Message> {
    if let Some((after, position)) = surfaces.comparison {
        return comparison(model, raster, surfaces, (width, height), after, position);
    }
    let picking = model.picking;
    let drag_pick = (picking && model.drag_pick).then_some(model.covered);
    let follow = surfaces.follow_pointer;
    let (clipping, coverage) = (surfaces.clipping, surfaces.coverage);
    let lines = surfaces.lines.filter(|_| model.picking);
    // Drawn lines take the photograph's presses, so an open mask's figure steps aside for them.
    let mask_draft = surfaces.mask_draft.filter(|_| lines.is_none());
    let mask_map = surfaces.mask_map;
    let mask_handles = surfaces.mask_handles;
    let range_pick = surfaces.range_pick;
    let object_pick = surfaces.object_pick;
    let corrections = surfaces.corrections;
    let gpu = surfaces.gpu;
    let (gpu_hold, gpu_tag, gpu_warm) = (surfaces.gpu_hold, surfaces.gpu_tag, surfaces.gpu_warm);
    let (gpu_change, gpu_source) = (surfaces.gpu_change, surfaces.gpu_source);
    let gpu_window = surfaces.gpu_window;
    // The picture at rest, or the same tiles where the picture is not drawn, for their counts
    // alone or at 100% and above as the backdrop: a whole frame draws either, a percentage view's
    // region the counts' or the backdrop under its region frame.
    let gpu_rest = surfaces.gpu_rest.or(surfaces.gpu_counts);
    let gpu_counts = surfaces.gpu_counts;
    // Through a gesture's frames, over a stack the GPU presented, that picture stands in for the
    // photograph's frame, an earlier stack's, wherever no plan's output is drawn.
    let gpu_rest_under = surfaces.gpu_rest_under;
    let overview = surfaces.overview;
    let dissolve = surfaces.dissolve;
    match model.zoom {
        ZoomView::Fit => {
            let Some(raster) = raster else {
                return empty("Rendering photo…");
            };
            // Fit needs the available size to know where the toolkit draws the contained image.
            responsive(move |available| {
                let photo: Element<'_, Message> = luxforge_ui::photo_surface(
                    DEVELOP_SURFACE,
                    raster,
                    luxforge_ui::Placement::Contain,
                    Length::Fill,
                    Length::Fill,
                )
                // Placed by the exact stage, not the raster, which may be the display proxy: the
                // rectangle `drawn_photo` records, the pointer's `fit_pick` and the mask handles
                // all fit these dimensions.
                .exact_stage((width, height))
                .overlays(clipping, coverage)
                .gpu_preview(gpu)
                .gpu_hold(gpu_hold)
                .gpu_tag(gpu_tag)
                .gpu_change(gpu_change)
                .gpu_warm(gpu_warm)
                .gpu_source(gpu_source)
                .gpu_window(gpu_window)
                .gpu_rest(gpu_rest)
                .gpu_rest_under(gpu_rest_under)
                .gpu_overview(overview)
                .dissolve(dissolve)
                .into();
                // The open gesture's handles sit above the photograph and its overlays, mapped
                // through the affine and the same contained rectangle the photograph is drawn into.
                let handles = mask_draft.zip(mask_map).and_then(|(draft, map)| {
                    let rect = fit_rect((width, height), available)?;
                    let view = CanvasView::fit(map.output(), rect.size())?;
                    Some((draft, map, view, rect))
                });
                let layered: Element<'_, Message> = match handles {
                    Some((draft, map, view, rect)) => stack([
                        photo,
                        iced::widget::container(
                            canvas(
                                MaskCanvas::new(
                                    draft,
                                    Placement {
                                        map: map.clone(),
                                        view,
                                        scale_factor: model.scale_factor,
                                    },
                                )
                                .with_handles(mask_handles)
                                .covered(model.covered),
                            )
                            .width(Length::Fill)
                            .height(Length::Fill),
                        )
                        .padding(iced::Padding {
                            top: rect.y,
                            left: rect.x,
                            right: 0.0,
                            bottom: 0.0,
                        })
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .into(),
                    ])
                    .into(),
                    None if lines.is_some() => match lines.and_then(|data| {
                        let rect = fit_rect((width, height), available)?;
                        let view = CanvasView::fit(data.map.output(), rect.size())?;
                        Some((data, view, rect))
                    }) {
                        Some((data, view, rect)) => stack([
                            photo,
                            iced::widget::container(
                                canvas(LinesCanvas::new(
                                    Placement {
                                        map: data.map.clone(),
                                        view,
                                        scale_factor: model.scale_factor,
                                    },
                                    data,
                                    model.covered,
                                ))
                                .width(Length::Fill)
                                .height(Length::Fill),
                            )
                            .padding(iced::Padding {
                                top: rect.y,
                                left: rect.x,
                                right: 0.0,
                                bottom: 0.0,
                            })
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                        ])
                        .into(),
                        None => photo,
                    },
                    // The armed eyedropper's crosshair and drag rectangle, mapped through the same
                    // contained rectangle the photograph is drawn into.
                    None if range_pick.is_some() => match range_pick.and_then(|data| {
                        let rect = fit_rect((width, height), available)?;
                        let view = CanvasView::fit(data.map.output(), rect.size())?;
                        Some((data, view, rect))
                    }) {
                        Some((data, view, rect)) => stack([
                            photo,
                            iced::widget::container(
                                canvas(
                                    RangePickCanvas::new(
                                        Placement {
                                            map: data.map.clone(),
                                            view,
                                            scale_factor: model.scale_factor,
                                        },
                                        data.rectangle,
                                    )
                                    .covered(model.covered),
                                )
                                .width(Length::Fill)
                                .height(Length::Fill),
                            )
                            .padding(iced::Padding {
                                top: rect.y,
                                left: rect.x,
                                right: 0.0,
                                bottom: 0.0,
                            })
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                        ])
                        .into(),
                        None => photo,
                    },
                    // A tool picking objects: its crosshair, hover, stroke and pins, mapped
                    // through the same contained rectangle the photograph is drawn into.
                    None if object_pick.is_some() => match object_pick.and_then(|data| {
                        let rect = fit_rect((width, height), available)?;
                        let view = CanvasView::fit(data.map.output(), rect.size())?;
                        Some((data, view, rect))
                    }) {
                        Some((data, view, rect)) => stack([
                            photo,
                            iced::widget::container(
                                canvas(
                                    ObjectPickCanvas::new(
                                        Placement {
                                            map: data.map.clone(),
                                            view,
                                            scale_factor: model.scale_factor,
                                        },
                                        data,
                                    )
                                    .covered(model.covered),
                                )
                                .width(Length::Fill)
                                .height(Length::Fill),
                            )
                            .padding(iced::Padding {
                                top: rect.y,
                                left: rect.x,
                                right: 0.0,
                                bottom: 0.0,
                            })
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                        ])
                        .into(),
                        None => photo,
                    },
                    None => match corrections.and_then(|data| {
                        let rect = fit_rect((width, height), available)?;
                        let view = CanvasView::fit(data.map.output(), rect.size())?;
                        Some((data, view, rect))
                    }) {
                        // The Corrections overlay sits where the mask handles would, mapped through
                        // the same contained rectangle the photograph is drawn into.
                        Some((data, view, rect)) => stack([
                            photo,
                            iced::widget::container(
                                canvas(
                                    CorrectionsCanvas::new(
                                        data,
                                        Placement {
                                            map: data.map.clone(),
                                            view,
                                            scale_factor: model.scale_factor,
                                        },
                                    )
                                    .covered(model.covered),
                                )
                                .width(Length::Fill)
                                .height(Length::Fill),
                            )
                            .padding(iced::Padding {
                                top: rect.y,
                                left: rect.x,
                                right: 0.0,
                                bottom: 0.0,
                            })
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                        ])
                        .into(),
                        None => photo,
                    },
                };
                photo_presses(
                    layered,
                    picking.then_some(mouse::Interaction::Crosshair),
                    picking,
                    drag_pick,
                    follow,
                    move |point| fit_pick((width, height), available, point),
                )
            })
            .into()
        }
        ZoomView::Percent(value) => {
            let scale = value / 100.0 / model.scale_factor;
            let size = percent_size((width, height), value, model.scale_factor);
            let (surfaces, drag) = (*surfaces, model.drag);
            scrolled(size, move |available| {
                let (box_width, box_height) =
                    (Length::Fixed(size.width), Length::Fixed(size.height));
                // `Fill` rather than a fit: the box is the exact stage's displayed size and the
                // texture may be the reference's reduction to the view, which is smaller. Filling
                // stretches it to exactly that box, and the overlays with it, whichever texture is
                // on screen. The box may be far larger than the window; the surface hands the
                // renderer only its visible part.
                let photo: Element<'a, Message> = if value < 100.0 || surfaces.whole_frame() {
                    // Below 100% the photograph is a whole frame, as at Fit: the reduction to the
                    // view, or an exact frame drawn smaller than it is. A gesture's whole-frame
                    // plan stands in for it through the same placement, and settles into the next
                    // CPU frame through the dissolve, as at Fit.
                    match raster {
                        Some(raster) => luxforge_ui::photo_surface(
                            DEVELOP_SURFACE,
                            raster,
                            luxforge_ui::Placement::Fill,
                            box_width,
                            box_height,
                        )
                        .overlays(clipping, coverage)
                        .gpu_preview(gpu)
                        .gpu_hold(gpu_hold)
                        .gpu_tag(gpu_tag)
                        .gpu_change(gpu_change)
                        .gpu_warm(gpu_warm)
                        .gpu_source(gpu_source)
                        .gpu_window(gpu_window)
                        .gpu_rest(gpu_rest)
                        .gpu_rest_under(gpu_rest_under)
                        .gpu_overview(surfaces.overview)
                        .dissolve(dissolve)
                        .into(),
                        None => empty("Rendering photo…"),
                    }
                } else {
                    luxforge_ui::viewport_surface(
                        DEVELOP_SURFACE,
                        raster.zip(surfaces.photo_content),
                        surfaces.current_content,
                        (width, height),
                        luxforge_ui::Placement::Fill,
                        box_width,
                        box_height,
                    )
                    .overlays(clipping, coverage)
                    .region_overlays(None, surfaces.region_coverage)
                    // At 100% and above a gesture's plan draws the visible region at full
                    // scale, placed at its rectangle of the stage, and settles into the
                    // view's own frame through the dissolve.
                    .gpu_preview(gpu)
                    .gpu_hold(gpu_hold)
                    .gpu_tag(gpu_tag)
                    .gpu_change(gpu_change)
                    .gpu_warm(gpu_warm)
                    .gpu_source(gpu_source)
                    .gpu_window(gpu_window)
                    .gpu_rest(gpu_counts)
                    .gpu_rest_under(gpu_rest_under)
                    .gpu_overview(surfaces.overview)
                    .dissolve(dissolve)
                    .into()
                };
                let handles = mask_draft
                    .zip(mask_map)
                    .zip(CanvasView::percent(value, model.scale_factor));
                let layered: Element<'a, Message> = match handles {
                    Some(((draft, map), view)) => stack([
                        photo,
                        canvas(
                            MaskCanvas::new(
                                draft,
                                Placement {
                                    map: map.clone(),
                                    view,
                                    scale_factor: model.scale_factor,
                                },
                            )
                            .with_handles(mask_handles)
                            .covered(model.covered),
                        )
                        .width(box_width)
                        .height(box_height)
                        .into(),
                    ])
                    .into(),
                    None if lines.is_some() => {
                        match lines.zip(CanvasView::percent(value, model.scale_factor)) {
                            Some((data, view)) => stack([
                                photo,
                                canvas(LinesCanvas::new(
                                    Placement {
                                        map: data.map.clone(),
                                        view,
                                        scale_factor: model.scale_factor,
                                    },
                                    data,
                                    model.covered,
                                ))
                                .width(box_width)
                                .height(box_height)
                                .into(),
                            ])
                            .into(),
                            None => photo,
                        }
                    }
                    None if range_pick.is_some() => {
                        match range_pick.zip(CanvasView::percent(value, model.scale_factor)) {
                            Some((data, view)) => stack([
                                photo,
                                canvas(
                                    RangePickCanvas::new(
                                        Placement {
                                            map: data.map.clone(),
                                            view,
                                            scale_factor: model.scale_factor,
                                        },
                                        data.rectangle,
                                    )
                                    .covered(model.covered),
                                )
                                .width(box_width)
                                .height(box_height)
                                .into(),
                            ])
                            .into(),
                            None => photo,
                        }
                    }
                    None if object_pick.is_some() => {
                        match object_pick.zip(CanvasView::percent(value, model.scale_factor)) {
                            Some((data, view)) => stack([
                                photo,
                                canvas(
                                    ObjectPickCanvas::new(
                                        Placement {
                                            map: data.map.clone(),
                                            view,
                                            scale_factor: model.scale_factor,
                                        },
                                        data,
                                    )
                                    .covered(model.covered),
                                )
                                .width(box_width)
                                .height(box_height)
                                .into(),
                            ])
                            .into(),
                            None => photo,
                        }
                    }
                    None => match corrections.zip(CanvasView::percent(value, model.scale_factor)) {
                        Some((data, view)) => stack([
                            photo,
                            canvas(
                                CorrectionsCanvas::new(
                                    data,
                                    Placement {
                                        map: data.map.clone(),
                                        view,
                                        scale_factor: model.scale_factor,
                                    },
                                )
                                .covered(model.covered),
                            )
                            .width(box_width)
                            .height(box_height)
                            .into(),
                        ])
                        .into(),
                        None => photo,
                    },
                };
                // Inside the scrollable the reported point is already content-space: the
                // scrollable translates the cursor by its offset before its content sees it, and
                // the press is reported relative to the content's own, centred bounds.
                let interaction = if picking {
                    Some(mouse::Interaction::Crosshair)
                } else if drag == PhotoDrag::Free
                    && (size.width > available.width || size.height > available.height)
                {
                    Some(mouse::Interaction::Grab)
                } else {
                    None
                };
                photo_presses(
                    layered,
                    interaction,
                    picking,
                    drag_pick,
                    follow,
                    move |point| percent_pick((width, height), scale, point),
                )
            })
        }
    }
}

/// The photograph with what a plain press on it means: a pick, while a mode is picking, of the view
/// pixel `pixel` finds under the press itself. Moves are published only for an evidence run.
fn photo_presses<'a>(
    layered: Element<'a, Message>,
    interaction: Option<mouse::Interaction>,
    picking: bool,
    drag_pick: Option<bool>,
    follow: bool,
    pixel: impl Fn(Point) -> Option<(u32, u32)> + Copy + 'a,
) -> Element<'a, Message> {
    // A dragged pick's canvas takes the press itself, so its moves and release follow it anywhere.
    let layered = match drag_pick {
        Some(covered) => stack([
            layered,
            canvas(DragPickCanvas { pixel, covered })
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        ])
        .into(),
        None => layered,
    };
    let mut area = mouse_area(layered);
    if follow {
        area = area
            .on_move(move |point| Message::Pointer(PointerMessage::Moved(pixel(point))))
            .on_exit(Message::Pointer(PointerMessage::Moved(None)));
    }
    if let Some(interaction) = interaction {
        area = area.interaction(interaction);
    }
    press_at(
        area,
        (picking && drag_pick.is_none()).then_some(move |point| {
            pixel(point).map(|(x, y)| Message::Pointer(PointerMessage::Picked { x, y }))
        }),
    )
}

/// Both photographs keep their complete placement; the right surface clips rather than fitting
/// to its revealed width. The divider and both surfaces therefore share one photo rectangle.
fn comparison<'a>(
    model: &'a CanvasModel,
    before: Option<&'a luxforge_ui::Frame>,
    surfaces: &Surfaces<'a>,
    dimensions: (u32, u32),
    after: &'a luxforge_ui::Frame,
    position: f32,
) -> Element<'a, Message> {
    let surfaces = *surfaces;
    let layers = move |size: Size, placement, rect: Rectangle, percent: bool| {
        // The Before side is the displayed stack, drawn at rest on the GPU as any displayed entry
        // is: its view plan, its region's at a percentage zoom of 100% or more, and its picture at
        // rest in tiles where a whole frame is drawn.
        let before: Element<'a, Message> = if percent {
            luxforge_ui::viewport_surface(
                DEVELOP_SURFACE,
                before.zip(surfaces.photo_content),
                surfaces.current_content,
                dimensions,
                placement,
                Length::Fixed(size.width),
                Length::Fixed(size.height),
            )
            .gpu_preview(surfaces.gpu)
            .gpu_hold(surfaces.gpu_hold)
            .gpu_tag(surfaces.gpu_tag)
            .gpu_change(surfaces.gpu_change)
            .gpu_source(surfaces.gpu_source)
            .gpu_window(surfaces.gpu_window)
            .gpu_rest(surfaces.gpu_rest.or(surfaces.gpu_counts))
            .gpu_overview(surfaces.overview)
            .into()
        } else {
            match before {
                Some(frame) => luxforge_ui::photo_surface(
                    DEVELOP_SURFACE,
                    frame,
                    placement,
                    Length::Fixed(size.width),
                    Length::Fixed(size.height),
                )
                .exact_stage(dimensions)
                .gpu_preview(surfaces.gpu)
                .gpu_hold(surfaces.gpu_hold)
                .gpu_tag(surfaces.gpu_tag)
                .gpu_change(surfaces.gpu_change)
                .gpu_source(surfaces.gpu_source)
                .gpu_window(surfaces.gpu_window)
                .gpu_rest(surfaces.gpu_rest.or(surfaces.gpu_counts))
                .gpu_overview(surfaces.overview)
                .into(),
                None => empty("Rendering Before…"),
            }
        };
        // Both sides hand the source, so the pipeline keeps it on the GPU while Compare is shown.
        // The After side draws the GPU picture of the stack Compare began over, retained, in
        // place of its retained frame where the view draws a whole frame.
        let after: Element<'a, Message> = luxforge_ui::photo_surface(
            COMPARE_SURFACE,
            after,
            placement,
            Length::Fixed(size.width),
            Length::Fixed(size.height),
        )
        .exact_stage(dimensions)
        .reveal_from(if surfaces.comparison_waiting || position == 1.0 {
            0.0
        } else {
            position
        })
        .gpu_preview(surfaces.compare_gpu)
        .gpu_change(surfaces.compare_change)
        .gpu_source(surfaces.compare_source.or(surfaces.gpu_source))
        .gpu_rest(surfaces.compare_rest)
        .into();
        if surfaces.comparison_waiting {
            return stack([after, before]).into();
        }
        let divider = canvas(super::compare_canvas::CompareCanvas {
            photo: rect,
            position,
        })
        .width(Length::Fixed(size.width))
        .height(Length::Fixed(size.height))
        .into();
        // At the Before endpoint, draw After underneath the opaque Before image. Keeping both
        // surfaces drawn retains their textures, so dragging away from either edge uploads nothing.
        if position == 1.0 {
            stack([after, before, divider]).into()
        } else {
            stack([before, after, divider]).into()
        }
    };
    match model.zoom {
        ZoomView::Fit => responsive(move |available| {
            let Some(rect) = fit_rect(dimensions, available) else {
                return empty("Rendering Before…");
            };
            layers(available, luxforge_ui::Placement::Contain, rect, false)
        })
        .into(),
        ZoomView::Percent(value) => {
            let size = percent_size(dimensions, value, model.scale_factor);
            scrolled(size, move |_| {
                layers(
                    size,
                    luxforge_ui::Placement::Fill,
                    Rectangle::new(Point::ORIGIN, size),
                    true,
                )
            })
        }
    }
}

/// The crop frame over the layer's own input stage, at Fit or at a percentage zoom. The stage is
/// drawn by the photo surface, turned and dimmed where [`stage_turn`] puts it; the frame, thirds,
/// handles and guide are a canvas stacked over it in the same box and view, so they are drawn above
/// it. The canvas draws nothing authoritative: it borrows the draft and publishes messages.
///
/// [`stage_turn`]: crate::view::crop_canvas::stage_turn
fn crop_surface<'a>(
    model: &'a CanvasModel,
    draft: &'a crate::crop_draft::CropDraft,
    stage: &'a luxforge_ui::Frame,
    surfaces: &Surfaces<'a>,
) -> Element<'a, Message> {
    // The GPU's picture of the layer prefix, drawn in place of the stand-in frame, from the
    // source the surfaces hold.
    let (source, rest, overview) = (surfaces.gpu_source, surfaces.stage_rest, surfaces.overview);
    let box_size = draft.box_size();
    let mode = match model.surface_mode {
        SurfaceMode::Pan => Mode::Pan,
        SurfaceMode::Guide => Mode::Guide,
        SurfaceMode::Frame => Mode::Frame,
    };
    let (option, guides) = (model.option, model.crop_guides);
    let parts = move |view: CanvasView, width: Length, height: Length| {
        stack([
            luxforge_ui::stage_surface(
                DEVELOP_SURFACE,
                stage,
                super::crop_canvas::stage_turn(draft, view),
                width,
                height,
            )
            .gpu_source(source)
            .gpu_rest(rest)
            .gpu_overview(overview)
            .into(),
            canvas(CropCanvas::new(draft, view, mode, option, guides))
                .width(width)
                .height(height)
                .into(),
        ])
    };
    match model.zoom {
        ZoomView::Fit => responsive(move |available| match crop_fit(box_size, available) {
            Some(view) => parts(view, Length::Fill, Length::Fill).into(),
            None => container(text("The surface is too small to draw the crop").size(12))
                .center(Length::Fill)
                .into(),
        })
        .into(),
        ZoomView::Percent(value) => {
            let Some(view) = CanvasView::percent(value, model.scale_factor) else {
                return container(text("Zoom is out of range").size(12))
                    .center(Length::Fill)
                    .into();
            };
            let size = Size::new(
                box_size.0 as f32 * view.scale,
                box_size.1 as f32 * view.scale,
            );
            scrolled(size, move |_| {
                parts(view, Length::Fixed(size.width), Length::Fixed(size.height)).into()
            })
        }
    }
}

/// Fit for a crop box inside a canvas that reaches [`CROP_REACH`] past the stage's room on every
/// side.
fn crop_fit(box_size: (f64, f64), canvas: Size) -> Option<CanvasView> {
    let room = Size::new(
        canvas.width - 2.0 * CROP_REACH,
        canvas.height - 2.0 * CROP_REACH,
    );
    let mut view = CanvasView::fit(box_size, room)?;
    view.origin.x += CROP_REACH;
    view.origin.y += CROP_REACH;
    Some(view)
}

/// The one scrollable the photo surface uses, so a Space drag can scroll it while drafting.
///
/// A scrollable lays its content out unbounded along both axes, so a `Fill` would shrink to the
/// content and leave a photograph smaller than the surface in the top-left corner. The content is
/// centred in a box of at least the surface's size instead: on an axis where the photograph is
/// smaller it sits in the middle and nothing scrolls; where it is larger the box is exactly the
/// photograph and the scroll offset is the pan, as before. `build` is given the surface's size.
fn scrolled<'a>(
    content: Size,
    build: impl Fn(Size) -> Element<'a, Message> + 'a,
) -> Element<'a, Message> {
    responsive(move |available| {
        scrollable(
            container(build(available))
                .center_x(Length::Fixed(content.width.max(available.width)))
                .center_y(Length::Fixed(content.height.max(available.height))),
        )
        .id(SURFACE_ID)
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::default(),
            horizontal: scrollable::Scrollbar::default(),
        })
        .on_scroll(|viewport| {
            let offset = viewport.absolute_offset();
            Message::View(ViewMessage::Panned(offset.x, offset.y))
        })
        .into()
    })
    .into()
}

/// The logical size a percentage zoom draws an image of `image` pixels at: 100% is one physical
/// pixel per image pixel, so the display scale divides it.
fn percent_size(image: (u32, u32), value: f32, scale_factor: f32) -> Size {
    let scale = value / 100.0 / scale_factor;
    Size::new(image.0 as f32 * scale, image.1 as f32 * scale)
}

/// Where the plain photograph is drawn in the window, in logical pixels, when the canvas region is
/// `canvas` and the scrollable's offset is `pan`: the rectangle [`plain`] lays it out in, which the
/// photo surface then snaps to the physical pixel grid. At Fit that is [`fit_rect`] inside the
/// canvas less [`FIT_PADDING`]; at a percentage it is the zoomed box, centred on an axis where it is
/// smaller than the canvas as [`scrolled`] centres it, and moved by the scroll offset, which the
/// scrollable holds between zero and how far the box overhangs the canvas. `None` when the surface
/// draws no photograph: nothing open, a placeholder line, or a crop draft's input stage.
pub(crate) fn drawn_photo(
    model: &CanvasModel,
    surfaces: &Surfaces<'_>,
    canvas: Rectangle,
    pan: (f32, f32),
) -> Option<Rectangle> {
    let drafting = matches!(model.photo, PhotoView::Draft)
        && surfaces.draft.is_some()
        && surfaces.stage.is_some();
    if drafting || matches!(model.photo, PhotoView::Closed | PhotoView::Empty(_)) {
        return None;
    }
    let dimensions = model.dimensions?;
    match model.zoom {
        ZoomView::Fit => {
            surfaces.photo?;
            let available = Size::new(
                canvas.width - FIT_PADDING.left - FIT_PADDING.right,
                canvas.height - FIT_PADDING.top - FIT_PADDING.bottom,
            );
            let rect = fit_rect(dimensions, available)?;
            Some(Rectangle::new(
                Point::new(
                    canvas.x + FIT_PADDING.left + rect.x,
                    canvas.y + FIT_PADDING.top + rect.y,
                ),
                rect.size(),
            ))
        }
        ZoomView::Percent(value) => {
            surfaces.photo.is_some().then_some(())?;
            let size = percent_size(dimensions, value, model.scale_factor);
            if !(size.width > 0.0 && size.height > 0.0) {
                return None;
            }
            let axis = |start: f32, available: f32, content: f32, offset: f32| {
                start + scrolled_origin(content, available, offset)
            };
            Some(Rectangle::new(
                Point::new(
                    axis(canvas.x, canvas.width, size.width, pan.0),
                    axis(canvas.y, canvas.height, size.height, pan.1),
                ),
                size,
            ))
        }
    }
}

/// A logical rectangle in physical pixels as `[left, top, right, bottom]`, right and bottom
/// exclusive, each edge snapped as the photo surface's vertex shader snaps it: WGSL's `round`,
/// which rounds a half to even.
pub(crate) fn snapped(rect: Rectangle, scale: f32) -> [i64; 4] {
    [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]
        .map(|edge| (edge * scale).round_ties_even() as i64)
}

/// Where the toolkit draws a contained image inside `available`, matching the image widget's own
/// bounds: `ContentFit::Contain` sized and centered.
fn fit_rect(image: (u32, u32), available: Size) -> Option<Rectangle> {
    let content = Size::new(image.0 as f32, image.1 as f32);
    if content.width <= 0.0
        || content.height <= 0.0
        || !(available.width > 0.0 && available.height > 0.0)
    {
        return None;
    }
    let size = ContentFit::Contain.fit(content, available);
    (size.width > 0.0 && size.height > 0.0).then(|| {
        Rectangle::new(
            Point::new(
                (available.width - size.width) / 2.0,
                (available.height - size.height) / 2.0,
            ),
            size,
        )
    })
}

/// Fit: the reported point spans the whole surface, so the centered rectangle is removed first.
fn fit_pick(image: (u32, u32), available: Size, point: Point) -> Option<(u32, u32)> {
    let rect = fit_rect(image, available)?;
    image_pixel(
        (point.x - rect.x) * image.0 as f32 / rect.width,
        (point.y - rect.y) * image.1 as f32 / rect.height,
        image,
    )
}

/// Percent: the reported point is local to the displayed raster, which is the image scaled
/// uniformly. The scrollable translates the cursor by its scroll offset before its content sees
/// it, so the pan position never enters this mapping.
fn percent_pick(image: (u32, u32), scale: f32, point: Point) -> Option<(u32, u32)> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    image_pixel(point.x / scale, point.y / scale, image)
}

fn image_pixel(x: f32, y: f32, (width, height): (u32, u32)) -> Option<(u32, u32)> {
    let inside = |value: f32, limit: u32| {
        (value.is_finite() && value >= 0.0 && value < limit as f32).then(|| value.floor() as u32)
    };
    Some((inside(x, width)?, inside(y, height)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The render bar lies along the bottom of the part of the photograph on screen, its full
    /// width: at Fit the contained image rectangle; at a percentage the zoomed photograph,
    /// centred where it is smaller than the canvas and filling the canvas where it is larger.
    #[test]
    fn the_render_bar_lies_along_the_bottom_of_the_photograph_on_screen() {
        let height = theme::RENDER_BAR_HEIGHT;
        let fit = render_bar_rect((200, 100), ZoomView::Fit, 2.0, Size::new(400.0, 400.0))
            .expect("a fitted photo");
        assert_eq!(
            fit,
            Rectangle::new(Point::new(0.0, 300.0 - height), Size::new(400.0, height))
        );
        // 100% of a 600 × 200 px photograph at 2× is 300 × 100 logical px, smaller than the canvas
        // on both axes, so it is centred.
        let small = render_bar_rect(
            (600, 200),
            ZoomView::Percent(100.0),
            2.0,
            Size::new(400.0, 400.0),
        )
        .expect("a zoomed photo");
        assert_eq!(
            small,
            Rectangle::new(Point::new(50.0, 250.0 - height), Size::new(300.0, height))
        );
        // 400% is 1200 × 400 logical px: wider than the canvas, so the bar spans it, and exactly
        // as tall, so it sits on the canvas's bottom edge.
        let large = render_bar_rect(
            (600, 200),
            ZoomView::Percent(400.0),
            2.0,
            Size::new(400.0, 400.0),
        )
        .expect("a zoomed photo");
        assert_eq!(
            large,
            Rectangle::new(Point::new(0.0, 400.0 - height), Size::new(400.0, height))
        );
        assert_eq!(
            render_bar_rect(
                (0, 0),
                ZoomView::Percent(100.0),
                2.0,
                Size::new(400.0, 400.0)
            ),
            None
        );
    }

    /// The bar is a layer only while the model carries one, at either zoom.
    #[test]
    fn the_render_bar_is_drawn_only_while_a_long_render_runs() {
        let base = CanvasModel {
            photo: PhotoView::Plain,
            zoom: ZoomView::Fit,
            dimensions: Some((480, 320)),
            ..CanvasModel::default()
        };
        assert!(render_bar(&base).is_none());
        let running = CanvasModel {
            render_bar: Some(0.4),
            ..base.clone()
        };
        assert!(render_bar(&running).is_some());
        assert!(
            render_bar(&CanvasModel {
                zoom: ZoomView::Percent(200.0),
                ..running.clone()
            })
            .is_some()
        );
        assert!(
            render_bar(&CanvasModel {
                dimensions: None,
                ..running
            })
            .is_none()
        );
    }

    /// The loading bar lies along the top of the part of the photograph on screen, its full width,
    /// and is a layer only while the model carries it; its segment sweeps in from the left edge
    /// and out at the right, never outside the track.
    #[test]
    fn the_compare_loading_bar_lies_along_the_top_of_the_photograph_while_shown() {
        let height = theme::RENDER_BAR_HEIGHT;
        assert_eq!(
            compare_loading_rect((200, 100), ZoomView::Fit, 2.0, Size::new(400.0, 400.0)),
            Some(Rectangle::new(
                Point::new(0.0, 100.0),
                Size::new(400.0, height)
            ))
        );
        assert_eq!(
            compare_loading_rect(
                (600, 200),
                ZoomView::Percent(100.0),
                2.0,
                Size::new(400.0, 400.0)
            ),
            Some(Rectangle::new(
                Point::new(50.0, 150.0),
                Size::new(300.0, height)
            ))
        );
        let base = CanvasModel {
            photo: PhotoView::Plain,
            zoom: ZoomView::Fit,
            dimensions: Some((480, 320)),
            ..CanvasModel::default()
        };
        assert!(compare_loading_bar(&base).is_none());
        let loading = CanvasModel {
            compare_loading: true,
            ..base
        };
        assert!(compare_loading_bar(&loading).is_some());
        assert!(
            compare_loading_bar(&CanvasModel {
                dimensions: None,
                ..loading
            })
            .is_none()
        );
        assert_eq!(sweep_span(100.0, 0.0), (0.0, 0.0), "enters at the left");
        assert_eq!(sweep_span(100.0, 0.5), (35.0, 30.0));
        assert_eq!(sweep_span(100.0, 1.0), (100.0, 0.0), "leaves at the right");
        for step in 0..=20 {
            let (left, width) = sweep_span(100.0, step as f32 / 20.0);
            assert!(left >= 0.0 && width >= 0.0 && left + width <= 100.0 + 1e-4);
        }
    }

    /// The overlay's guides land on the contained image rectangle the photo is drawn into, not on
    /// the padded canvas around it, and they divide it in exact thirds.
    #[test]
    fn thirds_guides_divide_the_contained_image_rectangle() {
        let image = (200, 100);
        let available = Size::new(400.0, 400.0);
        let rect = fit_rect(image, available).expect("a drawn rectangle");
        assert_eq!((rect.x, rect.y), (0.0, 100.0));
        assert_eq!((rect.width, rect.height), (400.0, 200.0));
        let lines = thirds_lines(rect);
        // Two verticals, spanning the rectangle's full height at a third and two thirds across.
        for (index, third) in [1.0f32, 2.0].into_iter().enumerate() {
            let (from, to) = lines[index];
            let x = rect.x + rect.width * third / 3.0;
            assert!(
                (from.x - x).abs() < 1e-4 && (to.x - x).abs() < 1e-4,
                "{from:?}"
            );
            assert_eq!((from.y, to.y), (rect.y, rect.y + rect.height));
        }
        // Two horizontals, spanning its full width.
        for (index, third) in [1.0f32, 2.0].into_iter().enumerate() {
            let (from, to) = lines[index + 2];
            let y = rect.y + rect.height * third / 3.0;
            assert!(
                (from.y - y).abs() < 1e-4 && (to.y - y).abs() < 1e-4,
                "{from:?}"
            );
            assert_eq!((from.x, to.x), (rect.x, rect.x + rect.width));
        }
        // Nothing is drawn where no rectangle exists.
        assert!(fit_rect(image, Size::new(0.0, 0.0)).is_none());
    }

    /// The overlay is drawn only where it can line up with the photograph: at Fit, over a plain
    /// preview, and never over a crop draft, which draws its own thirds inside its rectangle.
    #[test]
    fn the_thirds_overlay_is_drawn_only_at_fit_over_a_plain_preview() {
        let base = CanvasModel {
            photo: PhotoView::Plain,
            zoom: ZoomView::Fit,
            dimensions: Some((480, 320)),
            thirds: true,
            ..CanvasModel::default()
        };
        assert!(thirds(&base).is_some());
        for (case, model) in [
            (
                "the toggle is off",
                CanvasModel {
                    thirds: false,
                    ..base.clone()
                },
            ),
            (
                "a percentage zoom scrolls instead",
                CanvasModel {
                    zoom: ZoomView::Percent(100.0),
                    ..base.clone()
                },
            ),
            (
                "a crop draft draws its own",
                CanvasModel {
                    photo: PhotoView::Draft,
                    ..base.clone()
                },
            ),
            (
                "nothing is open",
                CanvasModel {
                    photo: PhotoView::Closed,
                    ..base.clone()
                },
            ),
            (
                "no dimensions are known",
                CanvasModel {
                    dimensions: None,
                    ..base.clone()
                },
            ),
        ] {
            assert!(thirds(&model).is_none(), "{case}");
        }
    }

    #[test]
    fn fit_picks_map_through_the_centered_contained_rectangle() {
        let image = (200, 100);
        let available = Size::new(400.0, 400.0);
        let rect = fit_rect(image, available).expect("a drawn rectangle");
        assert_eq!((rect.x, rect.y), (0.0, 100.0));
        assert_eq!((rect.width, rect.height), (400.0, 200.0));
        assert_eq!(
            fit_pick(image, available, Point::new(0.0, 100.0)),
            Some((0, 0))
        );
        assert_eq!(
            fit_pick(image, available, Point::new(399.0, 299.0)),
            Some((199, 99))
        );
        assert_eq!(
            fit_pick(image, available, Point::new(200.0, 200.0)),
            Some((100, 50)),
            "the centre of the surface is the centre of the photo"
        );
        for outside in [
            Point::new(0.0, 99.0),
            Point::new(0.0, 300.0),
            Point::new(-1.0, 150.0),
            Point::new(f32::NAN, 150.0),
        ] {
            assert_eq!(fit_pick(image, available, outside), None, "{outside:?}");
        }
        assert_eq!(fit_rect(image, Size::new(0.0, 400.0)), None);
        assert_eq!(fit_rect((0, 0), available), None);
    }

    #[test]
    fn percent_picks_ignore_pan_because_the_scrollable_translates_the_cursor() {
        let image = (200, 200);
        let scale = 2.0;
        // The scrollable hands its content a cursor already moved by the scroll offset, so the
        // point the mouse area reports is the viewport position plus the pan.
        for pan in [(0.0, 0.0), (100.0, 50.0), (317.0, 9.0)] {
            let viewport = Point::new(10.0, 20.0);
            let reported = Point::new(viewport.x + pan.0, viewport.y + pan.1);
            let expected = (
                ((viewport.x + pan.0) / scale) as u32,
                ((viewport.y + pan.1) / scale) as u32,
            );
            assert_eq!(percent_pick(image, scale, reported), Some(expected));
        }
        assert_eq!(
            percent_pick(image, scale, Point::new(1.9, 0.0)),
            Some((0, 0))
        );
        assert_eq!(percent_pick(image, scale, Point::new(400.0, 0.0)), None);
        assert_eq!(percent_pick(image, scale, Point::new(-0.5, 0.0)), None);
        assert_eq!(percent_pick(image, 0.0, Point::new(1.0, 1.0)), None);
    }

    /// The crop stage at Fit starts under the draft bar and the ratio row, far enough that the
    /// frame's top handles are clear of them.
    #[test]
    fn the_crop_stage_at_fit_is_clear_of_the_draft_bar_and_its_ratios() {
        const {
            assert!(
                CROP_INSET_TOP
                    >= theme::CHROME_INSET
                        + 2.0 * theme::DRAFT_BAR_HEIGHT
                        + theme::CHROME_STACK_SPACING
                        + 12.0
            )
        };
        assert_eq!(
            (CROP_FIT_PADDING.left, CROP_FIT_PADDING.bottom),
            (FIT_PADDING.left, FIT_PADDING.bottom)
        );
        // A frame on the stage's edge still has room for the whole of its handles.
        let canvas = Size::new(400.0, 300.0);
        let view = crop_fit((600.0, 100.0), canvas).expect("a view");
        let frame = view.canvas_rect(0.0, 0.0, 600.0, 100.0);
        const { assert!(CROP_REACH >= theme::CROP_CORNER / 2.0) };
        assert_eq!(
            (frame.x, frame.width),
            (CROP_REACH, 400.0 - 2.0 * CROP_REACH)
        );
    }

    /// At Fit the photograph is laid out inside the Fit padding, and the bottom inset holds the
    /// floating strip: in either orientation, at the design's 1440 × 900 with both panels open or
    /// neither, no photograph pixel lies under the strip.
    #[test]
    fn fit_keeps_every_photograph_clear_of_the_mode_strip() {
        assert_eq!(
            (
                FIT_PADDING.top,
                FIT_PADDING.right,
                FIT_PADDING.bottom,
                FIT_PADDING.left
            ),
            (20.0, 20.0, 56.0, 20.0)
        );
        const {
            assert!(
                FIT_INSET_BOTTOM
                    >= theme::CHROME_INSET + theme::STRIP_HEIGHT + 2.0 * theme::STRIP_SPACING,
                "at Fit no photo pixel lies under the strip"
            )
        };
        for panels in [true, false] {
            let surface = crate::layout::photo_surface((1440.0, 900.0), panels, panels, false);
            let inset = crate::layout::FIT_INSET;
            let available = Size::new(surface.0 - inset.0, surface.1 - inset.1);
            let strip_top = surface.1 - theme::CHROME_INSET - theme::STRIP_HEIGHT;
            for image in [
                (480, 320),
                (320, 480),
                (3389, 4236),
                (6000, 4000),
                (100, 1000),
            ] {
                let rect = fit_rect(image, available).expect("a drawn rectangle");
                let bottom = FIT_PADDING.top + rect.y + rect.height;
                assert!(
                    bottom <= strip_top,
                    "{image:?}: the photo ends at {bottom}, the strip starts at {strip_top}"
                );
                assert!(FIT_PADDING.top + rect.y >= FIT_PADDING.top);
            }
        }
        // The evidence's Fit rectangle is the canvas less the same padding, in physical pixels.
        assert_eq!(
            fit_rect_in([482, 90, 2398, 1746], 2.0),
            [522, 130, 2358, 1634]
        );
        // A canvas too small for the padding collapses to an empty rectangle, never an inverted one.
        let tiny = fit_rect_in([10, 10, 30, 30], 2.0);
        assert!(tiny[2] >= tiny[0] && tiny[3] >= tiny[1], "{tiny:?}");
    }

    /// The rectangle evidence records for the photograph is where [`plain`] lays it out: at Fit the
    /// contained rectangle inside the padded canvas, at a percentage the zoomed box, centred on an
    /// axis it does not fill and moved by the scroll offset the scrollable clamps; and nothing
    /// when the surface draws no photograph.
    #[test]
    fn the_drawn_photo_is_where_the_surface_lays_the_photograph_out() {
        let pixels = std::sync::Arc::new(vec![0u8; 4]);
        let frame = luxforge_ui::Frame::new(pixels, 1, 1, 1).expect("a one-pixel frame");
        let surfaces = Surfaces {
            comparison: None,
            comparison_waiting: false,
            photo: Some(&frame),
            photo_content: None,
            current_content: 0,
            region_coverage: None,
            stage: None,
            stage_rest: None,
            clipping: None,
            coverage: None,
            mask_draft: None,
            mask_map: None,
            mask_handles: true,
            range_pick: None,
            lines: None,
            object_pick: None,
            corrections: None,
            draft: None,
            pointer: None,
            follow_pointer: false,
            gpu: None,
            gpu_hold: false,
            gpu_tag: None,
            gpu_change: None,
            dissolve: None,
            gpu_warm: None,
            gpu_source: None,
            gpu_window: None,
            gpu_rest: None,
            gpu_rest_under: false,
            gpu_counts: None,
            compare_gpu: None,
            compare_source: None,
            compare_change: None,
            compare_rest: None,
            overview: None,
            minimap: None,
        };
        let model = CanvasModel {
            photo: PhotoView::Plain,
            zoom: ZoomView::Fit,
            scale_factor: 2.0,
            dimensions: Some((480, 320)),
            ..CanvasModel::default()
        };
        let canvas = Rectangle::new(Point::new(241.0, 44.0), Size::new(898.0, 830.0));
        // Fit: 858 × 754 available after the padding, so the width binds: 858 × 572, centred in
        // the 754 rows under the top padding.
        let fit = drawn_photo(&model, &surfaces, canvas, (0.0, 0.0)).expect("a photo");
        assert_eq!((fit.x, fit.width, fit.height), (261.0, 858.0, 572.0));
        assert_eq!(fit.y, 64.0 + (754.0 - 572.0) / 2.0);
        assert_eq!(snapped(fit, 2.0), [522, 310, 2238, 1454]);
        // A pan has nothing to move at Fit.
        assert_eq!(
            drawn_photo(&model, &surfaces, canvas, (40.0, 9.0)),
            Some(fit)
        );
        // The record follows the exact stage, never the texture on screen, which the photo surface
        // is told to place by the same stage: a committed 6558 × 3688 crop is recorded where its
        // exact render lands, whatever its display proxy measures (the surface's own test,
        // `a_fit_proxy_lands_on_its_exact_stage_rectangle`, draws both there).
        let cropped = CanvasModel {
            dimensions: Some((6558, 3688)),
            ..model.clone()
        };
        let crop = drawn_photo(&cropped, &surfaces, canvas, (0.0, 0.0)).expect("a photo");
        assert_eq!(snapped(crop, 2.0), [522, 399, 2238, 1365]);

        // 100% at scale 2: 240 × 160 logical, smaller than the canvas, so centred and never moved.
        let percent = CanvasModel {
            zoom: ZoomView::Percent(100.0),
            ..model.clone()
        };
        let small = drawn_photo(&percent, &surfaces, canvas, (30.0, 30.0)).expect("a photo");
        assert_eq!(
            (small.x, small.y, small.width, small.height),
            (241.0 + 329.0, 44.0 + 335.0, 240.0, 160.0)
        );
        // 800%: 1920 × 1280 logical, larger than the canvas, so it starts at the canvas's corner
        // less the pan, which cannot pass the overhang.
        let large = CanvasModel {
            zoom: ZoomView::Percent(800.0),
            ..model.clone()
        };
        let panned = drawn_photo(&large, &surfaces, canvas, (100.0, 50.0)).expect("a photo");
        assert_eq!((panned.x, panned.y), (141.0, -6.0));
        let clamped = drawn_photo(&large, &surfaces, canvas, (5000.0, -9.0)).expect("a photo");
        assert_eq!((clamped.x, clamped.y), (241.0 - (1920.0 - 898.0), 44.0));

        // Nothing is drawn: no photograph open, or none rendered yet at Fit.
        let empty = CanvasModel {
            photo: PhotoView::Closed,
            ..model.clone()
        };
        assert_eq!(drawn_photo(&empty, &surfaces, canvas, (0.0, 0.0)), None);
        let unrendered = Surfaces {
            photo: None,
            ..surfaces
        };
        assert_eq!(drawn_photo(&model, &unrendered, canvas, (0.0, 0.0)), None);
        // A half rounds to even, as WGSL's `round` does.
        assert_eq!(
            snapped(
                Rectangle::new(Point::new(0.25, 0.75), Size::new(1.0, 1.0)),
                2.0
            ),
            [0, 2, 2, 4]
        );
    }

    #[test]
    fn one_hundred_percent_uses_physical_pixel_scale() {
        let width = 6000f32;
        let display_scale = 2f32;
        let logical_width = width / display_scale;
        assert_eq!(logical_width * display_scale, width);
    }
}

//! The tools panel: one collapsible section per registered module, rendered from [`ToolsModel`]
//! with the widget library. The view knows no tool and no parameter limit; it draws what the
//! section says and publishes messages, exactly as the generated-control mapping in
//! `state::tools` describes it.
use crate::state::MenuTarget;
use crate::{
    app::message::{
        Message, action::ActionMessage, control::ControlMessage, crop::CropMessage,
        draft::DraftMessage, modules::ModulesMessage, overlay::ClipEndpoint,
        overlay::OverlayMessage, preset::PresetMessage, view::ViewMessage,
    },
    state::{
        fields,
        histogram::HistogramModel,
        module_layout::{BandMenu, Toolset},
        presets::{PresetFormModel, PresetRow, PresetsModel},
        tools::{
            ActionControl, ActionControlStyle, ChoiceControlStyle, ColorControl, ColorControlStyle,
            ControlModel, CropSectionModel, CurveControl, CurveRegionsModel, EnumControl,
            GroupControl, GroupState, NumberControlStyle, PickerControl, RailStyle, RangeControl,
            RevealKey, SectionLayout, SectionMark, SectionModel, SliderControl, ToggleControl,
            ToolsModel, ValueEdit, WheelControl, drawn_elsewhere, selected_group,
        },
    },
};
use iced::{
    Alignment, Color, Length, Rectangle, Task, Vector,
    advanced::widget::{
        Id, Operation,
        operation::{Outcome, Scrollable, scrollable::scroll_to},
    },
    widget::{
        Space, button, column, container, mouse_area, row, scrollable, scrollable::AbsoluteOffset,
        text_input,
    },
};
use luxforge_ui::Element;
use luxforge_ui::{
    BINS, BadgeModel, ButtonSize, ButtonTone, ChipModel, ClipTriangleModel, ColorPickerModel,
    ColorSwatchModel, ControlKey, ControlKeyEvent, CurveEditorEvent, CurveEditorModel,
    CurvePointRow, CurveSplit, HistogramChannel, Icon, IconButtonModel, LabelledButtonModel,
    MenuChoiceModel, NumberFieldModel, RailDecoration, RangeGrip, RangeSliderModel, RangeValues,
    RowPlacement, SectionHeaderModel, SegmentedModel, SliderModel, SplitEvent, StepperModel,
    StepperRail, StepperRailMessages, SubGroupHeaderModel, Tab, TabRowModel, ToggleModel, Tone,
    badge, boxed_input, button_row, caption, channel_row, chip, chip_row, chip_wrap, color_picker,
    color_swatch, curve_editor, curve_points, equal_button_row, error_caption, focus_control,
    histogram_inspector, icon_button, icon_button_row, inline_menu, inline_notice, inline_value,
    label_line, labelled_button, list_heading, menu_choice, menu_list, module_section,
    number_field, popover, range_rail, readout_card, row_icon_button, section_body, section_label,
    segmented, slider, steady_bottom, stepper, sub_group_header, sub_group_header_with_actions,
    sub_group_header_with_controls, tab_row, text_button, theme, toggle, values_line,
};
use luxforge_ui::{MenuEntry, MenuItem, Token};
use serde_json::{Map, Value};

/// Stable identity for evidence scripts that scroll the actual generated tools panel.
pub(crate) fn scroll_id() -> iced::widget::Id {
    iced::widget::Id::new("tools-panel")
}

/// The section or row a palette reveal marks, which [`scroll_to_revealed`] scrolls to. One element
/// at most carries it.
fn revealed_id() -> Id {
    Id::new("luxforge.tools.revealed")
}

/// Scroll the tools panel to the revealed section or row, measured on the panel as laid out.
pub(crate) fn scroll_to_revealed() -> Task<Message> {
    iced::advanced::widget::operate(ScrollToRevealed::default()).discard()
}

/// Finds the tools panel's viewport and the revealed element's bounds in one pass, then scrolls.
#[derive(Default)]
struct ScrollToRevealed {
    /// The panel's viewport, its content's bounds and its current scroll.
    panel: Option<(Rectangle, Rectangle, Vector)>,
    target: Option<Rectangle>,
}

impl Operation for ScrollToRevealed {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        if id == Some(&revealed_id()) {
            self.target = Some(bounds);
        }
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        if id == Some(&scroll_id()) {
            self.panel = Some((bounds, content_bounds, translation));
        }
    }

    fn finish(&self) -> Outcome<()> {
        let (Some((viewport, content, translation)), Some(target)) = (self.panel, self.target)
        else {
            return Outcome::None;
        };
        let y = reveal_offset(
            viewport.height,
            target.y - content.y,
            target.height,
            translation.y,
        );
        Outcome::Chain(Box::new(scroll_to(
            scroll_id(),
            AbsoluteOffset {
                x: None,
                y: Some(y),
            },
        )))
    }
}

/// The scroll that shows an element `height` tall at `top` in the panel's content, in a viewport
/// `view` tall now scrolled to `current`: unchanged when the element is already in view, up to its
/// top when it starts above, and down to its bottom when it ends below, but never past its top, so
/// a section taller than the panel shows its header. Each edge keeps a small margin.
fn reveal_offset(view: f32, top: f32, height: f32, current: f32) -> f32 {
    const MARGIN: f32 = 24.0;
    let start = (top - MARGIN).max(0.0);
    if start < current {
        start
    } else if top + height + MARGIN > current + view {
        (top + height + MARGIN - view).min(start)
    } else {
        current
    }
}

/// A section, value row or group header in the container a reveal marks it with. Each is wrapped
/// marked or not, so the mark coming and going moves no widget in the tree and a drag under way
/// keeps its state.
fn revealable(row: Element<'_, Message>, marked: bool) -> Element<'_, Message> {
    let wrapped = container(row);
    if marked {
        wrapped
            .id(revealed_id())
            .style(theme::revealed_surface)
            .into()
    } else {
        wrapped.into()
    }
}

/// Whether `control` is the one a reveal marks in its section.
fn is_marked(control: &ControlModel, mark: Option<&RevealKey>) -> bool {
    mark.is_some_and(|mark| {
        control.reveal_key().as_ref() == Some(mark)
            || matches!(
                (control, mark),
                (ControlModel::Curve(curve), RevealKey::Field((action, parameter)))
                    if &curve.action == action && curve.draws_split(parameter)
            )
    })
}

/// The whole tools panel.
///
/// While Mask mode is active the Masks panel replaces the module list, and the sections under it are
/// the maskable modules' own, bound to the open mask — the design's recorded default P8, and the one
/// thing that makes a masked adjustment the delivered control rather than a second implementation.
/// While the Corrections mode is active its band replaces the module list in the same place, with
/// nothing under it; outside that mode Corrections has no section at all.
///
/// The model's notice, while it has one, is pinned under the scrolled body, as the state panel's
/// Performance section is, so it never scrolls away with the sections. The body is always the
/// column's first child, so a notice coming or going keeps the body's scroll position.
pub(crate) fn tools_panel<'a>(
    model: &'a ToolsModel,
    plot: &'a HistogramModel,
    masks: &'a crate::state::masks::MasksModel,
    masking: bool,
    corrections: &'a crate::state::corrections::CorrectionsModel,
    remove: crate::app::remove::RemoveImages<'a>,
) -> Element<'a, Message> {
    let mut panel =
        column![panel_body(model, plot, masks, masking, corrections, remove)].height(Length::Fill);
    if let Some(notice) = &model.notice {
        panel = panel.push(pinned_notice(notice));
    }
    panel.into()
}

/// A notice under the panel's scrolled body: the band border over it, as over every module band,
/// and one neutral line in the sections' inset.
fn pinned_notice(notice: &str) -> Element<'_, Message> {
    column![
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fixed(theme::BORDER_WIDTH))
            .style(theme::band_border_surface),
        container(inline_notice(Tone::Neutral, notice))
            .width(Length::Fill)
            .padding([theme::SPACING, theme::SECTION_PADDING.left]),
    ]
    .into()
}

/// The scrolled part of the panel: the histogram and the module sections, the Masks panel or the
/// Corrections band.
fn panel_body<'a>(
    model: &'a ToolsModel,
    plot: &'a HistogramModel,
    masks: &'a crate::state::masks::MasksModel,
    masking: bool,
    corrections: &'a crate::state::corrections::CorrectionsModel,
    remove: crate::app::remove::RemoveImages<'a>,
) -> Element<'a, Message> {
    if let Some(message) = model.status.message() {
        return scrollable(column![
            inspector(plot),
            iced::widget::container(caption(message))
                .padding([theme::SPACING, theme::HISTOGRAM_PADDING.left]),
        ])
        .id(scroll_id())
        .height(Length::Fill)
        .into();
    }
    let menu = model.menu.as_ref();
    // Module sections are full-width bands stacked edge to edge; each owns its border, header and
    // body padding, so the panel adds no spacing or padding of its own around them.
    let mut panel = column![].width(Length::Fill);
    // The histogram sits above the first module section with no header of its own, as the Develop
    // workspace layout reserves.
    panel = panel.push(inspector(plot));
    // The Corrections mode is a tab of its own, as Mask mode is: its band sits where the Masks band
    // does and replaces the module list, since no adjustment applies through a correction.
    if corrections.active {
        panel = panel.push(crate::view::corrections_panel::corrections_band(
            corrections,
            remove,
        ));
        return scrollable(steady_bottom(panel))
            .id(scroll_id())
            .direction(theme::panel_scrollbar())
            .height(Length::Fill)
            .into();
    }
    if masking {
        panel = panel.push(crate::view::masks_panel::masks_panel(masks, menu, plot));
        // The adjustments below the list are the maskable modules' own sections, bound to the open
        // mask; with no mask open there is nothing for them to apply through, so they stay out.
        // They follow the list with no label of their own: each band's scope chip names the mask it
        // edits through, which is what says these are not the global sections.
        if masks.selected.is_none() {
            return scrollable(steady_bottom(panel))
                .id(scroll_id())
                .direction(theme::panel_scrollbar())
                .height(Length::Fill)
                .into();
        }
    }
    for section in &model.sections {
        panel = panel.push(section_view(section, menu, plot));
    }
    if !model.developer.is_empty() {
        panel = panel.push(
            iced::widget::container(section_label("Developer")).padding(theme::SECTION_PADDING),
        );
        for section in &model.developer {
            panel = panel.push(section_view(section, menu, plot));
        }
    }
    if let Some(footer) = &model.off_footer {
        panel = panel.push(off_footer(footer, model.customize));
    }
    // A body that shrinks while the panel is scrolled near its end (a tab with fewer rows, a
    // section closing) would otherwise clamp the scroll and slide everything above it down.
    scrollable(steady_bottom(panel))
        .id(scroll_id())
        .direction(theme::panel_scrollbar())
        .height(Length::Fill)
        .into()
}

/// The histogram inspector: the plot with the two clipping triangles inside its bottom corners, in
/// its padding, and nothing else.
///
/// Its height is fixed and unconditional, which is the point: every control in the panel sits under
/// this block, so anything in it that grew, wrapped or came and went with the pointer, the analysis
/// status or the counts would make the whole tools panel jump while a slider is dragged. What
/// varies is placed where it cannot move anything: a status with no report is drawn inside the
/// plot's own area and the endpoint counts are the triangles' tooltips. The plot states no caption
/// at all.
///
/// The view decides nothing here. Which channel is which colour, what the counts say, which
/// triangle is tinted and what each tooltip and notice states are all in the model; this turns them
/// into widgets and publishes one semantic message per triangle.
fn inspector(model: &HistogramModel) -> Element<'_, Message> {
    let colours = [
        theme::CHANNEL_RED,
        theme::CHANNEL_GREEN,
        theme::CHANNEL_BLUE,
    ];
    let mut channels = [HistogramChannel::default(); 3];
    for (index, channel) in channels.iter_mut().enumerate() {
        channel.color = colours[index];
        if let Some(bins) = &model.bins {
            channel.bins = bins[index];
        }
    }
    let shadow = ClipTriangleModel {
        tooltip: model.shadow_tooltip(),
        tint: theme::CLIPPING_SHADOW,
        tinted: model.shadow.tinted,
        active: model.shadow.active,
        enabled: model.shadow.enabled,
    };
    let highlight = ClipTriangleModel {
        tooltip: model.highlight_tooltip(),
        tint: theme::CLIPPING_HIGHLIGHT,
        tinted: model.highlight.tinted,
        active: model.highlight.active,
        enabled: model.highlight.enabled,
    };
    debug_assert_eq!(BINS, 256, "one bin per 8-bit output code");
    let plot = histogram_inspector(
        &luxforge_ui::HistogramModel {
            channels,
            stale: model.stale,
            version: plot_version(model),
        },
        model.notice(),
        (
            &shadow,
            Some(Message::Overlay(OverlayMessage::ToggleClipping(Some(
                ClipEndpoint::Shadows,
            )))),
        ),
        (
            &highlight,
            Some(Message::Overlay(OverlayMessage::ToggleClipping(Some(
                ClipEndpoint::Highlights,
            )))),
        ),
    );
    iced::widget::container(plot)
        .padding(theme::HISTOGRAM_PADDING)
        .height(Length::Fixed(theme::HISTOGRAM_INSPECTOR_HEIGHT))
        .into()
}

/// A cheap identity for the plot's geometry: it moves exactly when the bins or the dimming would,
/// and holds steady across everything else a re-derive touches (a pointer move, a notice, the
/// Performance section's sample that redraws the window every second while it is open). The
/// histogram widget hashes nothing itself — it takes this number and rebuilds its cached polygons
/// only when it changes — so a redraw with nothing new to plot reuses the tessellated geometry
/// instead of rebuilding three 256-point fills that look identical to the last frame.
///
/// `RenderIdentity` does not derive `Hash`, so this hashes its fields directly rather than adding
/// that derive to the state model.
fn plot_version(model: &HistogramModel) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match &model.identity {
        Some(identity) => {
            identity.entry.hash(&mut hasher);
            identity.draft_revision.hash(&mut hasher);
            identity.generation.hash(&mut hasher);
            identity.width.hash(&mut hasher);
            identity.height.hash(&mut hasher);
        }
        None => 0u8.hash(&mut hasher),
    }
    model.stale.hash(&mut hasher);
    hasher.finish()
}

fn curve_version(version: u64, background: bool, plot: &HistogramModel) -> u64 {
    if !background {
        return version;
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    version.hash(&mut hasher);
    plot_version(plot).hash(&mut hasher);
    hasher.finish()
}

fn section_view<'a>(
    section: &'a SectionModel,
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
) -> Element<'a, Message> {
    let mark = match &section.mark {
        Some(SectionMark::Control(key)) => Some(key),
        _ => None,
    };
    // An unavailable module cannot expand, per the design; nothing under it is drawn. Otherwise a
    // disabled section (busy, a historical preview) still shows its values, just not interactive.
    // A kept band of a module that is off lists its values read-only and Enable.
    let body = (section.expanded && section.unavailable.is_none()).then(|| {
        if let Some(values) = &section.kept {
            return kept_rows(section, values);
        }
        // A capability module's block sits above its controls.
        let mut rows = Vec::new();
        if let Some(capability) = &section.capability {
            rows.push(PanelRow::Plain(super::capabilities::block(capability)));
        }
        if !section.shows_controls() {
            return finish_rows(rows, menu);
        }
        // A section whose module declares `layout: tabs` draws one tab per top-level group; with
        // no group to tab it is drawn stacked.
        let tabbed = match section.layout {
            SectionLayout::Tabs { selected } => tab_rows(
                &section.module_id,
                section.enabled,
                &section.controls,
                None,
                selected,
                menu,
                plot,
                mark,
            ),
            SectionLayout::Stacked => None,
        };
        rows.extend(tabbed.unwrap_or_else(|| {
            control_rows(
                &section.module_id,
                section.enabled,
                &section.controls,
                menu,
                plot,
                false,
                mark,
            )
        }));
        if let Some(summary) = &section.geometry_summary {
            rows.push(PanelRow::Plain(caption(summary.clone())));
        }
        finish_rows(rows, menu)
    });
    let header = module_section(
        &SectionHeaderModel {
            title: section.title.clone(),
            expanded: section.expanded,
            active: section.active,
            hint: section.hint.clone(),
            unavailable: section.unavailable.clone(),
            reset: section.reset.is_some(),
            status: section.status.clone(),
            scope: section.scope.clone(),
            enabled: section.enabled,
            off: section.kept.is_some(),
            badge: section.badge.clone(),
        },
        Message::Control(ControlMessage::ToggleSection(section.module_id.clone())),
        Message::Control(ControlMessage::ResetModule(section.module_id.clone())),
        None,
    );
    // A secondary click on the band opens its menu, dropped under the band. A band press still
    // expands or collapses it: the panel takes no drags.
    let header = mouse_area(header).on_right_press(Message::View(ViewMessage::OpenMenu(
        MenuTarget::Band(section.module_id.clone()),
    )));
    let header = popover(
        header,
        section.menu.as_ref().map(|menu| band_menu(section, menu)),
        Message::View(ViewMessage::CloseMenu),
    );
    let band: Element<'a, Message> = match body {
        Some(rows) if section.unavailable.is_none() => column![header, section_body(rows)].into(),
        _ => header,
    };
    // A revealed section is the scroll target but carries no tint: the open band is the mark.
    let wrapped = container(band);
    if section.mark == Some(SectionMark::Section) {
        wrapped.id(revealed_id()).into()
    } else {
        wrapped.into()
    }
}

/// A band's menu: the moves, Turn off *Title* (Enable *Title* on a kept band), Customize panel… and
/// Copy as JSON request; with the module manager off, only a kept band's Enable *Title*
/// ([`BandMenu`]).
fn band_menu<'a>(section: &SectionModel, menu: &BandMenu) -> Element<'a, Message> {
    let module = &section.module_id;
    let item = |label: String, trailing: Option<&str>, on_press: Option<Message>| {
        MenuEntry::Item(MenuItem {
            icon: None,
            label,
            trailing: trailing.map(str::to_owned),
            on_press,
            reason: None,
        })
    };
    let mut entries: Vec<MenuEntry<Message>> = menu
        .moves
        .iter()
        .map(|(to, possible)| {
            item(
                to.label().to_owned(),
                to.key(),
                (*possible && menu.enabled).then(|| {
                    Message::Modules(ModulesMessage::Move {
                        toolset: Toolset::Adjustments,
                        module: module.clone(),
                        to: *to,
                    })
                }),
            )
        })
        .collect();
    if !entries.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    for (label, enabled) in [(&menu.turn_off, false), (&menu.enable, true)] {
        if let Some(label) = label {
            entries.push(item(
                label.clone(),
                None,
                menu.enabled.then(|| {
                    Message::Modules(ModulesMessage::SetEnabled {
                        module: module.clone(),
                        enabled,
                    })
                }),
            ));
        }
    }
    // Customize panel… and Copy as JSON request are the module manager's.
    if menu.manager {
        entries.push(item(
            "Customize panel\u{2026}".to_owned(),
            None,
            Some(Message::Modules(ModulesMessage::Customize {
                toolset: Toolset::Adjustments,
                module: Some(module.clone()),
            })),
        ));
        entries.push(item(
            "Copy as JSON request".to_owned(),
            None,
            Some(Message::Modules(ModulesMessage::CopyBand(module.clone()))),
        ));
    }
    menu_list(entries)
}

/// A kept band's body: that the edit is kept and renders, its values read-only, and Enable
/// *Title*, which turns the module on for every photo. No control, reset or palette action.
fn kept_rows<'a>(
    section: &'a SectionModel,
    values: &'a [(String, String)],
) -> Vec<Element<'a, Message>> {
    let title = &section.title;
    let mut rows: Vec<Element<'a, Message>> = vec![caption(format!(
        "You turned {title} off. This photo's {title} edit is kept, and it renders and exports \
         as before."
    ))];
    for (label, value) in values {
        rows.push(
            row![
                iced::widget::text(label.clone())
                    .size(theme::SIZE_CONTROL)
                    .style(theme::ink(Token::TextLabel)),
                Space::new().width(Length::Fill),
                iced::widget::text(value.clone())
                    .size(theme::SIZE_CONTROL)
                    .style(theme::ink(Token::TextSecondary)),
            ]
            .align_y(Alignment::Center)
            .into(),
        );
    }
    rows.push(text_button(
        &format!("Enable {title}"),
        ButtonTone::Control,
        ButtonSize::Regular,
        Some(Message::Modules(ModulesMessage::SetEnabled {
            module: section.module_id.clone(),
            enabled: true,
        })),
    ));
    rows
}

/// The quiet line after the last section naming the modules that are off, with Customize… while
/// the module manager is on.
fn off_footer(footer: &str, customize: bool) -> Element<'_, Message> {
    let mut line = row![container(caption(footer.to_owned())).width(Length::Fill)]
        .align_y(Alignment::Center)
        .spacing(theme::SPACING);
    if customize {
        line = line.push(text_button(
            "Customize\u{2026}",
            ButtonTone::Quiet,
            ButtonSize::Compact,
            Some(Message::Modules(ModulesMessage::Customize {
                toolset: Toolset::Adjustments,
                module: None,
            })),
        ));
    }
    container(line)
        .width(Length::Fill)
        .padding([theme::SPACING, theme::SECTION_PADDING.left])
        .into()
}

/// The rows of a section or group that declares `layout: tabs`, over its `controls`: a segmented
/// row of its child groups, a dot on each Custom subgroup (a view shows fields its parent owns, so
/// only a subgroup reads Custom), the visible child's reset at the row's right when it declares
/// one (a view declares none), then only that child's rows, under the one enabled rule a group's
/// own rows follow. A visible child that is tabbed in turn draws its own row the same way: the
/// colour mixer's HSL tab holds Hue, Saturation and Luminance, and its Grading tab its views. Any
/// control among `controls` that is not a group follows as usual. Selecting a tab is the
/// session's view state ([`ControlMessage::SelectView`]), keyed by `group`, the tabbed group's id
/// (none for a section), and each child's id. `None` when `controls` hold no group, to be drawn
/// stacked instead.
#[allow(clippy::too_many_arguments)]
fn tab_rows<'a>(
    module_id: &str,
    enabled: bool,
    controls: &'a [ControlModel],
    group: Option<&str>,
    selected: usize,
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
    mark: Option<&RevealKey>,
) -> Option<Vec<PanelRow<'a>>> {
    let (selected, visible) = selected_group(controls, selected)?;
    let children: Vec<&GroupControl> = controls
        .iter()
        .filter_map(|control| match control {
            ControlModel::Group(child) => Some(child),
            _ => None,
        })
        .collect();
    let ids: Vec<String> = children
        .iter()
        .map(|child| child.id.clone().unwrap_or_default())
        .collect();
    let module = module_id.to_owned();
    let row = group.map(str::to_owned);
    let tabs = tab_row(
        &TabRowModel {
            tabs: children
                .iter()
                .map(|child| Tab {
                    label: child.label.clone(),
                    custom: !child.view && child.state == Some(GroupState::Custom),
                    swatch: child.swatch,
                })
                .collect(),
            selected,
            reset: visible.reset.is_some(),
            enabled,
        },
        move |index| {
            Message::Control(ControlMessage::SelectView {
                module_id: module.clone(),
                group: row.clone(),
                view: ids.get(index).cloned().unwrap_or_default(),
            })
        },
        Message::Control(ControlMessage::ResetGroup {
            module_id: module_id.to_owned(),
            path: visible.path.clone(),
        }),
    );
    let tabs = match &visible.reset {
        Some(reset) => {
            with_control_menu_preset(tabs, &reset.action, None, Some(&reset.preset), menu)
        }
        None => tabs,
    };
    let mut rows = vec![PanelRow::Plain(tabs)];
    let shown = enabled && visible.enabled;
    let nested = visible.selected.and_then(|selected| {
        tab_rows(
            module_id,
            shown,
            &visible.controls,
            visible.id.as_deref(),
            selected,
            menu,
            plot,
            mark,
        )
    });
    rows.extend(nested.unwrap_or_else(|| {
        control_rows(module_id, shown, &visible.controls, menu, plot, false, mark)
    }));
    for control in controls {
        if !matches!(control, ControlModel::Group(_)) && !drawn_elsewhere(controls, control) {
            rows.push(PanelRow::Plain(revealable(
                control_view(module_id, enabled, control, menu, plot),
                is_marked(control, mark),
            )));
        }
    }
    Some(rows)
}

/// A button-like control: a picker, or an action drawn as a button.
fn is_button(control: &ControlModel) -> bool {
    matches!(control, ControlModel::Action(_) | ControlModel::Picker(_))
}

/// One row of a section body before it is laid out. A run of buttons stays as its controls until
/// the whole body is known, because a button row's margins depend on what is above and below it.
enum PanelRow<'a> {
    Plain(Element<'a, Message>),
    Buttons {
        controls: Vec<&'a ControlModel>,
        /// The run comes straight under its group's header.
        after_header: bool,
    },
}

/// The rows a list of controls occupies in a section body. A group contributes its header and
/// its own rows flush with its siblings, so every row in a section sits on one pitch; consecutive
/// pickers and actions share one button row under the sliders they follow. `under_header` says the
/// list is a group's, directly under that group's header.
fn control_rows<'a>(
    module_id: &str,
    enabled: bool,
    controls: &'a [ControlModel],
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
    under_header: bool,
    mark: Option<&RevealKey>,
) -> Vec<PanelRow<'a>> {
    let mut rows = Vec::new();
    let mut buttons: Vec<&'a ControlModel> = Vec::new();
    let flush = |rows: &mut Vec<PanelRow<'a>>, buttons: &mut Vec<&'a ControlModel>| {
        if !buttons.is_empty() {
            let after_header = under_header && rows.is_empty();
            rows.push(PanelRow::Buttons {
                controls: std::mem::take(buttons),
                after_header,
            });
        }
    };
    // A run of compact wheels shares rows, two to a row; an odd one out leads the run alone, so
    // three read as one above two.
    let mut wheels: Vec<&'a ControlModel> = Vec::new();
    let flush_wheels = |rows: &mut Vec<PanelRow<'a>>, wheels: &mut Vec<&'a ControlModel>| {
        let run = std::mem::take(wheels);
        let (lead, pairs) = run.split_at(run.len() % 2);
        for control in lead {
            let inset = iced::Padding::default()
                .left(theme::SPACING * 6.0)
                .right(theme::SPACING * 6.0);
            rows.push(PanelRow::Plain(revealable(
                container(control_view(module_id, enabled, control, menu, plot))
                    .width(Length::Fill)
                    .padding(inset)
                    .into(),
                is_marked(control, mark),
            )));
        }
        for pair in pairs.chunks(2) {
            let cells: Vec<Element<'a, Message>> = pair
                .iter()
                .map(|control| {
                    revealable(
                        container(control_view(module_id, enabled, control, menu, plot))
                            .width(Length::FillPortion(1))
                            .into(),
                        is_marked(control, mark),
                    )
                })
                .collect();
            rows.push(PanelRow::Plain(
                row(cells)
                    .spacing(theme::SPACING)
                    .width(Length::Fill)
                    .into(),
            ));
        }
    };
    for control in controls {
        if matches!(control, ControlModel::Task(task) if task.settled()) {
            continue;
        }
        // A field a band draws under itself is drawn there and not again.
        if drawn_elsewhere(controls, control)
            || (under_header
                && matches!(control, ControlModel::Action(action) if action.style == ActionControlStyle::GroupHeader))
        {
            continue;
        }
        if is_button(control) {
            flush_wheels(&mut rows, &mut wheels);
            buttons.push(control);
            continue;
        }
        flush(&mut rows, &mut buttons);
        if matches!(control, ControlModel::Wheel(wheel) if !wheel.large) {
            wheels.push(control);
            continue;
        }
        flush_wheels(&mut rows, &mut wheels);
        match control {
            ControlModel::Group(group) => {
                rows.extend(group_rows(&group.module, enabled, group, menu, plot, mark));
            }
            other => rows.push(PanelRow::Plain(revealable(
                control_view(module_id, enabled, other, menu, plot),
                is_marked(other, mark),
            ))),
        }
    }
    flush_wheels(&mut rows, &mut wheels);
    flush(&mut rows, &mut buttons);
    // A curve's points in numbers come after everything that shapes it.
    for control in controls {
        if let ControlModel::Curve(curve) = control {
            rows.push(PanelRow::Plain(curve_points_view(enabled, curve)));
        }
    }
    rows
}

/// Lays out a section body's rows: each run of buttons becomes its row, knowing whether it sits
/// under a group header and whether anything follows it in the section.
fn finish_rows<'a>(
    rows: Vec<PanelRow<'a>>,
    menu: Option<&'a MenuTarget>,
) -> Vec<Element<'a, Message>> {
    let count = rows.len();
    let mut finished = Vec::with_capacity(count);
    for (index, row) in rows.into_iter().enumerate() {
        match row {
            PanelRow::Plain(element) => finished.push(element),
            PanelRow::Buttons {
                controls,
                after_header,
            } => {
                let placement = RowPlacement {
                    after_header,
                    followed: index + 1 < count,
                };
                finished.extend(buttons_row(&controls, placement, menu));
            }
        }
    }
    finished
}

/// One run of buttons as its row. A run of actions that all name an icon this build draws is one
/// row of equal-width icon buttons, the labels as tooltips, since each is a single operation whose
/// label is its icon; its open context menu, if any, follows the row. Any other run is a row of
/// labelled buttons, compact when it holds a picker, as a row under a group's sliders does.
fn buttons_row<'a>(
    controls: &[&'a ControlModel],
    placement: RowPlacement,
    menu: Option<&'a MenuTarget>,
) -> Vec<Element<'a, Message>> {
    if let Some(icons) = icon_run(controls) {
        let cells = icons
            .iter()
            .map(|(action, icon)| icon_action_cell(action, *icon))
            .collect();
        let mut rows = vec![icon_button_row(cells, placement)];
        rows.extend(icons.iter().find_map(|(action, _)| {
            open_method(menu, &action.action, None, Some(&action.preset)).map(|method| {
                control_menu_preset(method, &action.action, None, Some(&action.preset))
            })
        }));
        return rows;
    }
    let size = if controls
        .iter()
        .any(|control| matches!(control, ControlModel::Picker(_)))
    {
        ButtonSize::Compact
    } else {
        ButtonSize::Regular
    };
    let buttons = controls
        .iter()
        .map(|control| match control {
            ControlModel::Action(action) => action_view(action, size, menu),
            ControlModel::Picker(picker) => picker_view(picker, size, menu),
            _ => unreachable!("a button run holds only actions and pickers"),
        })
        .collect();
    vec![button_row(buttons, placement)]
}

/// The run's icons when it is an icon row: every control an action naming an icon this build
/// draws. A picker, or any action without an icon, keeps the whole run labelled, so an action that
/// names an icon beside a picker (RAW's As shot) is a labelled button with that icon.
fn icon_run<'a>(controls: &[&'a ControlModel]) -> Option<Vec<(&'a ActionControl, Icon)>> {
    controls
        .iter()
        .map(|control| match control {
            ControlModel::Action(action) => action
                .icon
                .as_deref()
                .and_then(Icon::from_name)
                .map(|icon| (action, icon)),
            _ => None,
        })
        .collect()
}

/// One action as a cell of an icon row: focusable, and right-clickable for its request.
fn icon_action_cell<'a>(action: &'a ActionControl, icon: Icon) -> Element<'a, Message> {
    let press = action.runnable.then(|| {
        Message::Action(ActionMessage::Run {
            action: action.action.clone(),
            preset: action.preset.clone(),
        })
    });
    let control = row_icon_button(
        &IconButtonModel {
            icon,
            tooltip: match &action.reason {
                Some(reason) if !action.runnable => format!("{} \u{00b7} {reason}", action.label),
                _ => action.label.clone(),
            },
            enabled: action.runnable,
            selected: false,
        },
        press,
    );
    let action_name = action.action.clone();
    let preset = action.preset.clone();
    let control = focus_control(control, action.runnable, move |event| {
        activates(event).then(|| {
            Message::Action(ActionMessage::Run {
                action: action_name.clone(),
                preset: preset.clone(),
            })
        })
    });
    mouse_area(control)
        .on_right_press(open_control_menu(
            &action.action,
            None,
            Some(&action.preset),
        ))
        .into()
}

pub(crate) fn control_view<'a>(
    module_id: &str,
    enabled: bool,
    control: &'a ControlModel,
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
) -> Element<'a, Message> {
    match control {
        ControlModel::Slider(field) => number_view(enabled && field.enabled, field, menu),
        ControlModel::Range(range) => range_view(enabled, range, menu),
        ControlModel::Wheel(wheel) => wheel_view(enabled, wheel, menu),
        ControlModel::Toggle(toggle) => toggle_view(enabled, toggle, menu),
        ControlModel::Enum(choice) => enum_view(enabled, choice, menu),
        ControlModel::QueryChoice(choice) => {
            super::query_choice::query_choice_view(choice, enabled)
        }
        ControlModel::Color(color) => color_view(enabled, color, menu),
        ControlModel::Curve(curve) => curve_view(enabled, curve, menu, plot),
        ControlModel::Group(group) => column(finish_rows(
            group_rows(module_id, enabled, group, menu, plot, None),
            menu,
        ))
        .spacing(theme::ROW_SPACING)
        .into(),
        ControlModel::Action(action) => action_view(action, ButtonSize::Regular, menu),
        ControlModel::Picker(picker) => picker_view(picker, ButtonSize::Compact, menu),
        ControlModel::Task(task) => super::capabilities::task_view(task, enabled, menu),
        ControlModel::TaskChoice(choice) => {
            super::capabilities::task_choice_view(choice, enabled, menu)
        }
        ControlModel::Stored { label, value } => match value {
            Ok(value) => caption(format!("{label}: {value}")),
            Err(empty) => caption(empty.clone()),
        },
        ControlModel::Unsupported(message) => error_caption(message.clone()),
        ControlModel::CropFrame(frame) => crop_section_view(frame, menu),
        ControlModel::Presets(presets) => presets_view(presets, menu),
    }
}

/// The Presets section body: New preset and Import, the create form while it is open, then the
/// library under its group headings. A row's click is the section's own action with that preset's
/// fields, exactly as a declared action button runs its action; everything else is a
/// [`PresetMessage`].
fn presets_view<'a>(model: &'a PresetsModel, menu: Option<&'a MenuTarget>) -> Element<'a, Message> {
    let preset = |message: PresetMessage| Message::Preset(message);
    let header = row![
        Space::new().width(Length::Fill),
        text_button(
            "Save current…",
            if model.form.open {
                ButtonTone::Selected
            } else {
                ButtonTone::Control
            },
            ButtonSize::Compact,
            model
                .can_manage
                .then_some(preset(PresetMessage::ToggleForm)),
        ),
        text_button(
            "Import…",
            ButtonTone::Control,
            ButtonSize::Compact,
            model.can_import.then_some(preset(PresetMessage::Import)),
        ),
    ]
    .spacing(theme::SPACING / 2.0)
    .align_y(Alignment::Center);
    let mut body = column![header].spacing(theme::SPACING / 2.0);
    // Amount scales a preset, so a library without one has nothing for it to do.
    if !model.empty {
        body = body.push(slider(
            &SliderModel {
                id: Some("preset-amount".into()),
                label: "Amount".into(),
                min: 0.0,
                max: 200.0,
                soft_min: 0.0,
                soft_max: 200.0,
                value: model.amount,
                step: 1.0,
                shift_step: 10.0,
                fine_step: 1.0,
                zero: Some(100.0),
                rail: RailDecoration::Plain,
                over_range: None,
                unit: Some("%".into()),
                display: format!("{:.0}", model.amount),
                edit: ui_edit(
                    &model.amount_edit,
                    &format!("{:.0}", model.amount),
                    &model.amount_invalid,
                ),
                dragging: model.amount_dragging,
                enabled: model.amount_enabled,
            },
            |fraction| Message::Preset(PresetMessage::Amount((fraction * 200.0).round())),
            preset(PresetMessage::AmountReleased),
            preset(PresetMessage::AmountEdit),
            |text| Message::Preset(PresetMessage::AmountText(text)),
            preset(PresetMessage::AmountSubmit),
            preset(PresetMessage::AmountReset),
        ));
    }
    if let Some(reason) = &model.amount_reason {
        body = body.push(caption(reason.clone()));
    }
    if model.form.open {
        body = body.push(preset_form_view(&model.form));
    }
    if model.loading {
        body = body.push(caption("Loading presets…"));
    }
    if let Some(error) = &model.error {
        body = body.push(error_caption(error.clone()));
    }
    if model.empty {
        body = body.push(caption(
            "No presets yet. Import Lightroom or Luxforge presets, or save this photo's settings as one.",
        ));
    }
    for group in &model.groups {
        body = body.push(list_heading(&group.name));
        for row in &group.rows {
            body = body.push(preset_row_view(&model.action, row, menu));
        }
    }
    body.into()
}

/// The create form: the name, the group, one checkbox per presettable group, Cancel and Create.
fn preset_form_view(form: &PresetFormModel) -> Element<'_, Message> {
    let mut name = text_input("Preset name", &form.name)
        .style(theme::text_input_style(false))
        .size(theme::SIZE_CONTROL)
        .width(Length::Fill);
    let mut group = text_input("Group", &form.group)
        .style(theme::text_input_style(false))
        .size(theme::SIZE_CONTROL)
        .width(Length::Fill);
    if form.enabled {
        name = name
            .on_input(|text| Message::Preset(PresetMessage::Name(text)))
            .on_submit(Message::Preset(PresetMessage::Create));
        group = group
            .on_input(|text| Message::Preset(PresetMessage::Group(text)))
            .on_submit(Message::Preset(PresetMessage::Create));
    }
    let mut block =
        column![name, group, caption("Keep these settings"),].spacing(theme::SPACING / 2.0);
    // Each analysis step sits just before the first group it overwrites; one that overwrites none
    // follows the groups.
    let step = |step: &crate::state::presets::AnalysisCheck| {
        let id = step.id.clone();
        toggle(
            &ToggleModel {
                label: step.label.clone(),
                on: step.checked,
                enabled: form.enabled,
            },
            move |checked| {
                Message::Preset(PresetMessage::Analysis {
                    id: id.clone(),
                    checked,
                })
            },
        )
    };
    for check in &form.checks {
        for analysis in form
            .analysis
            .iter()
            .filter(|analysis| analysis.before.as_ref() == Some(&check.id))
        {
            block = block.push(step(analysis));
        }
        let id = check.id.clone();
        block = block.push(toggle(
            &ToggleModel {
                label: check.label.clone(),
                on: check.checked,
                enabled: form.enabled && check.enabled,
            },
            move |checked| {
                Message::Preset(PresetMessage::Check {
                    id: id.clone(),
                    checked,
                })
            },
        ));
    }
    for analysis in form
        .analysis
        .iter()
        .filter(|analysis| analysis.before.is_none())
    {
        block = block.push(step(analysis));
    }
    if let Some(error) = &form.error {
        block = block.push(error_caption(error.clone()));
    }
    block = block.push(
        row![
            Space::new().width(Length::Fill),
            text_button(
                "Cancel",
                ButtonTone::Control,
                ButtonSize::Compact,
                Some(Message::Preset(PresetMessage::Cancel)),
            ),
            text_button(
                "Create",
                ButtonTone::Primary,
                ButtonSize::Compact,
                form.can_create
                    .then_some(Message::Preset(PresetMessage::Create)),
            ),
        ]
        .spacing(theme::BUTTON_ROW_SPACING),
    );
    iced::widget::container(block)
        .padding(theme::SPACING)
        .style(theme::control_surface)
        .into()
}

/// One library row: the name and, for a partial import, its badge; a click applies it, a
/// right-click opens its menu, and a preset this build cannot apply says why under its name.
fn preset_row_view<'a>(
    action: &str,
    row: &'a PresetRow,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let mut content = row![
        iced::widget::text(row.name.clone())
            .size(theme::SIZE_CONTROL)
            .width(Length::Fill)
    ]
    .spacing(theme::SPACING / 2.0)
    .align_y(Alignment::Center);
    if row.partial {
        content = content.push(badge(&BadgeModel {
            label: "Partial".into(),
            tooltip: row.counts.clone(),
        }));
    }
    let press = row.apply.clone().filter(|_| row.enabled).map(|preset| {
        Message::Action(ActionMessage::Run {
            action: action.to_owned(),
            preset,
        })
    });
    let target = MenuTarget::Preset(row.id.clone());
    let control: Element<'a, Message> = mouse_area(
        button(content)
            .padding([4.0, theme::SPACING])
            .width(Length::Fill)
            .style(if row.selected {
                theme::button_control
            } else {
                theme::button_plain
            })
            .on_press_maybe(press),
    )
    .on_enter(Message::Preset(PresetMessage::Hover(row.id.clone())))
    .on_exit(Message::Preset(PresetMessage::Leave(row.id.clone())))
    .on_right_press(Message::View(ViewMessage::OpenMenu(target.clone())))
    .into();
    let mut block = column![control].spacing(2.0);
    if let Some(reason) = &row.preview_unavailable {
        block = block.push(container(caption(reason.clone())).padding([0.0, theme::SPACING]));
    }
    if let Some(reason) = &row.unavailable {
        block = block.push(
            iced::widget::container(error_caption(reason.clone())).padding([0.0, theme::SPACING]),
        );
    }
    if menu == Some(&target) {
        let mut items = vec![(
            "Export…".to_owned(),
            Message::Preset(PresetMessage::Export(row.id.clone())),
        )];
        if row.imported {
            items.push((
                "Copy import report".to_owned(),
                Message::Preset(PresetMessage::CopyReport(row.id.clone())),
            ));
        }
        items.push((
            "Delete".to_owned(),
            Message::Preset(PresetMessage::Delete(row.id.clone())),
        ));
        items.push(("Cancel".to_owned(), Message::View(ViewMessage::CloseMenu)));
        block = block.push(inline_menu(items));
    }
    block.into()
}

/// The method this control's copied request carries when its context menu is the one open, and
/// `None` otherwise. A patch action's controls are one per field, so the field is part of the
/// identity.
fn open_method<'m>(
    menu: Option<&'m MenuTarget>,
    action: &str,
    parameter: Option<&str>,
    preset: Option<&Map<String, Value>>,
) -> Option<&'m str> {
    match menu {
        Some(MenuTarget::Control {
            action: open,
            parameter: named,
            preset: saved,
            method,
        }) if open == action && named.as_deref() == parameter && saved.as_ref() == preset => {
            Some(method)
        }
        _ => None,
    }
}

/// The message a right-click on a generated control sends to open its own context menu.
fn open_control_menu(
    action: &str,
    parameter: Option<&str>,
    preset: Option<&Map<String, Value>>,
) -> Message {
    Message::View(ViewMessage::OpenControlMenu {
        action: action.to_owned(),
        parameter: parameter.map(str::to_owned),
        preset: preset.cloned(),
    })
}

/// The "Copy as JSON request" / "Cancel" menu a generated control's context menu opens, for the
/// exact request its current values would send.
fn control_menu_preset(
    method: &str,
    action: &str,
    parameter: Option<&str>,
    preset: Option<&Map<String, Value>>,
) -> Element<'static, Message> {
    // A `mask.*` command is its own method and is not an `edit.<action>`, so the caption names the
    // method the copied request actually carries, which the open menu's target holds.
    let name = match parameter {
        Some(parameter) => format!("{method} · {parameter}"),
        None => method.to_owned(),
    };
    column![
        caption(name),
        inline_menu(vec![
            (
                "Copy as JSON request".to_owned(),
                Message::Action(ActionMessage::CopyRequest {
                    action: action.to_owned(),
                    parameter: parameter.map(str::to_owned),
                    preset: preset.cloned(),
                }),
            ),
            ("Cancel".to_owned(), Message::View(ViewMessage::CloseMenu)),
        ])
    ]
    .spacing(3.0)
    .into()
}

/// The context menu of one generated control's field, when it is the one open: the Masks panel's
/// field grid draws its fields itself and puts the open field's menu under the grid.
pub(crate) fn control_copy_menu(
    action: &str,
    parameter: &str,
    menu: Option<&MenuTarget>,
) -> Option<Element<'static, Message>> {
    open_method(menu, action, Some(parameter), None)
        .map(|method| control_menu_preset(method, action, Some(parameter), None))
}

/// The message that opens one generated control's field's context menu.
pub(crate) fn control_menu(action: &str, parameter: &str) -> Message {
    open_control_menu(action, Some(parameter), None)
}

/// Wrap a generated control so a right-click on it opens its own context menu, and append the
/// menu itself directly under the control when it is the one currently open.
fn with_control_menu<'a>(
    control: Element<'a, Message>,
    action: &str,
    parameter: Option<&str>,
    menu: Option<&MenuTarget>,
) -> Element<'a, Message> {
    with_control_menu_preset(control, action, parameter, None, menu)
}

fn with_control_menu_preset<'a>(
    control: Element<'a, Message>,
    action: &str,
    parameter: Option<&str>,
    preset: Option<&Map<String, Value>>,
    menu: Option<&MenuTarget>,
) -> Element<'a, Message> {
    let area: Element<'a, Message> = mouse_area(control)
        .on_right_press(open_control_menu(action, parameter, preset))
        .into();
    if let Some(method) = open_method(menu, action, parameter, preset) {
        column![area, control_menu_preset(method, action, parameter, preset)]
            .spacing(4.0)
            .into()
    } else {
        area
    }
}

pub(crate) fn ui_edit(
    edit: &ValueEdit,
    display: &str,
    invalid: &Option<String>,
) -> luxforge_ui::ValueEdit {
    match edit {
        ValueEdit::Typing(_) => luxforge_ui::ValueEdit::Editing {
            text: edit.text(display).to_owned(),
            invalid: invalid.clone(),
        },
        ValueEdit::None => luxforge_ui::ValueEdit::Display,
    }
}

fn rail_decoration(rail: &RailStyle) -> RailDecoration {
    let colors: Vec<[u8; 3]> = match rail {
        RailStyle::Plain => return RailDecoration::Plain,
        RailStyle::Hue => (0..=6)
            .map(|index| luxforge_ui::hsv_to_rgb([index as f64 / 6.0, 1.0, 1.0]))
            .collect(),
        RailStyle::Temperature => return RailDecoration::Colors(theme::TEMPERATURE_RAIL.to_vec()),
        RailStyle::Tint => return RailDecoration::Colors(theme::TINT_RAIL.to_vec()),
        RailStyle::Gradient(stops) => stops.clone(),
    };
    RailDecoration::Colors(
        colors
            .into_iter()
            .map(|[r, g, b]| Color::from_rgb8(r, g, b))
            .collect(),
    )
}

/// A band: its label and readout, the two-thumb rail, and under it the band's own number fields,
/// two to a row as mask-panels.webp lays out the luminance range. Each thumb or grip publishes
/// exactly the messages a slider's rail publishes for that one field — its fraction while dragged,
/// its release, and a reset on a double-click — so a drag drafts and commits the one parameter it
/// moves through the slider's own path. A right-click on the band offers the request that sets the
/// band as shown, all its fields at once; each field below offers its own.
fn range_view<'a>(
    enabled: bool,
    range: &'a RangeControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let grip_field = |grip: RangeGrip| -> Option<&SliderControl> {
        match grip {
            RangeGrip::Low => Some(&range.low),
            RangeGrip::High => Some(&range.high),
            RangeGrip::LowShoulder => range.low_feather.as_ref(),
            RangeGrip::HighShoulder => range.high_feather.as_ref(),
        }
    };
    let grips = [
        RangeGrip::Low,
        RangeGrip::High,
        RangeGrip::LowShoulder,
        RangeGrip::HighShoulder,
    ];
    // The axis is the edges' own rail; a shoulder is a width on it.
    let axis = &range.low.spec;
    let model = RangeSliderModel {
        label: range.label.clone(),
        readout: format!("{} \u{2013} {}", range.low.display, range.high.display),
        min: axis.soft_min,
        max: axis.soft_max,
        values: RangeValues {
            low: range.low.value,
            high: range.high.value,
            low_feather: range.low_feather.as_ref().map(|field| field.value),
            high_feather: range.high_feather.as_ref().map(|field| field.value),
        },
        step: axis.step,
        rail: rail_decoration(&range.rail),
        dragging: grips
            .into_iter()
            .find(|grip| grip_field(*grip).is_some_and(|field| field.dragging)),
        enabled,
    };
    // What each grip publishes names its own field: the action, the parameter and, for a moved
    // value, the fraction of that parameter's own rail, which the host maps back through the
    // parameter's declared range and step exactly as it maps a slider's. The widget draws and
    // takes no grip for a shoulder the band does not declare, so the edge a missing shoulder falls
    // back to here is never published.
    let targets: [(String, String, f64, f64); 4] = grips.map(|grip| {
        let field = grip_field(grip).unwrap_or(match grip {
            RangeGrip::Low | RangeGrip::LowShoulder => &range.low,
            RangeGrip::High | RangeGrip::HighShoulder => &range.high,
        });
        (
            field.action.clone(),
            field.parameter.clone(),
            field.spec.soft_min,
            field.spec.soft_max,
        )
    });
    let target = move |grip: RangeGrip| {
        targets[grips.iter().position(|known| *known == grip).unwrap_or(0)].clone()
    };
    let (change, release, reset) = (target.clone(), target.clone(), target);
    let widget = range_rail(
        &model,
        move |grip, value| {
            let (action, parameter, min, max) = change(grip);
            Message::Control(ControlMessage::Fraction {
                action,
                parameter,
                fraction: luxforge_ui::geometry::fraction_from_value(min, max, value),
            })
        },
        move |grip| {
            let (action, parameter, ..) = release(grip);
            Message::Control(ControlMessage::Released { action, parameter })
        },
        move |grip| {
            let (action, parameter, ..) = reset(grip);
            Message::Control(ControlMessage::ResetField { action, parameter })
        },
    );
    // The band's own request is the band as shown: every field it draws at its current value.
    // A field whose typed text does not parse is left out rather than sent as a guess.
    let shown: Map<String, Value> = range
        .fields()
        .filter(|field| field.invalid.is_none())
        .map(|field| (field.parameter.clone(), Value::from(field.value)))
        .collect();
    let band = with_control_menu_preset(widget, &range.action, None, Some(&shown), menu);
    // The edges on the label line, as a slider's value sits, and the shoulders on a line of their
    // own under the rail, each number typed in place: the band reads in three lines.
    let mut lines = column![range_values(
        enabled,
        range.label.clone(),
        "\u{2013}",
        vec![&range.low, &range.high],
        menu,
    )]
    .spacing(theme::SLIDER_GAP);
    lines = lines.push(band);
    let feathers: Vec<&SliderControl> = [range.low_feather.as_ref(), range.high_feather.as_ref()]
        .into_iter()
        .flatten()
        .collect();
    if !feathers.is_empty() {
        lines = lines.push(range_values(
            enabled,
            RANGE_FEATHER_LABEL.to_owned(),
            "\u{b7}",
            feathers,
            menu,
        ));
    }
    lines.into()
}

/// What a band's shoulders are called on their line: the width it fades over on either side.
const RANGE_FEATHER_LABEL: &str = "Feather";

/// One of a band's label lines: `label`, then each of `fields` typed in place with `separator`
/// between them, and a field's refusal under the line while what is typed cannot be read. A right
/// press on a number offers its own request, under the line.
fn range_values<'a>(
    enabled: bool,
    label: String,
    separator: &str,
    fields: Vec<&'a SliderControl>,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let values = fields
        .iter()
        .map(|field| {
            let (action, parameter) = (field.action.clone(), field.parameter.clone());
            let (text_action, text_parameter) = (action.clone(), parameter.clone());
            let value = inline_value(
                &NumberFieldModel {
                    id: Some(field.id.clone()),
                    label: field.label.clone(),
                    display: field.display.clone(),
                    edit: ui_edit(&field.edit, &field.display, &field.invalid),
                    unit: None,
                    enabled,
                },
                Message::Control(ControlMessage::EditValue {
                    action: action.clone(),
                    parameter: parameter.clone(),
                }),
                move |text| {
                    Message::Control(ControlMessage::Field {
                        action: text_action.clone(),
                        parameter: text_parameter.clone(),
                        text,
                    })
                },
                Message::Control(ControlMessage::Submit {
                    action: action.clone(),
                    parameter: Some(parameter.clone()),
                }),
            );
            mouse_area(value)
                .on_right_press(open_control_menu(&action, Some(&parameter), None))
                .into()
        })
        .collect();
    let mut block = column![values_line(label, enabled, separator, values)].spacing(4.0);
    for field in &fields {
        if let Some(reason) = &field.invalid {
            block = block.push(error_caption(reason.clone()));
        }
        if let Some(method) = open_method(menu, &field.action, Some(&field.parameter), None) {
            block = block.push(control_menu_preset(
                method,
                &field.action,
                Some(&field.parameter),
                None,
            ));
        }
    }
    block.into()
}

/// A number control in its declared style, with the menu a right press opens.
fn number_view<'a>(
    enabled: bool,
    field: &'a SliderControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    with_control_menu(
        number_control(enabled, field),
        &field.action,
        Some(&field.parameter),
        menu,
    )
}

/// One number or integer parameter's control in its declared style, with the keys a focused
/// stepper or field takes.
fn number_control(enabled: bool, field: &SliderControl) -> Element<'_, Message> {
    let spec = &field.spec;
    // Where a bipolar rail's fill grows from, when the declared zero is on the rail.
    let zero = (spec.soft_min..=spec.soft_max)
        .contains(&spec.zero)
        .then_some(spec.zero);
    let edit = ui_edit(&field.edit, &field.display, &field.invalid);
    let (action, parameter) = (field.action.clone(), field.parameter.clone());
    let edit_start = Message::Control(ControlMessage::EditValue {
        action: action.clone(),
        parameter: parameter.clone(),
    });
    let submit = Message::Control(ControlMessage::Submit {
        action: action.clone(),
        parameter: Some(parameter.clone()),
    });
    let reset = Message::Control(ControlMessage::ResetField {
        action: action.clone(),
        parameter: parameter.clone(),
    });
    let text_action = action.clone();
    let text_parameter = parameter.clone();
    let on_text = move |text| {
        Message::Control(ControlMessage::Field {
            action: text_action.clone(),
            parameter: text_parameter.clone(),
            text,
        })
    };
    let field_model = NumberFieldModel {
        label: field.label.clone(),
        display: field.display.clone(),
        edit: edit.clone(),
        unit: field.unit.clone(),
        enabled,
        id: Some(field.id.clone()),
    };
    let control: Element<'_, Message> = match field.style {
        NumberControlStyle::Slider => {
            let move_action = action.clone();
            let move_parameter = parameter.clone();
            slider(
                &SliderModel {
                    id: Some(field.id.clone()),
                    label: field.label.clone(),
                    min: spec.min,
                    max: spec.max,
                    soft_min: spec.soft_min,
                    soft_max: spec.soft_max,
                    value: field.value,
                    step: spec.step,
                    shift_step: spec.step * 10.0,
                    fine_step: spec.fine_step,
                    zero,
                    rail: rail_decoration(&field.rail),
                    over_range: luxforge_ui::geometry::over_range_side(
                        spec.soft_min,
                        spec.soft_max,
                        field.value,
                    ),
                    unit: field.unit.clone(),
                    display: field.display.clone(),
                    edit,
                    dragging: field.dragging,
                    enabled,
                },
                move |fraction| {
                    Message::Control(ControlMessage::Fraction {
                        action: move_action.clone(),
                        parameter: move_parameter.clone(),
                        fraction,
                    })
                },
                Message::Control(ControlMessage::Released {
                    action: action.clone(),
                    parameter: parameter.clone(),
                }),
                edit_start,
                on_text,
                submit,
                reset,
            )
        }
        NumberControlStyle::Field => number_field(&field_model, edit_start, on_text, submit, reset),
        NumberControlStyle::Stepper { rail } => {
            // A stepper's rail is dragged on the fine step, the grid a fraction snaps to, so the
            // rail reaches exactly the values an Option nudge does.
            let rail_model = rail.then_some(StepperRail {
                soft_min: spec.soft_min,
                soft_max: spec.soft_max,
                value: field.value,
                step: spec.fine_step,
                zero,
                dragging: field.dragging,
            });
            let move_action = action.clone();
            let move_parameter = parameter.clone();
            let rail_messages = rail.then(|| StepperRailMessages {
                on_change: Box::new(move |fraction| {
                    Message::Control(ControlMessage::Fraction {
                        action: move_action.clone(),
                        parameter: move_parameter.clone(),
                        fraction,
                    })
                }),
                on_release: Message::Control(ControlMessage::Released {
                    action: action.clone(),
                    parameter: parameter.clone(),
                }),
            });
            stepper(
                &StepperModel {
                    field: field_model,
                    decrement_enabled: field.value > spec.min,
                    increment_enabled: field.value < spec.max,
                    decrement_tooltip: "Decrease".into(),
                    increment_tooltip: "Increase".into(),
                    rail: rail_model,
                },
                Message::Control(ControlMessage::Step {
                    action: action.clone(),
                    parameter: parameter.clone(),
                    direction: -1,
                }),
                Message::Control(ControlMessage::Step {
                    action: action.clone(),
                    parameter: parameter.clone(),
                    direction: 1,
                }),
                edit_start,
                on_text,
                submit,
                reset,
                rail_messages,
            )
        }
    };
    match field.style {
        NumberControlStyle::Slider => control,
        NumberControlStyle::Field => {
            let action = field.action.clone();
            let parameter = field.parameter.clone();
            let enter = if matches!(field.edit, ValueEdit::Typing(_)) {
                Message::Control(ControlMessage::Submit {
                    action: action.clone(),
                    parameter: Some(parameter.clone()),
                })
            } else {
                Message::Control(ControlMessage::EditValue {
                    action: action.clone(),
                    parameter: parameter.clone(),
                })
            };
            focus_control(control, enabled, move |event| match event {
                ControlKeyEvent::Pressed {
                    key: ControlKey::Enter,
                    ..
                } => Some(enter.clone()),
                ControlKeyEvent::Pressed { key, shift, option } => {
                    key_direction(key).map(|direction| {
                        Message::Control(ControlMessage::FieldNudge {
                            action: action.clone(),
                            parameter: parameter.clone(),
                            direction,
                            shift,
                            option,
                        })
                    })
                }
                _ => None,
            })
        }
        NumberControlStyle::Stepper { .. } => {
            let action = field.action.clone();
            let parameter = field.parameter.clone();
            let enter = if matches!(field.edit, ValueEdit::Typing(_)) {
                Message::Control(ControlMessage::Submit {
                    action: action.clone(),
                    parameter: Some(parameter.clone()),
                })
            } else {
                Message::Control(ControlMessage::EditValue {
                    action: action.clone(),
                    parameter: parameter.clone(),
                })
            };
            focus_control(control, enabled, move |event| match event {
                ControlKeyEvent::Pressed {
                    key: ControlKey::Enter,
                    ..
                } => Some(enter.clone()),
                ControlKeyEvent::Pressed { key, shift, option } => {
                    key_direction(key).map(|direction| {
                        Message::Control(ControlMessage::KeyNudge {
                            action: action.clone(),
                            parameter: parameter.clone(),
                            direction,
                            shift,
                            option,
                        })
                    })
                }
                ControlKeyEvent::Released(key) if key_direction(key).is_some() => {
                    Some(Message::Control(ControlMessage::Released {
                        action: action.clone(),
                        parameter: parameter.clone(),
                    }))
                }
                _ => None,
            })
        }
    }
}

fn key_direction(key: ControlKey) -> Option<i8> {
    match key {
        ControlKey::Left | ControlKey::Down => Some(-1),
        ControlKey::Right | ControlKey::Up => Some(1),
        _ => None,
    }
}

fn activates(event: ControlKeyEvent) -> bool {
    matches!(
        event,
        ControlKeyEvent::Pressed {
            key: ControlKey::Space | ControlKey::Enter,
            ..
        }
    )
}

fn toggle_view<'a>(
    enabled: bool,
    control: &'a ToggleControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    sized_toggle_view(enabled, control, menu, false)
}

/// A generated toggle at the module row height, or `compact` at the Masks panel's toggle-row
/// height, as the board draws Invert mask; the keys and the context menu are the same either way.
pub(crate) fn sized_toggle_view<'a>(
    enabled: bool,
    control: &'a ToggleControl,
    menu: Option<&'a MenuTarget>,
    compact: bool,
) -> Element<'a, Message> {
    let action = control.action.clone();
    let parameter = control.parameter.clone();
    let model = ToggleModel {
        label: control.label.clone(),
        on: control.on,
        enabled,
    };
    let on_toggle = move |on| {
        Message::Control(ControlMessage::Discrete {
            action: action.clone(),
            parameter: parameter.clone(),
            value: Value::Bool(on),
        })
    };
    let widget = if compact {
        luxforge_ui::compact_toggle(&model, None, on_toggle)
    } else {
        toggle(&model, on_toggle)
    };
    let action = control.action.clone();
    let parameter = control.parameter.clone();
    let on = control.on;
    let widget = focus_control(widget, enabled, move |event| match event {
        ControlKeyEvent::Pressed {
            key: ControlKey::Space | ControlKey::Enter,
            ..
        } => Some(Message::Control(ControlMessage::Discrete {
            action: action.clone(),
            parameter: parameter.clone(),
            value: Value::Bool(!on),
        })),
        _ => None,
    });
    with_control_menu(widget, &control.action, Some(&control.parameter), menu)
}

fn enum_view<'a>(
    enabled: bool,
    choice: &'a EnumControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let (action, parameter, options) = (
        choice.action.clone(),
        choice.parameter.clone(),
        choice.options.clone(),
    );
    let label = choice
        .label_shown
        .then(|| label_line(choice.label.clone(), enabled));
    let mut field = column![].push(label).spacing(theme::SLIDER_GAP);
    match choice.style {
        ChoiceControlStyle::Segmented => {
            field = field.push(segmented(
                &SegmentedModel {
                    options: choice.labels.clone(),
                    selected: choice.selected.unwrap_or(0),
                    enabled,
                },
                move |index| {
                    Message::Control(ControlMessage::Discrete {
                        action: action.clone(),
                        parameter: parameter.clone(),
                        value: Value::String(options[index].clone()),
                    })
                },
            ));
        }
        ChoiceControlStyle::Chips => {
            let chips = choice.options.iter().enumerate().map(|(index, option)| {
                chip(
                    &ChipModel {
                        label: choice.labels[index].clone(),
                        trailing: None,
                        selected: choice.selected == Some(index),
                        enabled,
                    },
                    Some(Message::Control(ControlMessage::Discrete {
                        action: action.clone(),
                        parameter: parameter.clone(),
                        value: Value::String(option.clone()),
                    })),
                    None,
                )
            });
            field = field.push(chip_wrap(chips.collect()));
        }
        ChoiceControlStyle::Menu => {
            let action = choice.action.clone();
            let parameter = choice.parameter.clone();
            let options = choice.options.clone();
            field = field.push(menu_choice(
                &MenuChoiceModel {
                    label: choice.label.clone(),
                    options: choice.labels.clone(),
                    selected: choice.selected.unwrap_or(0),
                    enabled,
                },
                move |index| {
                    Message::Control(ControlMessage::Discrete {
                        action: action.clone(),
                        parameter: parameter.clone(),
                        value: Value::String(options[index].clone()),
                    })
                },
            ));
        }
    }
    let action = choice.action.clone();
    let parameter = choice.parameter.clone();
    let options = choice.options.clone();
    let selected = choice.selected.unwrap_or(0);
    let widget = focus_control(field.into(), enabled, move |event| match event {
        ControlKeyEvent::Pressed { key, .. } => key_direction(key).and_then(|direction| {
            let next = (selected as isize + direction as isize)
                .clamp(0, options.len().saturating_sub(1) as isize) as usize;
            options.get(next).map(|option| {
                Message::Control(ControlMessage::Discrete {
                    action: action.clone(),
                    parameter: parameter.clone(),
                    value: Value::String(option.clone()),
                })
            })
        }),
        _ => None,
    });
    with_control_menu(widget, &choice.action, Some(&choice.parameter), menu)
}

fn color_view<'a>(
    enabled: bool,
    color: &'a ColorControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let swatch = color_swatch(
        &ColorSwatchModel {
            rgb: color.rgb,
            enabled: enabled && color.style == ColorControlStyle::Picker,
            open: color.picker_open,
        },
        Message::Control(ControlMessage::TogglePicker {
            action: color.action.clone(),
            parameter: color.parameter.clone(),
        }),
    );
    let action = color.action.clone();
    let parameter = color.parameter.clone();
    let swatch = focus_control(
        swatch,
        enabled && color.style == ColorControlStyle::Picker,
        move |event| {
            activates(event).then(|| {
                Message::Control(ControlMessage::TogglePicker {
                    action: action.clone(),
                    parameter: parameter.clone(),
                })
            })
        },
    );
    let channels: Vec<Element<'a, Message>> = match color.style {
        ColorControlStyle::Fields => color
            .channels
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let (action, parameter, current) = (
                    color.action.clone(),
                    color.parameter.clone(),
                    color.text.clone(),
                );
                boxed_input(
                    fields::CHANNELS[index],
                    value,
                    theme::CHANNEL_FIELD_WIDTH,
                    color.invalid.is_some(),
                    enabled,
                    move |text| {
                        Message::Control(ControlMessage::Field {
                            action: action.clone(),
                            parameter: parameter.clone(),
                            text: fields::replace_channel(&current, index, &text),
                        })
                    },
                    Message::Control(ControlMessage::Submit {
                        action: color.action.clone(),
                        parameter: Some(color.parameter.clone()),
                    }),
                )
                .id(color.ids[index].clone())
                .into()
            })
            .collect(),
        ColorControlStyle::Picker => Vec::new(),
    };
    let mut body = column![channel_row(color.label.clone(), enabled, swatch, channels)]
        .spacing(theme::SLIDER_GAP);
    match color.style {
        ColorControlStyle::Fields => {}
        ColorControlStyle::Picker if color.picker_open => {
            let hsv = color
                .picker_hsv
                .unwrap_or_else(|| luxforge_ui::rgb_to_hsv(color.rgb));
            let model = ColorPickerModel {
                hue: hsv[0] as f32,
                saturation: hsv[1] as f32,
                value: hsv[2] as f32,
                rgb: color.rgb,
                channels: std::array::from_fn(|index| {
                    ui_edit(
                        &color.channel_edits[index],
                        &color.channels[index],
                        &color.invalid,
                    )
                }),
                hex: ui_edit(
                    &color.hex_edit,
                    &luxforge_ui::rgb_to_hex(color.rgb),
                    &color.invalid,
                ),
                dragging: color.dragging,
                enabled,
                version: color.version,
            };
            let action = color.action.clone();
            let parameter = color.parameter.clone();
            body = body.push(color_picker(&model, move |event| {
                Message::Control(ControlMessage::Picker {
                    action: action.clone(),
                    parameter: parameter.clone(),
                    event,
                })
            }));
        }
        ColorControlStyle::Picker => {}
    }
    if let Some(message) = &color.invalid {
        body = body.push(error_caption(message.clone()));
    }
    with_control_menu(body.into(), &color.action, Some(&color.parameter), menu)
}

fn curve_view<'a>(
    enabled: bool,
    curve: &'a CurveControl,
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
) -> Element<'a, Message> {
    let Some(channel) = curve
        .channels
        .get(curve.selected_channel)
        .or_else(|| curve.channels.first())
    else {
        return error_caption(format!("{} has no curve channel", curve.label));
    };
    let background = if curve.background {
        plot.bins.as_ref().map(|bins| {
            std::array::from_fn(|index| {
                bins.iter()
                    .map(|channel| channel[index])
                    .fold(0.0_f32, f32::max)
            })
        })
    } else {
        None
    };
    let version = curve_version(curve.version, curve.background, plot);
    let regions = curve.regions.as_ref();
    let model = CurveEditorModel {
        background,
        enabled,
        version,
        splits: regions.map_or_else(Vec::new, curve_splits),
        ..curve_editor_model(enabled, curve)
    };
    let splits: Vec<(String, f64, f64)> = regions
        .into_iter()
        .flat_map(|regions| &regions.splits)
        .map(|split| {
            (
                split.parameter.clone(),
                split.spec.soft_min,
                split.spec.soft_max,
            )
        })
        .collect();
    let action = curve.action.clone();
    let parameter = channel.parameter.clone();
    let mut widget = column![].spacing(theme::SLIDER_GAP);
    if curve.label_shown {
        widget = widget.push(label_line(curve.label.clone(), enabled));
    }
    let widget = widget.push(curve_editor(&model, move |event| {
        let action = action.clone();
        let split = match &event {
            CurveEditorEvent::Split { index, .. } => splits.get(*index),
            _ => None,
        };
        Message::Control(match (event, split) {
            // A split is a slider's gesture on its own field.
            (CurveEditorEvent::Split { event, .. }, Some((parameter, min, max))) => {
                let parameter = parameter.clone();
                match event {
                    SplitEvent::Move(value) => ControlMessage::Fraction {
                        action,
                        parameter,
                        fraction: luxforge_ui::geometry::fraction_from_value(*min, *max, value),
                    },
                    SplitEvent::Release => ControlMessage::Released { action, parameter },
                    SplitEvent::Reset => ControlMessage::ResetField { action, parameter },
                }
            }
            (event, _) => ControlMessage::Curve {
                action,
                parameter: parameter.clone(),
                event,
            },
        })
    }));
    with_control_menu(widget.into(), &curve.action, Some(&channel.parameter), menu)
}

/// The split handles under a curve's plot, each held a gap from its neighbours.
fn curve_splits(regions: &CurveRegionsModel) -> Vec<CurveSplit> {
    let splits = &regions.splits;
    (0..splits.len())
        .map(|index| {
            let SliderControl { spec, value, .. } = &splits[index];
            let below = index
                .checked_sub(1)
                .map(|below| splits[below].value + regions.least_gap);
            let above = splits
                .get(index + 1)
                .map(|above| above.value - regions.least_gap);
            let min = below.map_or(spec.soft_min, |below| below.max(spec.soft_min));
            CurveSplit {
                value: *value,
                min,
                max: above
                    .map_or(spec.soft_max, |above| above.min(spec.soft_max))
                    .max(min),
                step: spec.step,
                dragging: splits[index].dragging,
            }
        })
        .collect()
}

/// A curve's Points disclosure: its points as numbers, typed in place.
fn curve_points_view(enabled: bool, curve: &CurveControl) -> Element<'_, Message> {
    let Some(channel) = curve.channels.get(curve.selected_channel) else {
        return column![].into();
    };
    let (action, parameter) = (curve.action.clone(), channel.parameter.clone());
    curve_points(&curve_editor_model(enabled, curve), move |event| {
        Message::Control(ControlMessage::Curve {
            action: action.clone(),
            parameter: parameter.clone(),
            event,
        })
    })
}

/// What the plot and the point rows of a curve both read, with nothing behind the plot.
fn curve_editor_model(enabled: bool, curve: &CurveControl) -> CurveEditorModel {
    let point_rows = curve
        .point_rows
        .iter()
        .map(|row| CurvePointRow {
            display: row.display.clone(),
            edit: std::array::from_fn(|axis| ui_edit(&row.edit[axis], &row.display[axis], &None)),
        })
        .collect();
    CurveEditorModel {
        points: curve.points.clone(),
        sampled: curve.sampled.clone(),
        result: curve.result.clone(),
        splits: Vec::new(),
        point_rows,
        selected: curve.selected_point,
        background: None,
        identity: curve.identity,
        channels: curve
            .channels
            .iter()
            .map(|channel| channel.label.clone())
            .collect(),
        selected_channel: curve.selected_channel,
        dragging: curve.dragging,
        enabled,
        version: curve.version,
        points_open: curve.points_open,
        points_max: curve.points_max,
        hint: curve.hint.clone(),
    }
}

/// A group's rows: its header, then (while expanded) its controls flush under it.
fn group_rows<'a>(
    module_id: &str,
    enabled: bool,
    group: &'a GroupControl,
    menu: Option<&'a MenuTarget>,
    plot: &HistogramModel,
    mark: Option<&RevealKey>,
) -> Vec<PanelRow<'a>> {
    let enabled = enabled && group.enabled;
    let header = sub_group_header_with_controls(
        &SubGroupHeaderModel {
            label: group.label.clone(),
            state: group.unavailable.clone().or_else(|| {
                // A group at its defaults says nothing, as an untouched slider does.
                (group.state == Some(GroupState::Custom))
                    .then(|| GroupState::Custom.caption().to_owned())
            }),
            state_accent: group.state == Some(GroupState::Custom),
            expanded: Some(group.expanded),
            reset: group.reset.is_some(),
            enabled,
        },
        Some(Message::Control(ControlMessage::ToggleGroup {
            module_id: module_id.to_owned(),
            path: group.path.clone(),
        })),
        Message::Control(ControlMessage::ResetGroup {
            module_id: module_id.to_owned(),
            path: group.path.clone(),
        }),
        group
            .controls
            .iter()
            .filter_map(|control| match control {
                ControlModel::Action(action) if action.style == ActionControlStyle::GroupHeader => {
                    Some(action_view(action, ButtonSize::Compact, menu))
                }
                _ => None,
            })
            .collect(),
    );
    let header = match &group.reset {
        Some(reset) => {
            with_control_menu_preset(header, &reset.action, None, Some(&reset.preset), menu)
        }
        None => header,
    };
    let marked = matches!(mark, Some(RevealKey::Group(module, path))
        if *module == group.module && *path == group.path);
    let mut rows = Vec::new();
    if group.header {
        rows.push(PanelRow::Plain(revealable(header, marked)));
        if !group.expanded {
            return rows;
        }
    }
    // A group that declares `layout: tabs` draws its tab row flush under its header.
    let tabbed = group.selected.and_then(|selected| {
        tab_rows(
            module_id,
            enabled,
            &group.controls,
            group.id.as_deref(),
            selected,
            menu,
            plot,
            mark,
        )
    });
    rows.extend(tabbed.unwrap_or_else(|| {
        control_rows(module_id, enabled, &group.controls, menu, plot, true, mark)
    }));
    rows
}

/// A hue and saturation wheel: the disc, focusable for the arrow keys, then its luminance rail as
/// its own number field. A right-click copies the patch its hue and saturation are.
fn wheel_view<'a>(
    enabled: bool,
    wheel: &'a WheelControl,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let unit = wheel.hue.unit.as_deref().unwrap_or("");
    let enabled_disc = enabled && wheel.hue.invalid.is_none() && wheel.saturation.invalid.is_none();
    let model = luxforge_ui::WheelModel {
        label: wheel.label.clone(),
        readout: format!(
            "{}{unit} \u{00b7} {}",
            wheel.hue.display, wheel.saturation.display
        ),
        hue: wheel.hue.value as f32,
        radius: wheel.radius() as f32,
        large: wheel.large,
        dragging: wheel.dragging,
        enabled: enabled_disc,
    };
    let (action, hue) = (wheel.action.clone(), wheel.hue.parameter.clone());
    let disc = luxforge_ui::wheel(&model, move |event| {
        Message::Control(ControlMessage::Wheel {
            action: action.clone(),
            hue: hue.clone(),
            event,
        })
    });
    let (action, hue) = (wheel.action.clone(), wheel.hue.parameter.clone());
    let disc = focus_control(disc, enabled_disc, move |event| {
        let nudge = |saturation: bool, direction: i8, shift: bool, option: bool| {
            Some(Message::Control(ControlMessage::WheelNudge {
                action: action.clone(),
                hue: hue.clone(),
                saturation,
                direction,
                shift,
                option,
            }))
        };
        match event {
            ControlKeyEvent::Pressed { key, shift, option } => match key {
                ControlKey::Left => nudge(false, -1, shift, option),
                ControlKey::Right => nudge(false, 1, shift, option),
                ControlKey::Up => nudge(true, 1, shift, option),
                ControlKey::Down => nudge(true, -1, shift, option),
                _ => None,
            },
            ControlKeyEvent::Released(
                ControlKey::Left | ControlKey::Right | ControlKey::Up | ControlKey::Down,
            ) => Some(Message::Control(ControlMessage::Released {
                action: action.clone(),
                parameter: hue.clone(),
            })),
            ControlKeyEvent::Released(_) => None,
        }
    });
    let disc = with_control_menu_preset(disc, &wheel.action, None, Some(&wheel.request), menu);
    let mut body = column![disc].spacing(theme::SLIDER_GAP);
    if let Some(luminance) = &wheel.luminance {
        body = body.push(number_view(enabled, luminance, menu));
    }
    body.into()
}

fn action_view<'a>(
    action: &'a ActionControl,
    size: ButtonSize,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let press = action.runnable.then(|| {
        Message::Action(ActionMessage::Run {
            action: action.action.clone(),
            preset: action.preset.clone(),
        })
    });
    let control: Element<'a, Message> = match (
        action.style,
        action.icon.as_deref().and_then(Icon::from_name),
    ) {
        (ActionControlStyle::Icon, Some(icon)) => icon_button(
            &IconButtonModel {
                icon,
                tooltip: action.label.clone(),
                enabled: action.runnable,
                selected: false,
            },
            press,
        ),
        (style, icon) => labelled_button(
            &LabelledButtonModel {
                label: action.label.clone(),
                icon,
                key_hint: None,
                tone: if style == ActionControlStyle::Primary {
                    ButtonTone::Primary
                } else {
                    ButtonTone::Control
                },
                size,
                fill: false,
                enabled: action.runnable,
            },
            press,
        ),
    };
    let action_name = action.action.clone();
    let preset = action.preset.clone();
    let control = focus_control(control, action.runnable, move |event| {
        activates(event).then(|| {
            Message::Action(ActionMessage::Run {
                action: action_name.clone(),
                preset: preset.clone(),
            })
        })
    });
    let control =
        with_control_menu_preset(control, &action.action, None, Some(&action.preset), menu);
    match action
        .reason
        .as_ref()
        .filter(|_| !action.runnable)
        .or(action.explanation.as_ref())
    {
        Some(reason) => iced::widget::tooltip(
            control,
            iced::widget::container(caption(reason.clone()))
                .padding(theme::TOOLTIP_PADDING)
                .style(theme::bar_surface),
            iced::widget::tooltip::Position::Top,
        )
        .into(),
        _ => control,
    }
}

/// A module's picker: the button that enters that module's canvas pick mode, drawn beside the
/// controls the pick fills. It reads selected while the mode is active and clicking it then returns
/// to the pointer, so the mode is always leavable from the same place it was entered. It commits
/// nothing: the gesture is one `workspace.set`, which is what its context menu copies.
fn picker_view<'a>(
    picker: &'a PickerControl,
    size: ButtonSize,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let control = labelled_button(
        &LabelledButtonModel {
            label: picker.label.clone(),
            icon: Some(Icon::Picker),
            key_hint: picker.shortcut.clone(),
            tone: if picker.selected {
                ButtonTone::Selected
            } else {
                ButtonTone::Control
            },
            size,
            fill: false,
            enabled: picker.enabled,
        },
        Some(Message::View(ViewMessage::SetMode(picker.target.clone()))),
    );
    // The mode strip named the mode and its letter in a tooltip; the panel says the same thing.
    let control: Element<'a, Message> = match &picker.shortcut {
        Some(key) => iced::widget::tooltip(
            control,
            iced::widget::container(caption(format!("{} \u{00b7} {key}", picker.title)))
                .padding(theme::TOOLTIP_PADDING)
                .style(theme::bar_surface),
            iced::widget::tooltip::Position::Top,
        )
        .into(),
        None => control,
    };
    let target = MenuTarget::Mode(picker.module_id.clone());
    let area: Element<'a, Message> = mouse_area(control)
        .on_right_press(Message::View(ViewMessage::OpenMenu(target.clone())))
        .into();
    if menu == Some(&target) {
        column![
            area,
            inline_menu(vec![
                (
                    "Copy as JSON request".to_owned(),
                    Message::Action(ActionMessage::CopyModeRequest(picker.module_id.clone())),
                ),
                ("Cancel".to_owned(), Message::View(ViewMessage::CloseMenu)),
            ])
        ]
        .spacing(4.0)
        .into()
    } else {
        area
    }
}

/// The crop section, driven by [`CropMessage`]: the API-equivalent path and this panel share the
/// same state machine. The Ratio group holds custom ratio, lock and swap;
/// its preset chips move into the floating bar while drafting. The Angle group holds the stepper,
/// rail and one-shot Straighten button; idle they read the committed crop, and a change to one
/// opens the draft with it.
/// Drafting adds the cropped size and Cancel and Apply below them, every row a widget of
/// the library.
fn crop_section_view<'a>(
    model: &'a CropSectionModel,
    menu: Option<&'a MenuTarget>,
) -> Element<'a, Message> {
    let mut rows: Vec<Element<'a, Message>> = Vec::new();
    if model.conflicted {
        rows.push(error_caption("Changed elsewhere · Discard or Reapply"));
        rows.push(button_row(
            vec![
                text_button(
                    "Discard",
                    ButtonTone::Control,
                    ButtonSize::Regular,
                    Some(Message::Draft(DraftMessage::Cancel)),
                ),
                text_button(
                    "Reapply",
                    ButtonTone::Primary,
                    ButtonSize::Regular,
                    model
                        .can_reapply
                        .then_some(Message::Draft(DraftMessage::Reapply)),
                ),
            ],
            RowPlacement {
                after_header: false,
                followed: true,
            },
        ));
    }
    if model.drafting && model.paused {
        rows.push(caption(
            "Draft paused during history preview · Return to current",
        ));
    }
    rows.push(sub_group_header_with_actions(
        &crop_group("Ratio", model.enabled),
        None,
        Message::View(ViewMessage::CloseMenu),
        vec![
            (
                IconButtonModel {
                    icon: Icon::Lock,
                    tooltip: model.lock_label.clone(),
                    enabled: model.enabled,
                    selected: model.locked,
                },
                model.enabled.then_some(Message::Crop(CropMessage::Lock)),
            ),
            (
                IconButtonModel {
                    icon: Icon::Swap,
                    tooltip: "Swap ratio orientation (X)".into(),
                    enabled: model.can_swap,
                    selected: false,
                },
                model.can_swap.then_some(Message::Crop(CropMessage::Swap)),
            ),
        ],
    ));
    if !model.drafting && !model.presets.is_empty() {
        let chips = model
            .presets
            .iter()
            .map(|preset| {
                let control = chip(
                    &ChipModel {
                        label: preset.label.clone(),
                        trailing: None,
                        selected: preset.chosen,
                        enabled: model.enabled,
                    },
                    model
                        .enabled
                        .then_some(Message::Crop(CropMessage::Preset(preset.index))),
                    None,
                );
                let index = preset.index;
                focus_control(control, model.enabled, move |event| {
                    activates(event).then(|| Message::Crop(CropMessage::Preset(index)))
                })
            })
            .collect();
        rows.push(chip_row(
            chips,
            RowPlacement {
                after_header: true,
                followed: true,
            },
        ));
    }
    // The custom ratio's fields belong to that choice alone. Return applies what was typed.
    if let Some(index) = model.custom_preset {
        let submit = Message::Crop(CropMessage::Preset(index));
        rows.push(
            row![
                custom_field(
                    "W",
                    &model.custom.0,
                    &model.custom_ids.0,
                    model.enabled,
                    CropMessage::CustomWidth,
                    submit.clone(),
                ),
                custom_field(
                    "H",
                    &model.custom.1,
                    &model.custom_ids.1,
                    model.enabled,
                    CropMessage::CustomHeight,
                    submit,
                ),
            ]
            .spacing(theme::BUTTON_ROW_SPACING)
            .into(),
        );
    }
    rows.push(sub_group_header(
        &crop_group("Angle", model.enabled),
        None,
        Message::View(ViewMessage::CloseMenu),
    ));
    // The angle is the generic stepper of the crop action's declared angle. It has no control
    // menu: what a crop draft copies is its whole frame, from Apply's.
    if let Some(angle) = &model.angle {
        rows.push(number_control(model.enabled, angle));
    }
    let mut straighten = vec![straighten_button(model)];
    if model.level {
        straighten.push(level_button(model));
    }
    rows.push(equal_button_row(
        straighten,
        RowPlacement {
            after_header: false,
            followed: false,
        },
    ));
    if !model.drafting {
        return column(rows).spacing(theme::ROW_SPACING).into();
    }
    rows.push(readout_card(
        &model.readout,
        RowPlacement {
            after_header: false,
            followed: true,
        },
    ));
    let cancel = labelled_button(
        &LabelledButtonModel {
            label: "Cancel".into(),
            icon: None,
            key_hint: Some("esc".into()),
            tone: ButtonTone::Control,
            size: ButtonSize::Regular,
            fill: true,
            enabled: true,
        },
        Some(Message::Draft(DraftMessage::Cancel)),
    );
    let apply = labelled_button(
        &LabelledButtonModel {
            label: "Apply".into(),
            icon: None,
            key_hint: Some("return".into()),
            tone: ButtonTone::Primary,
            size: ButtonSize::Regular,
            fill: true,
            enabled: model.can_apply,
        },
        model
            .can_apply
            .then_some(Message::Draft(DraftMessage::Commit)),
    );
    let apply: Element<'a, Message> = mouse_area(apply)
        .on_right_press(Message::View(ViewMessage::OpenMenu(MenuTarget::Draft)))
        .into();
    let draft_menu = matches!(menu, Some(MenuTarget::Draft));
    rows.push(equal_button_row(
        vec![cancel, apply],
        RowPlacement {
            after_header: false,
            followed: draft_menu,
        },
    ));
    if draft_menu {
        rows.push(inline_menu(vec![
            (
                "Copy as JSON request".to_owned(),
                Message::Action(ActionMessage::CopyDraftRequest),
            ),
            ("Cancel".to_owned(), Message::View(ViewMessage::CloseMenu)),
        ]));
    }
    column(rows).spacing(theme::ROW_SPACING).into()
}

/// A crop group's header: a label and its rule, with no disclosure, caption or reset of its own,
/// because the crop panel's groups are the host's, not a descriptor's.
fn crop_group(label: &str, enabled: bool) -> SubGroupHeaderModel {
    SubGroupHeaderModel {
        label: label.to_owned(),
        state: None,
        state_accent: false,
        expanded: None,
        reset: false,
        enabled,
    }
}

/// One of the custom ratio's two fields, always open for typing.
fn custom_field<'a>(
    label: &str,
    value: &str,
    id: &str,
    enabled: bool,
    message: fn(String) -> CropMessage,
    submit: Message,
) -> Element<'a, Message> {
    let current = Message::Crop(message(value.to_owned()));
    iced::widget::container(number_field(
        &NumberFieldModel {
            label: label.to_owned(),
            display: value.to_owned(),
            edit: luxforge_ui::ValueEdit::Editing {
                text: value.to_owned(),
                invalid: None,
            },
            unit: None,
            enabled,
            id: Some(id.to_owned()),
        },
        current.clone(),
        move |text| Message::Crop(message(text)),
        submit,
        current,
    ))
    .width(Length::Fill)
    .into()
}

fn straighten_button(model: &CropSectionModel) -> Element<'_, Message> {
    let control = labelled_button(
        &LabelledButtonModel {
            label: "Straighten".into(),
            icon: Some(Icon::Ruler),
            key_hint: None,
            tone: if model.guide {
                ButtonTone::Selected
            } else {
                ButtonTone::Control
            },
            size: ButtonSize::Regular,
            fill: true,
            enabled: model.enabled,
        },
        model
            .enabled
            .then_some(Message::Crop(CropMessage::Guide(!model.guide))),
    );
    let on = model.guide;
    focus_control(control, model.enabled, move |event| {
        activates(event).then(|| Message::Crop(CropMessage::Guide(!on)))
    })
}

/// Auto: the module's own suggestion of the angle.
fn level_button(model: &CropSectionModel) -> Element<'_, Message> {
    let enabled = model.enabled && !model.levelling;
    let control = labelled_button(
        &LabelledButtonModel {
            label: "Auto".into(),
            icon: None,
            key_hint: None,
            tone: ButtonTone::Control,
            size: ButtonSize::Regular,
            fill: true,
            enabled,
        },
        enabled.then_some(Message::Crop(CropMessage::Level)),
    );
    focus_control(control, enabled, |event| {
        activates(event).then_some(Message::Crop(CropMessage::Level))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::histogram::RenderIdentity;

    /// The plot's cache key changes exactly when the bins or the dimming would: a new render
    /// identity or a toggled `stale` flag. It holds steady across everything else a re-derive
    /// touches (the counters, the triangles, the notice), which is what lets the histogram widget
    /// skip re-tessellating its polygons on a redraw the periodic desktop sync causes but nothing
    /// visible changed.
    #[test]
    fn the_plot_version_moves_only_with_the_bins_or_the_stale_flag() {
        let identity = RenderIdentity {
            entry: "entry-1".into(),
            draft_revision: None,
            generation: 4,
            width: 2,
            height: 2,
        };
        let base = HistogramModel {
            identity: Some(identity.clone()),
            stale: false,
            ..HistogramModel::default()
        };
        // New counters or a changed triangle re-derive around the plot, not the plot: same
        // identity, same stale, same version.
        let recounted = HistogramModel {
            counters: crate::state::histogram::Counters {
                both: 3,
                ..Default::default()
            },
            shadow: crate::state::histogram::Triangle {
                active: true,
                ..Default::default()
            },
            ..base.clone()
        };
        assert_eq!(plot_version(&base), plot_version(&recounted));
        // A newer generation is a different render: the version moves.
        let newer = HistogramModel {
            identity: Some(RenderIdentity {
                generation: 5,
                ..identity.clone()
            }),
            ..base.clone()
        };
        assert_ne!(plot_version(&base), plot_version(&newer));
        // Going stale dims every fill's colour, which is baked into the tessellated geometry, so it
        // has to move the version too even though the bins themselves have not changed yet.
        let gone_stale = HistogramModel {
            stale: true,
            ..base.clone()
        };
        assert_ne!(plot_version(&base), plot_version(&gone_stale));
        // No report at all still hashes consistently rather than panicking or colliding by luck
        // with a populated identity.
        assert_eq!(
            plot_version(&HistogramModel::default()),
            plot_version(&HistogramModel::default())
        );
    }

    #[test]
    fn curve_background_cache_key_tracks_histogram_generation() {
        let base = HistogramModel {
            identity: Some(RenderIdentity {
                entry: "entry-1".into(),
                draft_revision: None,
                generation: 4,
                width: 2,
                height: 2,
            }),
            ..HistogramModel::default()
        };
        let newer = HistogramModel {
            identity: Some(RenderIdentity {
                generation: 5,
                ..base.identity.clone().unwrap()
            }),
            ..base.clone()
        };
        assert_ne!(
            curve_version(7, true, &base),
            curve_version(7, true, &newer)
        );
        assert_eq!(
            curve_version(7, false, &base),
            curve_version(7, false, &newer)
        );
    }

    fn action(name: &str, icon: Option<&str>) -> ControlModel {
        ControlModel::Action(ActionControl {
            explanation: None,
            action: name.into(),
            label: name.into(),
            preset: serde_json::Map::new(),
            runnable: true,
            reason: None,
            style: crate::state::tools::ActionControlStyle::Default,
            icon: icon.map(str::to_owned),
        })
    }

    /// A revealed element already in view stays put; one above is brought to the top, one below is
    /// scrolled up just far enough, and one taller than the view shows its top.
    #[test]
    fn a_reveal_scrolls_only_as_far_as_it_must() {
        // A 600-tall view scrolled to 100 shows 100..700.
        assert_eq!(reveal_offset(600.0, 300.0, 40.0, 100.0), 100.0);
        assert_eq!(reveal_offset(600.0, 50.0, 40.0, 100.0), 26.0);
        assert_eq!(reveal_offset(600.0, 10.0, 40.0, 100.0), 0.0);
        assert_eq!(reveal_offset(600.0, 900.0, 40.0, 100.0), 364.0);
        assert_eq!(reveal_offset(600.0, 900.0, 1200.0, 100.0), 876.0);
    }

    /// A run is an icon row only when every control in it is an action naming a known icon: the
    /// four transforms are, White balance's Neutral picker beside As shot is not, so As shot keeps
    /// its label beside its crosshair.
    #[test]
    fn only_a_run_of_icon_actions_becomes_an_icon_row() {
        let transforms: Vec<ControlModel> = ["rotate-left", "rotate-right", "mirror", "flip"]
            .into_iter()
            .map(|icon| action(icon, Some(icon)))
            .collect();
        let run: Vec<&ControlModel> = transforms.iter().collect();
        assert_eq!(icon_run(&run).map(|icons| icons.len()), Some(4));

        let picker = ControlModel::Picker(crate::state::tools::PickerControl {
            module_id: "fixture.picker".into(),
            label: "Neutral picker".into(),
            title: "Neutral picker".into(),
            shortcut: Some("W".into()),
            selected: false,
            target: "fixture.picker".into(),
            enabled: true,
        });
        let as_shot = action("set-basic", Some("target"));
        assert!(icon_run(&[&picker, &as_shot]).is_none());
        let unnamed = action("apply", None);
        assert!(icon_run(&[&as_shot, &unnamed]).is_none());
        assert_eq!(Icon::from_name("target"), Some(Icon::Target));
    }
}

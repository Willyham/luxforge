//! The Select workspace's screen ([event board](../../../../docs/design/catalog/event.webp)): its
//! title bar with the workspace switch, the sources panel, the filter bar over the grouped
//! virtualized grid with its floating strip, the Info panel and the status bar, drawn from
//! `state/select.rs`'s model with the Develop workspace's tokens.
//!
//! Like every view it reads only its model, and what the app lends it for the frame: the grid's
//! layout, scroll offset and viewport, the rows read so far and the footer labels. The grid asks for
//! the visible cells alone, and draws a cell whose row is not read yet as the placeholder at the
//! shape its header gives, or 3:2.
use crate::{
    app::{
        loupe::LoupeImages,
        message::{
            Message, long_work::LongWorkMessage, loupe::LoupeMessage, select::SelectMessage,
            select_merge::MergeMessage, settings::SettingsMessage, view::ViewMessage,
        },
        select_previews::GridImages,
    },
    layout::{
        DIVIDER_WIDTH, STATE_PANEL_WIDTH, STATUS_BAR_HEIGHT, TITLE_BAR_HEIGHT, TOOLS_PANEL_WIDTH,
    },
    state::{
        Workspace,
        long_work::LongWorkModel,
        performance::PerformanceModel,
        select::{
            Availability, CELL_WIDTH_MAX, CELL_WIDTH_MIN, CELL_WIDTH_STEP, CardNotice, ChipModel,
            Connected, Count, Dot, FilterBarModel, ForgetSheet, GridContent, InfoModel, ItemInfo,
            MenuChoice, PAIR_NOTE, PickBand, PickFilter, PickToast, QueryChange, ReadSource,
            RowCache, RowChoice, SelectMenu, SelectModel, SelectPanel, SelectStatus, SelectTitle,
            SelectionModel, Shown, SourceIcon, SourcePress, SourceRow, SourcesModel, StripModel,
        },
        select_copy_all::{COPY_ALL, CopiedNotice, CopyAllModel, offer_label, offer_tooltip},
        select_merge,
    },
    view::state_panel,
    window_frame,
};
use iced::{
    Alignment, Length, Padding, Size,
    alignment::Vertical,
    widget::{Column, Space, column, container, mouse_area, row, scrollable, stack, text, tooltip},
};
use luxforge_ui::{
    ButtonSize, ButtonTone, CatalogSheetModel, CellAvailability, CellStack, CellView, ChipEnd,
    FilterChipModel, FilterOption, FilterSegmentsModel, GridCell, GridLayout, Icon,
    IconButtonModel, LabelledButtonModel, MenuEntry, MenuItem, NoticeCardModel, SelectStripModel,
    SourceCount, SourceHeadingModel, SourceRowModel, Tone as NoticeTone, Volume, WorkspaceTab,
    caption, catalog_sheet, filter_bar, filter_chip, filter_segments, header_icon_button,
    labelled_button, menu_list, notice_card, popover, select_strip, source_heading, source_month,
    source_row, source_rule, theme, thumbnail_grid, title_bar_icon_button, truncated_text,
    with_tooltip, workspace_switch,
};
use luxforge_ui::{Derived, Element, Theme, Token};

/// The sources panel's scrolling list, as a scroll target.
pub(crate) const SOURCES_SCROLL: &str = "luxforge.select.sources";

/// Add a folder…'s tooltip, with its shortcut.
const ADD_FOLDER_TOOLTIP: &str =
    "Add a folder, with its subfolders, to the indexed folders (\u{2318}O)";
/// Develop N's tooltip, with its shortcut.
const DEVELOP_TOOLTIP: &str = "Develop the picks in view (\u{2318}\u{21a9})";
/// Why the strip's Loupe cannot be entered without a view.
const NO_LOUPE: &str = "choose a source first";

/// A catalog cell's footer when its photograph is drawn from an approximate rendered preview.
const APPROXIMATE: &str = "approximate";

/// The width of an Info panel row's label.
const INFO_LABEL_WIDTH: f32 = 96.0;
/// The tallest the Info panel's preview placeholder is drawn.
const INFO_PREVIEW_MAX_HEIGHT: f32 = 220.0;

/// What the grid is drawn from this frame, lent by the app: its layout, scroll offset and viewport,
/// the rows read so far and the cells' footer labels.
#[derive(Clone, Copy)]
pub(crate) struct Grid<'a> {
    pub(crate) layout: &'a GridLayout,
    pub(crate) scroll: f32,
    pub(crate) viewport: Size,
    pub(crate) rows: &'a RowCache,
    pub(crate) content: &'a GridContent,
    /// Each cell's decoded preview, borrowed so its handle keeps its id and uploads once.
    pub(crate) images: GridImages<'a>,
    /// The loupe's decoded frames and region, borrowed likewise.
    pub(crate) loupe: LoupeImages<'a>,
    /// The merge preview sheet's decoded picture, borrowed likewise.
    pub(crate) merge_picture: Option<&'a iced::widget::image::Handle>,
}

/// The workspace switch at a title bar's leading edge, `current` raised. Either segment sends the
/// switch; the app answers it, refusing Select while a Develop draft is open.
pub(crate) fn switch<'a>(current: Shown, can_develop: bool) -> Element<'a, Message> {
    let tab = match current {
        Shown::Select => WorkspaceTab::Select,
        Shown::Develop => WorkspaceTab::Develop,
    };
    workspace_switch(
        tab,
        Some(move |tab| {
            if tab == WorkspaceTab::Develop && !can_develop {
                return None;
            }
            Some(Message::Select(SelectMessage::Switch(match tab {
                WorkspaceTab::Select => Shown::Select,
                WorkspaceTab::Develop => Shown::Develop,
            })))
        }),
    )
}

/// The whole Select screen: title bar, the middle row and the status bar.
pub(crate) fn screen<'a>(model: &'a Workspace, grid: Grid<'a>) -> Element<'a, Message> {
    let select = &model.select;
    let title = container(title_bar(
        &select.title,
        &model.develop,
        &model.copy_settings,
        model.settings.open.is_some(),
    ))
    .width(Length::Fill)
    .height(Length::Fixed(TITLE_BAR_HEIGHT))
    .style(theme::title_bar_surface);
    let mut middle = row![].height(Length::Fill);
    let mut centre = centre(select, grid, &model.long_work, &model.copy_settings);
    // Over the centre: what copying a device came to, or a connected card's notice, at its top, and
    // Remove from indexed folders…'s
    // confirmation.
    let notice = match (&select.copied, &select.card_notice) {
        (Some(copied), _) => Some(copied_notice(copied)),
        (None, notice) => notice.as_ref().map(card_notice),
    };
    if let Some(notice) = notice {
        centre = stack![
            centre,
            container(notice)
                .center_x(Length::Fill)
                .padding(Padding::default().top(theme::SPACING * 2.0)),
        ]
        .into();
    }
    // Why the last `P` picked nothing, for a moment, over the grid or the loupe.
    if let Some(toast) = &select.pick_toast {
        centre = stack![
            centre,
            container(pick_toast(toast))
                .center_x(Length::Fill)
                .padding(Padding::default().top(theme::SPACING * 2.0)),
        ]
        .into();
    }
    if let Some(sheet) = &select.forget {
        centre = stack![centre, forget_sheet(sheet)].into();
    }
    if select.title.sources_open {
        middle = middle.push(
            container(sources(
                &select.sources,
                &select.catalog.sources,
                &model.performance,
                model.panel.can_interact,
            ))
            .width(Length::Fixed(STATE_PANEL_WIDTH))
            .height(Length::Fill)
            .style(theme::panel_surface),
        );
        middle = middle.push(vertical_divider());
    }
    middle = middle.push(centre);
    if select.title.info_open {
        middle = middle.push(vertical_divider());
        middle = middle.push(
            container(if select.missing.shown {
                crate::view::select_missing::info(&select.missing)
            } else if let Some(photos) = &select.catalog.info {
                crate::view::select_catalog::info(photos, grid.images, &model.copy_settings)
            } else {
                info(&select.info, grid.images)
            })
            .width(Length::Fixed(TOOLS_PANEL_WIDTH))
            .height(Length::Fill)
            .style(theme::panel_surface),
        );
    }
    // Develop N's confirmation, under the button, over whatever lies below it.
    let middle: Element<'a, Message> = match &model.develop.confirm {
        Some(confirm) => stack![
            middle,
            container(crate::view::develop::confirmation(confirm))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_right(Length::Fill)
                .padding(Padding {
                    top: crate::view::develop::CONFIRM_TOP,
                    right: crate::view::develop::CONFIRM_RIGHT,
                    bottom: 0.0,
                    left: 0.0,
                }),
        ]
        .into(),
        None => middle.into(),
    };
    let status = container(status_bar(
        &select.status,
        &model.long_work,
        select.catalog.status_report,
    ))
    .height(Length::Fixed(STATUS_BAR_HEIGHT))
    .padding([0.0, theme::TITLE_BAR_INSET])
    .align_y(Vertical::Center)
    .style(theme::panel_surface);
    let screen: Element<'a, Message> = column![
        title,
        horizontal_divider(),
        middle,
        horizontal_divider(),
        status
    ]
    .into();
    // The merge preview sheet, modal over the whole window.
    let screen = match &select.merge.sheet {
        Some(sheet) => {
            let images = grid.images;
            stack![
                screen,
                crate::view::select_merge::sheet(sheet, grid.merge_picture, move |file| {
                    images.file(file)
                })
            ]
            .into()
        }
        None => screen,
    };
    // The update offer, over the bottom of the window as in Develop, under any sheet.
    let screen = match &model.update_notice {
        Some(offer) => stack![
            screen,
            crate::view::usage::layer(vec![crate::view::update::card(offer)], false)
        ]
        .into(),
        None => screen,
    };
    let screen = if let Some(sheet) = crate::view::copy_settings::confirmation(&model.copy_settings)
    {
        stack![screen, sheet].into()
    } else {
        screen
    };
    // Export N…'s sheet, modal over the whole window.
    let screen = match crate::view::export_sheet::export_sheet(model.export_sheet.as_ref()) {
        Some(sheet) => stack![screen, sheet].into(),
        None => screen,
    };
    // Settings is the application's, so it opens over Select as over Develop.
    let screen = match crate::view::settings::settings(&model.settings) {
        Some(sheet) => stack![screen, sheet].into(),
        None => screen,
    };
    // The Select introduction, modal over everything; it waits for the other sheets to close.
    match &model.select_introduction {
        Some(introduction) => stack![
            screen,
            crate::view::select_introduction::sheet(introduction)
        ]
        .into(),
        None => screen,
    }
}

// -- Title bar -------------------------------------------------------------------------------------

/// The switch, the view's name and summary; Copy all to folder… while a connected device is shown,
/// Add a folder…, Undo and Redo of library changes, the
/// ? that shows the Select introduction again, Develop N, the two panel toggles and Settings.
fn title_bar<'a>(
    model: &'a SelectTitle,
    develop: &'a crate::state::develop::DevelopModel,
    copying: &'a crate::state::copy_settings::CopyModel,
    settings_open: bool,
) -> Element<'a, Message> {
    let identity = row![
        switch(Shown::Select, develop.can_enter),
        text(model.name.clone())
            .size(theme::SIZE_TITLE)
            .font(theme::FONT_SEMIBOLD)
            .style(theme::ink(Token::TextBright))
            .wrapping(text::Wrapping::None),
        truncated_text(
            model.summary.clone(),
            theme::SIZE_IDENTITY,
            theme::FONT,
            Token::TextIdentity,
        ),
    ]
    .spacing(theme::TITLE_GROUP_SPACING)
    .align_y(Alignment::Center);
    let add_folder = with_tooltip(
        labelled_button(
            &LabelledButtonModel {
                label: "Add a folder\u{2026}".into(),
                icon: Some(Icon::Folder),
                key_hint: None,
                tone: ButtonTone::Control,
                size: ButtonSize::Regular,
                fill: false,
                enabled: true,
            },
            Some(Message::Select(SelectMessage::AddFolder)),
        ),
        ADD_FOLDER_TOOLTIP.into(),
        tooltip::Position::Bottom,
    );
    let mut leading = row![]
        .spacing(theme::TITLE_ACTION_SPACING)
        .align_y(Alignment::Center);
    if let Some(copy) = &model.copy_all {
        leading = leading.push(copy_all(copy));
    }
    let library = |icon, tooltip: &str, message: SelectMessage| {
        title_bar_icon_button(
            &IconButtonModel {
                icon,
                tooltip: tooltip.into(),
                enabled: true,
                selected: false,
            },
            Some(Message::Select(message)),
        )
    };
    let toggle = |icon, tooltip: &str, open: bool, panel: SelectPanel| {
        title_bar_icon_button(
            &IconButtonModel {
                icon,
                tooltip: tooltip.into(),
                enabled: true,
                selected: open,
            },
            Some(Message::Select(SelectMessage::TogglePanel(panel))),
        )
    };
    let develop = with_tooltip(
        crate::view::develop::develop_n(model.picks, develop),
        DEVELOP_TOOLTIP.into(),
        tooltip::Position::Bottom,
    );
    let actions = row![
        leading.push(add_folder),
        crate::view::copy_settings::buttons(copying),
        library(
            Icon::Undo,
            "Undo this desktop's last library change (\u{2318}Z)",
            SelectMessage::Undo,
        ),
        library(
            Icon::Redo,
            "Redo it (\u{21e7}\u{2318}Z)",
            SelectMessage::Redo,
        ),
        title_bar_icon_button(
            &IconButtonModel {
                icon: Icon::Help,
                tooltip: crate::state::select_introduction::REOPEN_TOOLTIP.into(),
                enabled: true,
                selected: false,
            },
            Some(Message::Introduction(
                crate::app::message::select_introduction::IntroductionMessage::Reopen,
            )),
        ),
        develop,
        toggle(
            Icon::StatePanel,
            "Toggle the sources panel (Tab)",
            model.sources_open,
            SelectPanel::Sources,
        ),
        toggle(
            Icon::ToolsPanel,
            "Toggle the Info panel (Tab)",
            model.info_open,
            SelectPanel::Info,
        ),
        title_bar_icon_button(
            &IconButtonModel {
                icon: Icon::Settings,
                tooltip: crate::state::title::SETTINGS_TOOLTIP.into(),
                enabled: true,
                selected: settings_open,
            },
            Some(Message::Settings(SettingsMessage::Toggle)),
        ),
    ]
    .spacing(theme::TITLE_ACTION_SPACING)
    .align_y(Alignment::Center);
    let bar = row![container(identity).width(Length::Fill), actions]
        .spacing(theme::TITLE_GROUP_SPACING)
        .align_y(Alignment::Center)
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: theme::TITLE_BAR_INSET,
            bottom: 0.0,
            left: window_frame::title_bar_leading(model.fullscreen),
        });
    if window_frame::INTEGRATED_TITLE_BAR {
        mouse_area(bar)
            .on_press(Message::View(ViewMessage::DragWindow))
            .into()
    } else {
        bar.into()
    }
}

/// Copy all to folder… of the device or card shown, or Copy N selected to folder…; while a copy runs, how far it is, and Cancel.
fn copy_all(model: &CopyAllModel) -> Element<'_, Message> {
    let button = |label: &str, icon, enabled, message| {
        labelled_button(
            &LabelledButtonModel {
                label: label.to_owned(),
                icon,
                key_hint: None,
                tone: ButtonTone::Control,
                size: ButtonSize::Regular,
                fill: false,
                enabled,
            },
            message,
        )
    };
    match model {
        CopyAllModel::Offer {
            source,
            name,
            narrowed,
        } => {
            // A filter that shows nothing leaves nothing to copy.
            let some = narrowed.as_ref().is_none_or(|narrowed| narrowed.count > 0);
            with_tooltip(
                button(
                    &offer_label(narrowed.as_ref()),
                    Some(match source {
                        Connected::Device(_) => Icon::Camera,
                        Connected::Card(_) => Icon::Drive,
                    }),
                    some,
                    some.then(|| {
                        Message::Select(SelectMessage::CopyAll {
                            source: source.clone(),
                            name: name.clone(),
                            narrowed: narrowed.clone(),
                        })
                    }),
                ),
                offer_tooltip(name, narrowed.as_ref()),
                tooltip::Position::Bottom,
            )
        }
        CopyAllModel::Running {
            label,
            tooltip: whole,
            job,
        } => row![
            with_tooltip(
                text(label.clone())
                    .size(theme::SIZE_IDENTITY)
                    .style(theme::ink(Token::TextIdentity))
                    .wrapping(text::Wrapping::None),
                whole.clone(),
                tooltip::Position::Bottom,
            ),
            button(
                "Cancel",
                None,
                job.is_some(),
                job.clone()
                    .map(|job_id| Message::LongWork(LongWorkMessage::Cancel { job_id })),
            ),
        ]
        .spacing(theme::TITLE_ACTION_SPACING)
        .align_y(Alignment::Center)
        .into(),
    }
}

// -- Sources panel ---------------------------------------------------------------------------------

/// Cameras and cards when a card is mounted or a device connected, On disk and Catalog, a rule between each, scrolling above a rule,
/// and the Performance section pinned under it, as in Develop.
fn sources<'a>(
    model: &'a SourcesModel,
    catalog: &'a crate::state::select_catalog::CatalogSources,
    performance: &'a PerformanceModel,
    can_interact: bool,
) -> Element<'a, Message> {
    let mut content = Column::new();
    if !model.cards.is_empty() {
        content = content
            .push(section("Cameras and cards", &model.cards))
            .push(source_rule());
    }
    let content = content
        .push(on_disk(model))
        .push(source_rule())
        .push(crate::view::select_catalog::catalog_section(
            &model.catalog,
            catalog,
        ))
        .spacing(theme::SOURCE_SECTION_SPACING)
        .padding([theme::PANEL_PADDING_Y, theme::PANEL_PADDING_X])
        .width(Length::Fill);
    let rule = container(
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fixed(theme::BORDER_WIDTH))
            .style(theme::band_border_surface),
    )
    .padding([0.0, theme::PANEL_PADDING_X]);
    column![
        scrollable(content)
            .id(iced::widget::Id::from(SOURCES_SCROLL))
            .direction(theme::panel_scrollbar())
            .height(Length::Fill),
        rule,
        state_panel::performance(performance, can_interact),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// On disk: its heading with the `+` that adds a folder and the chevron that collapses it, then,
/// while it is open, the volumes and their open folders, the folder Browse a folder… chose, the
/// indexed folders under their own label, then Browse a folder….
fn on_disk(model: &SourcesModel) -> Element<'_, Message> {
    let heading = source_heading(
        &SourceHeadingModel {
            label: "On disk".into(),
            add: Some("Add a folder\u{2026} (\u{2318}O)".into()),
            expanded: Some(model.on_disk_open),
        },
        Some(Message::Select(SelectMessage::AddFolder)),
        Some(Message::Select(SelectMessage::ToggleOnDisk)),
    );
    if !model.on_disk_open {
        return heading;
    }
    let (rows, indexed) = (model.on_disk.as_slice(), model.indexed.as_slice());
    // Browse a folder… stays last.
    let (body, browse) = match rows.split_last() {
        Some((last, body)) if last.press == Some(SourcePress::BrowseFolder) => (body, Some(last)),
        _ => (rows, None),
    };
    let mut column = Column::with_children(std::iter::once(heading).chain(body.iter().map(source)))
        .spacing(theme::SOURCE_LIST_SPACING)
        .width(Length::Fill);
    if !indexed.is_empty() {
        column = column.push(source_month("Indexed folders"));
        for row in indexed {
            column = column.push(source(row));
        }
    }
    if let Some(browse) = browse {
        column = column.push(source(browse));
    }
    column.into()
}

fn section<'a>(label: &str, rows: &'a [SourceRow]) -> Element<'a, Message> {
    let heading = source_heading(
        &SourceHeadingModel {
            label: label.into(),
            add: None,
            expanded: None,
        },
        None::<Message>,
        None,
    );
    Column::with_children(std::iter::once(heading).chain(rows.iter().map(source)))
        .spacing(theme::SOURCE_LIST_SPACING)
        .width(Length::Fill)
        .into()
}

pub(crate) fn source(model: &SourceRow) -> Element<'_, Message> {
    let row = SourceRowModel {
        icon: match model.icon {
            SourceIcon::AllPhotographs => Icon::Photos,
            SourceIcon::Folder => Icon::Folder,
            // The icon set has no phone: a phone is drawn as a card is.
            SourceIcon::Drive | SourceIcon::Phone => Icon::Drive,
            SourceIcon::Camera => Icon::Camera,
            SourceIcon::Recent => Icon::Clock,
            SourceIcon::Missing => Icon::Warning,
            SourceIcon::Removed => Icon::Trash,
        },
        name: model.name.clone(),
        secondary: model.secondary.clone(),
        indent: model.indent,
        disclosure: model.disclosure.as_ref().map(|(open, _)| *open),
        volume: model.dot.map(|dot| match dot {
            Dot::Mounted => Volume::Mounted,
            Dot::Offline => Volume::Offline,
        }),
        count: match &model.count {
            Count::None => SourceCount::None,
            Count::Total(total) => SourceCount::Total(total.clone()),
            Count::Unavailable(count) => SourceCount::Unavailable(count.clone()),
        },
        selected: model.selected,
        dimmed: model.dimmed,
    };
    let press = model.press.as_ref().map(|press| {
        Message::Select(match press {
            SourcePress::View(source) => SelectMessage::Source(source.clone()),
            SourcePress::Read(source) => SelectMessage::Read(source.clone()),
            SourcePress::Toggle(path) => SelectMessage::Toggle(path.clone()),
            SourcePress::BrowseFolder => SelectMessage::BrowseFolder,
            SourcePress::Menu(path) => SelectMessage::IndexedMenu(path.clone()),
            SourcePress::Forget(path) => SelectMessage::AskForget(Some(path.clone())),
        })
    });
    let toggle = model
        .disclosure
        .as_ref()
        .map(|(_, path)| Message::Select(SelectMessage::Toggle(path.clone())));
    let drawn = source_row(&row, press, toggle);
    let Some(SourcePress::Menu(menu)) = &model.context else {
        return drawn;
    };
    let drawn =
        mouse_area(drawn).on_right_press(Message::Select(SelectMessage::IndexedMenu(menu.clone())));
    popover(
        drawn,
        model.menu.as_deref().map(row_menu),
        Message::Select(SelectMessage::IndexedMenu(None)),
    )
}

/// A source row's menu: each choice, or why it is refused.
fn row_menu(choices: &[RowChoice]) -> Element<'_, Message> {
    menu_list(
        choices
            .iter()
            .map(|choice| {
                MenuEntry::Item(MenuItem {
                    icon: None,
                    label: choice.label.clone(),
                    trailing: None,
                    on_press: choice.press.clone().map(|press| {
                        Message::Select(match press {
                            SourcePress::Forget(path) => SelectMessage::AskForget(Some(path)),
                            SourcePress::Menu(path) => SelectMessage::IndexedMenu(path),
                            SourcePress::View(source) => SelectMessage::Source(source),
                            SourcePress::Read(source) => SelectMessage::Read(source),
                            SourcePress::Toggle(path) => SelectMessage::Toggle(path),
                            SourcePress::BrowseFolder => SelectMessage::BrowseFolder,
                        })
                    }),
                    reason: choice.reason.clone(),
                })
            })
            .collect(),
    )
}

/// Remove from indexed folders…'s confirmation over the centre: Cancel, Escape or a press beside it
/// puts it away; Remove sends `index.remove-folder`.
fn forget_sheet(model: &ForgetSheet) -> Element<'_, Message> {
    let drawn = CatalogSheetModel {
        icon: Icon::Folder,
        title: model.title.clone(),
        note: model.note.clone(),
        sections: Vec::new(),
        dismiss: "Cancel".into(),
        confirm: Some(model.confirm.clone()),
    };
    let close = Message::Select(SelectMessage::AskForget(None));
    let sheet = catalog_sheet(
        &drawn,
        Vec::new(),
        close.clone(),
        Some(Message::Select(SelectMessage::Forget)),
    );
    stack![
        mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill)
        )
        .on_press(close),
        container(sheet).center(Length::Fill),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// What copying everything off a device or card came to, until it is dismissed.
fn copied_notice(model: &CopiedNotice) -> Element<'_, Message> {
    notice_card(
        &NoticeCardModel {
            icon: Icon::Folder,
            title: model.title.clone(),
            body: model.body.clone(),
            tone: if model.error {
                NoticeTone::Error
            } else {
                NoticeTone::Neutral
            },
        },
        vec![(
            "Dismiss".to_owned(),
            Message::Select(SelectMessage::DismissCopied),
        )],
    )
}

/// A connected card's or device's notice: what its listing found, with Not now and, while it can
/// be read, Copy all to folder… and Browse.
fn card_notice(model: &CardNotice) -> Element<'_, Message> {
    let mut buttons = vec![(
        "Not now".to_owned(),
        Message::Select(SelectMessage::DismissCard),
    )];
    if let Some((source, name)) = model.copy_all.as_ref().and_then(ReadSource::connected) {
        buttons.push((
            COPY_ALL.to_owned(),
            Message::Select(SelectMessage::CopyAll {
                source,
                name: name.to_owned(),
                narrowed: None,
            }),
        ));
    }
    if let Some(browse) = &model.browse {
        buttons.push((
            "Browse".to_owned(),
            Message::Select(SelectMessage::Read(browse.clone())),
        ));
    }
    notice_card(
        &NoticeCardModel {
            icon: match model.icon {
                SourceIcon::Camera => Icon::Camera,
                _ => Icon::Drive,
            },
            title: model.title.clone(),
            body: model.body.clone(),
            tone: NoticeTone::Warning,
        },
        buttons,
    )
}

/// Why `P` picked nothing: the selection holds a photograph already in the catalog. It goes by
/// itself.
fn pick_toast(model: &PickToast) -> Element<'_, Message> {
    notice_card(
        &NoticeCardModel {
            icon: Icon::Sliders,
            title: model.title.clone(),
            body: model.body.clone(),
            tone: NoticeTone::Neutral,
        },
        Vec::new(),
    )
}

// -- Centre ----------------------------------------------------------------------------------------

/// The filter bar over the grid, the grid on the canvas surface, a note over it when there is
/// nothing to draw, and the floating strip at its foot.
fn centre<'a>(
    model: &'a SelectModel,
    grid: Grid<'a>,
    work: &'a LongWorkModel,
    copy: &'a crate::state::copy_settings::CopyModel,
) -> Element<'a, Message> {
    if model.loupe.open {
        return crate::view::loupe::loupe(&model.loupe, grid.loupe);
    }
    if model.missing.shown {
        return crate::view::select_missing::centre(&model.missing);
    }
    let Grid {
        layout,
        scroll,
        viewport,
        rows,
        content,
        images,
        ..
    } = grid;
    // The progress sheet of a view with nothing to show yet, in this view only: over the empty
    // canvas of the view that waits, never over the view it is replacing.
    let sheet = crate::view::long_work::sheet(work);
    let canvas: Element<'a, Message> = if sheet.is_some() {
        Space::new().width(Length::Fill).height(Length::Fill).into()
    } else {
        let selection = &model.selection;
        let over_files = model.catalog.filter.is_none();
        thumbnail_grid(layout, scroll, move |cell: GridCell| {
            cell_view(cell, rows, content, selection, images, over_files)
        })
        .on_press(|press| Message::Select(SelectMessage::Press(press)))
        .on_context(|context| Message::Select(SelectMessage::Context(context)))
        .on_moment_action(|moment, action| {
            Message::Select(SelectMessage::Merge(MergeMessage::Header {
                moment,
                action,
            }))
        })
        .on_pending_action(|_| Message::Select(SelectMessage::Merge(MergeMessage::Pending)))
        .on_stack(|item| Message::Select(SelectMessage::Merge(MergeMessage::Disclosure(item))))
        .on_scroll(|offset| Message::Select(SelectMessage::Scrolled(offset)))
        .viewport(viewport)
        .on_viewport(|size| Message::Select(SelectMessage::Viewport(size)))
        .into()
    };
    let mut layers = stack![
        container(canvas)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::canvas_surface(theme::CANVAS))
    ];
    match (sheet, &model.note) {
        (Some(sheet), _) => layers = layers.push(container(sheet).center(Length::Fill)),
        (None, Some(note)) => {
            let mut said = column![caption(note.clone())]
                .spacing(theme::SPACING * 1.5)
                .align_x(Alignment::Center);
            if model.offer_folder {
                said = said.push(labelled_button(
                    &LabelledButtonModel {
                        label: "Add a folder\u{2026}".into(),
                        icon: Some(Icon::Folder),
                        key_hint: None,
                        tone: ButtonTone::Primary,
                        size: ButtonSize::Regular,
                        fill: false,
                        enabled: true,
                    },
                    Some(Message::Select(SelectMessage::AddFolder)),
                ));
            }
            layers = layers.push(container(said).center(Length::Fill));
        }
        (None, None) => {}
    }
    layers = layers.push(
        container(strip(&model.strip))
            .center_x(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(Padding::default().bottom(theme::SPACING * 1.75)),
    );
    // The selected photographs' menu, where a right-click on the grid opened it.
    if let Some(menu) = &model.catalog.context {
        layers = layers.push(crate::view::select_catalog::photo_menu(
            menu, viewport, copy,
        ));
    }
    // A catalog confirmation or a batch's report, over the grid.
    if let Some(sheet) = &model.catalog.sheet {
        layers = layers.push(crate::view::select_catalog::sheet(sheet));
    }
    // A merge found in Removed, offered back, and the merge menu where a right-click opened it.
    if let Some(put_back) = &model.merge.put_back {
        layers = layers.push(
            container(crate::view::select_merge::put_back(put_back))
                .center_x(Length::Fill)
                .padding(Padding::default().top(theme::SPACING * 1.75)),
        );
    }
    if let Some(menu) = &model.merge.menu {
        layers = layers.push(crate::view::select_merge::menu(menu, viewport));
    }
    // Over the catalog: its own filter bar, and the Metadata browser under it while open.
    let mut regions = match &model.catalog.filter {
        Some(catalog) => column![crate::view::select_catalog::filter_bar(
            catalog,
            &model.filter.kind,
            model.filter.enabled,
        )],
        None => column![filters(&model.filter)],
    };
    if let Some(columns) = &model.catalog.metadata {
        regions = regions.push(crate::view::select_catalog::metadata(columns));
    }
    regions
        .push(layers.width(Length::Fill).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// One visible cell, from its row when it has been read and the session's selection. A collapsed
/// burst shows its pick, or its first frame, with its frame count. Over files, what is already in
/// the catalog says so; over the catalog everything is.
fn cell_view<'a>(
    cell: GridCell,
    rows: &'a RowCache,
    content: &'a GridContent,
    selection: &SelectionModel,
    images: GridImages<'a>,
    over_files: bool,
) -> CellView<'a> {
    let shown = rows.shown(cell.item, cell.span);
    let facts = rows.cell(shown).unwrap_or_default();
    let unreadable = images.unreadable(shown);
    // A merge's result leads its stack with a badge; each original says its exposure, and why it
    // is shown when the filter would not show it.
    let row = rows.row(shown);
    let stack = select_merge::stack_cell(
        row.and_then(|row| row.stack.as_ref()),
        row.and_then(|row| row.reason.as_deref()),
    );
    let icon = stack.icon.map(crate::view::select_merge::icon);
    let badge = stack.badge.map(|(label, short, expanded)| CellStack {
        icon: icon.unwrap_or(Icon::Bracket),
        label,
        short,
        expanded,
    });
    // A RAW+JPEG pair says so where a stack's original says its exposure, which it gives way to.
    let (note, note_icon) = match stack.note {
        Some(note) => (Some(note), icon),
        None if facts.paired => (Some(PAIR_NOTE), Some(Icon::Copy)),
        None => (None, icon),
    };
    let footer = stack.footer;
    CellView {
        // The decoded preview while the cache holds it; the placeholder at the photograph's shape
        // while it loads.
        image: images.image(shown),
        aspect: facts.aspect,
        picked: facts.picked,
        selected: selection.selected(cell.item, cell.span),
        active: selection.active_in(cell.item, cell.span),
        in_catalog: over_files && facts.in_catalog,
        copied: facts.copied,
        availability: match facts.availability {
            Availability::Available if unreadable => CellAvailability::Unreadable,
            Availability::Available => CellAvailability::Available,
            Availability::Offline => CellAvailability::Offline,
            Availability::Unreadable => CellAvailability::Unreadable,
        },
        count: (cell.span > 1).then_some(cell.span),
        // A bracket frame's exposure step, a stack's "Merged" or an original's exposure; a
        // photograph drawn from an approximate rendered preview says so, quietly, as the loupe
        // does.
        label: content
            .label(cell.item)
            .or(footer)
            .or_else(|| images.approximate(shown).then_some(APPROXIMATE)),
        edited: facts.edited,
        stack: badge,
        note,
        note_icon,
    }
}

/// All / Picked / Moments without a pick over files, the Camera and Kind chips and, over files, the
/// Group chip; the view's size at the right.
fn filters(model: &FilterBarModel) -> Element<'_, Message> {
    let mut leading = Vec::new();
    if let Some(pick) = &model.pick {
        leading.push(filter_segments(
            &FilterSegmentsModel {
                options: PickFilter::ALL
                    .map(|filter| FilterOption {
                        label: filter.label().into(),
                        count: (filter == PickFilter::Picked)
                            .then(|| pick.picked.clone())
                            .flatten(),
                    })
                    .to_vec(),
                selected: PickFilter::ALL
                    .iter()
                    .position(|filter| *filter == pick.selected)
                    .unwrap_or(0),
                enabled: model.enabled,
            },
            |index| {
                Message::Select(SelectMessage::Change(QueryChange::Pick(
                    PickFilter::ALL[index.min(PickFilter::ALL.len() - 1)],
                )))
            },
        ));
    }
    leading.push(chip(
        &model.camera,
        Some(Icon::Camera),
        SelectMenu::Camera,
        model.enabled,
    ));
    leading.push(chip(&model.kind, None, SelectMenu::Kind, model.enabled));
    if let Some(group) = &model.group {
        leading.push(chip(group, None, SelectMenu::Group, model.enabled));
    }
    filter_bar(leading, vec![caption(model.count.clone())])
}

/// A chip that opens its menu under it; pressing it again, or anywhere else, closes the menu.
pub(crate) fn chip<'a>(
    model: &'a ChipModel,
    icon: Option<Icon>,
    menu: SelectMenu,
    enabled: bool,
) -> Element<'a, Message> {
    let open = model.menu.is_some();
    let anchor = filter_chip(
        &FilterChipModel {
            label: model.label.clone(),
            icon,
            set: model.set,
            end: ChipEnd::Menu,
        },
        enabled.then(|| Message::Select(SelectMessage::Menu((!open).then_some(menu)))),
        None,
    );
    popover(
        anchor,
        model.menu.as_deref().map(menu_view),
        Message::Select(SelectMessage::Menu(None)),
    )
}

/// A chip's or the sort's menu: each choice checked when it is the query's, with its count.
fn menu_view(choices: &[MenuChoice]) -> Element<'_, Message> {
    menu_list(
        choices
            .iter()
            .map(|choice| {
                MenuEntry::Item(MenuItem {
                    icon: choice.checked.then_some(Icon::Check),
                    label: choice.label.clone(),
                    trailing: choice.trailing.clone(),
                    on_press: choice
                        .change
                        .clone()
                        .map(|change| Message::Select(SelectMessage::Change(change))),
                    reason: choice.change.is_none().then(|| choice.label.clone()),
                })
            })
            .collect(),
    )
}

/// The floating strip: Grid, the Loupe, the sort and the size slider.
fn strip(model: &StripModel) -> Element<'_, Message> {
    let open = model.sort_menu.is_some();
    select_strip(
        &SelectStripModel {
            loupe_unavailable: (!model.enabled).then(|| NO_LOUPE.into()),
            sort: model.sort.clone(),
            sort_enabled: model.enabled,
            cell_width: model.cell_width,
            cell_range: (CELL_WIDTH_MIN, CELL_WIDTH_MAX),
            cell_step: CELL_WIDTH_STEP,
        },
        model
            .enabled
            .then_some(Message::Select(SelectMessage::Loupe(LoupeMessage::Open))),
        Some(Message::Select(SelectMessage::Menu(
            (!open).then_some(SelectMenu::Sort),
        ))),
        model.sort_menu.as_deref().map(menu_view),
        Message::Select(SelectMessage::Menu(None)),
        |width| Message::Select(SelectMessage::CellWidth(width)),
    )
}

// -- Info panel ------------------------------------------------------------------------------------

/// The active item's preview placeholder, Moment and Metadata bands; several selected, their count.
fn info<'a>(model: &'a InfoModel, images: GridImages<'a>) -> Element<'a, Message> {
    let content: Element<'_, Message> = match model {
        InfoModel::Nothing => caption("Nothing selected"),
        InfoModel::Reading => caption("Reading\u{2026}"),
        InfoModel::Several { count, pick } => {
            let mut content = column![
                text(count.clone())
                    .size(theme::SIZE_TITLE)
                    .font(theme::FONT_SEMIBOLD)
                    .style(theme::ink(Token::TextBright)),
            ]
            .spacing(theme::PANEL_SECTION_SPACING);
            content = content.push(compare_button());
            if let Some(pick) = pick {
                content = content.push(pick_band(pick));
            }
            content.into()
        }
        InfoModel::One(item) => item_view(item, images),
    };
    scrollable(
        container(content)
            .padding([theme::PANEL_PADDING_Y, theme::PANEL_PADDING_X])
            .width(Length::Fill),
    )
    .direction(theme::panel_scrollbar())
    .height(Length::Fill)
    .into()
}

fn item_view<'a>(item: &'a ItemInfo, images: GridImages<'a>) -> Element<'a, Message> {
    let mut content = column![info_preview(images.large(item.position), item.aspect)]
        .spacing(theme::PANEL_SECTION_SPACING);
    if let Some(pick) = &item.pick {
        content = content.push(pick_band(pick));
    }
    if let Some(stack) = &item.stack {
        content = content.push(crate::view::select_merge::stack_band(stack));
    }
    if !item.moment.is_empty() {
        content = content.push(band("Moment", &item.moment));
    }
    content.push(band("Metadata", &item.metadata)).into()
}

/// The Pick band: "Picked for Develop" in the accent tint once picked, otherwise "Pick", each with
/// `P`, which does the same; and once picked, what that means.
fn pick_band(band: &PickBand) -> Element<'_, Message> {
    let button = labelled_button(
        &LabelledButtonModel {
            label: if band.picked {
                "Picked for Develop".to_owned()
            } else {
                band.label.clone()
            },
            icon: band.picked.then_some(Icon::Check),
            key_hint: Some("P".into()),
            tone: if band.picked {
                ButtonTone::Selected
            } else {
                ButtonTone::Control
            },
            size: ButtonSize::Regular,
            fill: true,
            enabled: true,
        },
        Some(Message::Select(SelectMessage::Pick)),
    );
    let mut band_column = column![button].spacing(theme::SPACING);
    if let Some(note) = &band.note {
        band_column = band_column.push(caption(note.clone()));
    }
    band_column.width(Length::Fill).into()
}

/// Several selected: the loupe's compare of them, as `C`.
pub(crate) fn compare_button<'a>() -> Element<'a, Message> {
    labelled_button(
        &LabelledButtonModel {
            label: "Compare".into(),
            icon: Some(Icon::Compare),
            key_hint: Some("C".into()),
            tone: ButtonTone::Control,
            size: ButtonSize::Regular,
            fill: true,
            enabled: true,
        },
        Some(Message::Select(SelectMessage::Loupe(
            LoupeMessage::ToggleCompare,
        ))),
    )
}

/// The Info panel's preview of one item: its decoded grid preview, or a placeholder at its shape
/// until then, in one box centred in the panel, so the panel does not move when the preview lands.
pub(crate) fn info_preview<'a>(
    handle: Option<&'a iced::widget::image::Handle>,
    aspect: Option<f32>,
) -> Element<'a, Message> {
    let width = TOOLS_PANEL_WIDTH - 2.0 * theme::PANEL_PADDING_X;
    let aspect = aspect
        .filter(|aspect| aspect.is_finite() && *aspect > 0.0)
        .unwrap_or(1.5);
    let height = (width / aspect).min(INFO_PREVIEW_MAX_HEIGHT);
    let (width, height) = (Length::Fixed(height * aspect), Length::Fixed(height));
    let preview: Element<'a, Message> = match handle {
        Some(handle) => iced::widget::image(handle.clone())
            .content_fit(iced::ContentFit::Contain)
            .width(width)
            .height(height)
            .into(),
        None => container(Space::new())
            .width(width)
            .height(height)
            .style(|theme: &Theme| {
                container::Style::default()
                    .background(Derived::CellPlaceholder.resolve(theme.palette()))
                    .border(iced::Border {
                        radius: theme::THUMBNAIL_RADIUS.into(),
                        ..iced::Border::default()
                    })
            })
            .into(),
    };
    container(preview).center_x(Length::Fill).into()
}

/// A band: its title, then one label and value per row.
pub(crate) fn band<'a>(title: &str, rows: &'a [(String, String)]) -> Element<'a, Message> {
    let heading = text(title.to_owned())
        .size(theme::SIZE_TITLE)
        .font(theme::FONT_SEMIBOLD)
        .style(theme::ink(Token::Text));
    Column::with_children(std::iter::once(heading.into()).chain(rows.iter().map(
        |(label, value)| {
            row![
                text(label.clone())
                    .size(theme::SIZE_CONTROL)
                    .style(theme::ink(Token::TextTertiary))
                    .wrapping(text::Wrapping::None)
                    .width(Length::Fixed(INFO_LABEL_WIDTH)),
                truncated_text(
                    value.clone(),
                    theme::SIZE_CONTROL,
                    theme::FONT,
                    Token::TextLabel
                ),
            ]
            .align_y(Alignment::Center)
            .into()
        },
    )))
    .spacing(theme::SPACING)
    .width(Length::Fill)
    .into()
}

// -- Status bar ------------------------------------------------------------------------------------

/// What last happened with Copy — and the batch's Report when it is the batch's sentence — then
/// the connected agents and the Select line.
fn status_bar<'a>(
    model: &'a SelectStatus,
    work: &'a LongWorkModel,
    report: bool,
) -> Element<'a, Message> {
    let mut message = row![truncated_text(
        model.message.clone(),
        theme::SIZE_CAPTION,
        theme::FONT,
        Token::TextSecondary,
    )]
    .spacing(theme::STATUS_SPACING)
    .align_y(Alignment::Center);
    if report {
        message = message.push(crate::view::select_catalog::status_report());
    }
    let message = message.push(header_icon_button(
        &IconButtonModel {
            icon: Icon::Copy,
            tooltip: "Copy the status".into(),
            enabled: true,
            selected: false,
        },
        Some(Message::View(ViewMessage::CopyStatus)),
    ));
    let connected = model.agents_connected;
    let dot = container(Space::new())
        .width(Length::Fixed(theme::STATUS_DOT_SIZE))
        .height(Length::Fixed(theme::STATUS_DOT_SIZE))
        .style(move |theme: &Theme| {
            container::Style::default()
                .background(if connected {
                    theme::AGENT_CONNECTED
                } else {
                    theme.palette().text_tertiary
                })
                .border(iced::Border {
                    radius: (theme::STATUS_DOT_SIZE / 2.0).into(),
                    ..iced::Border::default()
                })
        });
    let fact = |value: &str| {
        text(value.to_owned())
            .size(theme::SIZE_CAPTION)
            .style(theme::ink(Token::TextTertiary))
            .wrapping(text::Wrapping::None)
    };
    let mut facts = row![]
        .spacing(theme::STATUS_FACT_SPACING)
        .align_y(Alignment::Center);
    if let Some(job) = crate::view::long_work::busiest(work) {
        facts = facts.push(job);
    }
    let facts = facts
        // With nobody connected there is nothing to say, so no dot stands alone.
        .extend((!model.clients.is_empty()).then(|| {
            Element::from(
                row![dot, fact(&model.clients)]
                    .spacing(theme::STATUS_DOT_SIZE)
                    .align_y(Alignment::Center),
            )
        }))
        .push(fact(&model.line));
    row![
        container(container(message).width(Length::Shrink)).width(Length::Fill),
        facts,
    ]
    .spacing(theme::STATUS_SPACING)
    .align_y(Alignment::Center)
    .into()
}

// -- Rules -----------------------------------------------------------------------------------------

fn vertical_divider<'a>() -> Element<'a, Message> {
    container(Space::new())
        .width(Length::Fixed(DIVIDER_WIDTH))
        .height(Length::Fill)
        .style(theme::divider_surface)
        .into()
}

fn horizontal_divider<'a>() -> Element<'a, Message> {
    container(Space::new())
        .width(Length::Fill)
        .height(Length::Fixed(DIVIDER_WIDTH))
        .style(theme::divider_surface)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::select::{SelectState, model};

    /// The screen builds with nothing chosen, and the switch both ways.
    #[test]
    fn the_select_screen_builds_before_any_view() {
        let state = SelectState {
            shown: Shown::Select,
            ..SelectState::default()
        };
        let workspace = Workspace {
            select: model(&state, &Default::default(), "", Some(0), false),
            ..Workspace::default()
        };
        let layout = GridLayout::new(Vec::new(), luxforge_ui::GridMetrics::default(), 0.0);
        let previews = crate::app::select_previews::SelectPreviews::default();
        let loupe = crate::app::loupe::Loupe::default();
        let _ = screen(
            &workspace,
            Grid {
                layout: &layout,
                scroll: 0.0,
                viewport: Size::ZERO,
                rows: &state.rows,
                content: &state.content,
                images: previews.grid(&state.rows),
                loupe: loupe.images(&previews),
                merge_picture: None,
            },
        );
        let _ = switch(Shown::Develop, true);
        let _ = switch(Shown::Select, false);
    }
}

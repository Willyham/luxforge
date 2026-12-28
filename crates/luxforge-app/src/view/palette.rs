//! The command palette overlay: a query field and up to twelve matching entries, centred near the
//! top of the window over a dimmed backdrop that closes it on click.
use crate::{
    app::message::{Message, palette::PaletteMessage},
    state::palette::PaletteModel,
};
use iced::{
    Alignment, Length,
    widget::{Space, column, container, mouse_area, text_input},
};
use luxforge_ui::Element;
use luxforge_ui::{ListRowModel, Marker, list_row, theme};

/// The widget id `OpenPalette` focuses so typing reaches the query immediately.
pub(crate) const QUERY_ID: &str = "luxforge.palette.query";
/// The overlay's own width, from the design.
const WIDTH: f32 = 560.0;
/// The most entries shown at once.
const MAX_ENTRIES: usize = 12;

pub(crate) fn palette(model: &PaletteModel) -> Option<Element<'_, Message>> {
    if !model.open {
        return None;
    }
    let query = text_input("Type a command…", &model.query)
        .id(QUERY_ID)
        .on_input(|value| Message::Palette(PaletteMessage::Query(value)))
        .on_submit(Message::Palette(PaletteMessage::Run))
        .style(theme::text_input_style(false))
        .size(theme::SIZE_CONTROL)
        .width(Length::Fill);

    let mut rows = column![].spacing(theme::LIST_ROW_SPACING);
    for (index, entry) in model.entries.iter().take(MAX_ENTRIES).enumerate() {
        rows = rows.push(list_row(
            &ListRowModel {
                marker: if index == model.selected {
                    Marker::Current
                } else {
                    Marker::None
                },
                leading: String::new(),
                label: entry.label.clone(),
                trailing: Some(
                    entry
                        .refusal
                        .clone()
                        .unwrap_or_else(|| entry.detail.clone()),
                ),
                dimmed: entry.refusal.is_some(),
                tag: entry.shortcut.clone().map(luxforge_ui::platform_shortcuts),
                enabled: entry.refusal.is_none(),
            },
            entry
                .refusal
                .is_none()
                .then_some(Message::Palette(PaletteMessage::RunIndex(index))),
            None,
        ));
    }

    let panel = container(column![query, rows].spacing(theme::SPACING))
        .padding(theme::SPACING)
        .width(Length::Fixed(WIDTH))
        .style(theme::bar_surface);

    let backdrop = mouse_area(
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::scrim_surface),
    )
    .on_press(Message::Palette(PaletteMessage::Close))
    // The palette claims the pointer over everything it covers, so a canvas tool under it draws no
    // cursor of its own and the system's arrow is shown.
    .interaction(iced::mouse::Interaction::Idle);

    Some(
        iced::widget::stack(vec![
            backdrop.into(),
            container(panel)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(iced::Padding {
                    top: 80.0,
                    ..iced::Padding::default()
                })
                .align_x(Alignment::Center)
                .into(),
        ])
        .into(),
    )
}

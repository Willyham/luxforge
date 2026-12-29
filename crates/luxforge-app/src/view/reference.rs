//! The reference pane: another photograph, as it was last developed, beside the one being edited. It
//! fits its pane as Fit fits the canvas, so the two photographs line up, and its name and its close
//! button stand in the room Fit leaves under the picture.
use super::canvas;
use crate::{
    app::message::{Message, view::ViewMessage},
    layout::{FIT_INSET_BOTTOM, FIT_INSET_EDGE},
    state::canvas::CanvasFill,
};
use iced::{
    Alignment, ContentFit, Length, Padding,
    widget::{Space, column, container, image, image::Handle, row},
};
use luxforge_ui::{Element, Icon, IconButtonModel, Token, caption, header_icon_button, theme};

/// What the pane draws: the photograph's name, its picture or why there is none, and the pane's
/// width.
pub(crate) struct Pane<'a> {
    pub(crate) name: &'a str,
    pub(crate) picture: Result<&'a Handle, String>,
    pub(crate) width: f32,
}

pub(crate) fn pane<'a>(pane: Pane<'a>, background: CanvasFill) -> Element<'a, Message> {
    let picture: Element<'a, Message> = match pane.picture {
        Ok(handle) => image(handle.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Contain)
            .into(),
        Err(note) => container(caption(note)).center(Length::Fill).into(),
    };
    let foot = row![
        caption("Reference"),
        container(luxforge_ui::truncated_text(
            pane.name.to_owned(),
            theme::SIZE_CAPTION,
            theme::FONT,
            Token::TextSecondary,
        ))
        .width(Length::Fill),
        header_icon_button(
            &IconButtonModel {
                icon: Icon::Close,
                tooltip: "Hide the reference photo  \u{21e7}R".into(),
                enabled: true,
                selected: false,
            },
            Some(Message::View(ViewMessage::Reference(None))),
        ),
    ]
    .spacing(theme::STATUS_SPACING)
    .align_y(Alignment::Center);
    container(column![
        Space::new().height(FIT_INSET_EDGE),
        picture,
        container(foot)
            .height(FIT_INSET_BOTTOM)
            .align_y(Alignment::Center),
    ])
    .padding(Padding::ZERO.horizontal(FIT_INSET_EDGE))
    .width(pane.width)
    .height(Length::Fill)
    .style(canvas::background_surface(background))
    .into()
}

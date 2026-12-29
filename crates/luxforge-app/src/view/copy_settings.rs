//! Copy chooser and paste confirmation shared by Develop and Select.
use crate::{
    app::message::{Message, copy_settings::CopySettingsMessage as C},
    state::copy_settings::{Chooser, CopyModel, PastePart, part_checked, part_id},
};
use iced::{
    Alignment, Length,
    widget::{Space, checkbox, column, container, mouse_area, row, scrollable, stack, text},
};
use luxforge_ui::{
    ButtonSize, ButtonTone, Element, Icon, IconButtonModel, Token, popover, text_button, theme,
    title_bar_icon_button,
};
fn msg(value: C) -> Message {
    Message::CopySettings(value)
}
/// Now, in Unix seconds, which a copy's age is counted from.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn title(content: String) -> Element<'static, Message> {
    text(content)
        .size(theme::SIZE_TITLE)
        .font(theme::FONT_SEMIBOLD)
        .style(theme::ink(Token::TextBright))
        .into()
}

fn button(label: &str, event: C) -> Element<'static, Message> {
    text_button(
        label,
        ButtonTone::Quiet,
        ButtonSize::Compact,
        Some(msg(event)),
    )
}

pub(crate) fn buttons(model: &CopyModel) -> Element<'_, Message> {
    let copy = title_bar_icon_button(
        &IconButtonModel {
            icon: Icon::Copy,
            tooltip: model
                .copy_refusal
                .clone()
                .unwrap_or_else(|| "Copy settings… (⇧⌘C)".into()),
            enabled: model.copy_refusal.is_none(),
            selected: model.state.chooser.is_some(),
        },
        model.copy_refusal.is_none().then(|| {
            msg(C::Copy {
                choose: true,
                source: None,
            })
        }),
    );
    let copy = popover(
        copy,
        model.state.chooser.as_ref().map(chooser),
        msg(C::Cancel),
    );
    let tooltip = model.paste_refusal.clone().unwrap_or_else(|| {
        model
            .state
            .clipboard
            .as_ref()
            .map(|clipboard| {
                format!(
                    "Paste settings from {} · {} · copied {}\n{}",
                    clipboard.source.name,
                    clipboard.count(),
                    clipboard.age(now()),
                    clipboard.labels().join(", ")
                )
            })
            .unwrap_or_default()
    });
    let paste = title_bar_icon_button(
        &IconButtonModel {
            icon: Icon::Paste,
            tooltip,
            enabled: model.paste_refusal.is_none(),
            selected: model.state.clipboard.is_some(),
        },
        model.paste_refusal.is_none().then(|| msg(C::Paste)),
    );
    let paste: Element<'_, Message> = if model.state.clipboard.is_some() {
        stack![
            paste,
            container(text("•").size(10).style(theme::ink(Token::Accent)))
                .align_right(Length::Fill)
                .align_top(Length::Fill)
                .padding(2)
        ]
        .width(theme::ICON_BUTTON_SIZE)
        .height(theme::ICON_BUTTON_SIZE)
        .into()
    } else {
        paste
    };
    row![copy, paste]
        .spacing(theme::TITLE_ACTION_SPACING)
        .align_y(Alignment::Center)
        .into()
}

/// How far a tool's groups sit in from the tool's own checkbox.
const GROUP_INDENT: f32 = 22.0;

fn chooser(model: &Chooser) -> Element<'_, Message> {
    let count = model
        .groups
        .iter()
        .filter(|group| model.form.is_checked(&group.group))
        .count();
    let parts = model
        .parts
        .iter()
        .filter(|part| part_checked(&model.form, part.part))
        .count();
    let header = column![
        title(format!("Copy settings from {}", model.source.name)),
        row![
            button(
                "All",
                C::CheckMany {
                    module: None,
                    edited: false,
                    checked: true
                }
            ),
            button(
                "Edited",
                C::CheckMany {
                    module: None,
                    edited: true,
                    checked: true
                }
            ),
            button(
                "None",
                C::CheckMany {
                    module: None,
                    edited: false,
                    checked: false
                }
            ),
            text(format!("{count} of {} groups", model.groups.len())).size(theme::SIZE_CAPTION),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(10);
    let mut rows = column![].spacing(8).width(Length::Fill);
    let mut module = "";
    // A tool of several groups has a checkbox of its own over them, and they sit indented under it,
    // so a tool that is one group is not read as the last tool's.
    let mut indent = 0.0;
    for group in &model.groups {
        let (heading, label) = (&group.group.module_title, &group.group.label);
        if module != group.group.module_title {
            module = &group.group.module_title;
            let members: Vec<_> = model
                .groups
                .iter()
                .filter(|row| row.group.module_title == group.group.module_title)
                .collect();
            let all = members.iter().all(|row| model.form.is_checked(&row.group));
            let headed = members.len() > 1 || heading != label;
            indent = if headed { GROUP_INDENT } else { 0.0 };
            if headed {
                let module = group.group.module_title.clone();
                // Some of its groups show a dash, and a press checks the rest.
                let some = members.iter().any(|row| model.form.is_checked(&row.group));
                let mark = checkbox::Icon {
                    font: theme::FONT_SEMIBOLD,
                    code_point: '\u{2212}',
                    size: None,
                    line_height: text::LineHeight::default(),
                    shaping: text::Shaping::Advanced,
                };
                let mut check = checkbox(some);
                if !all {
                    check = check.icon(mark);
                }
                rows = rows.push(
                    check
                        .label(heading.clone())
                        .text_size(theme::SIZE_CONTROL)
                        .font(theme::FONT_SEMIBOLD)
                        .size(14)
                        .on_toggle(move |_| {
                            msg(C::CheckMany {
                                module: Some(module.clone()),
                                edited: false,
                                checked: !all,
                            })
                        }),
                );
            }
        }
        let mut check = checkbox(model.form.is_checked(&group.group))
            .label(label.clone())
            .text_size(theme::SIZE_CONTROL)
            .size(14)
            .width(Length::Shrink);
        if group.reason.is_none() {
            let id = group.group.id.clone();
            check = check.on_toggle(move |checked| {
                msg(C::Check {
                    id: id.clone(),
                    checked,
                })
            });
        }
        let caption = group
            .reason
            .clone()
            .unwrap_or_else(|| if group.custom { "Edited" } else { "" }.into());
        rows = rows.push(row![
            Space::new().width(Length::Fixed(indent)),
            check,
            Space::new().width(Length::Fill),
            text(caption)
                .size(theme::SIZE_CAPTION)
                .style(theme::ink(if group.custom {
                    Token::Accent
                } else {
                    Token::TextSecondary
                }))
        ]);
    }
    // Beside the settings, and outside their list so they are in sight without scrolling.
    let mut itself = row![].spacing(20).align_y(Alignment::Center);
    for part in &model.parts {
        // There is nothing to bring where the photo has no masks; an unmade crop resets the other.
        let usable = part.custom || part.part != PastePart::Masks;
        let id = part_id(part.part);
        let mut check = checkbox(usable && part_checked(&model.form, part.part))
            .label(part.part.label())
            .text_size(theme::SIZE_CONTROL)
            .size(14)
            .width(Length::Shrink);
        if usable {
            check = check.on_toggle(move |checked| {
                msg(C::Check {
                    id: id.clone(),
                    checked,
                })
            });
        }
        let caption = match (part.custom, usable) {
            (true, _) => "Edited",
            (false, true) => "",
            (false, false) => "None",
        };
        itself = itself.push(
            row![
                check,
                text(caption)
                    .size(theme::SIZE_CAPTION)
                    .style(theme::ink(if part.custom {
                        Token::Accent
                    } else {
                        Token::TextSecondary
                    }))
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
    }
    let body = column![
        header,
        scrollable(container(rows).padding(iced::Padding {
            right: 18.0,
            ..iced::Padding::default()
        }))
        .height(Length::Fixed(360.0)),
        text("From the photo itself")
            .size(theme::SIZE_CONTROL)
            .font(theme::FONT_SEMIBOLD),
        itself,
        text("Orientation, lens correction and RAW look stay with each photo. Masks replace the ones there.")
            .size(theme::SIZE_CAPTION)
            .style(theme::ink(Token::TextSecondary)),
        text("A checked group you haven\u{2019}t edited is reset on the photo you paste to.")
            .size(theme::SIZE_CAPTION)
            .style(theme::ink(Token::TextSecondary)),
        row![
            Space::new().width(Length::Fill),
            button("Cancel", C::Cancel),
            text_button(
                "Copy",
                ButtonTone::Primary,
                ButtonSize::Compact,
                (count + parts > 0).then(|| msg(C::Chosen))
            )
        ]
        .spacing(8),
    ]
    .spacing(12)
    .width(Length::Fill);
    container(body)
        .padding(16)
        .width(Length::Fixed(460.0))
        .style(theme::sheet_surface)
        .into()
}

pub(crate) fn confirmation(model: &CopyModel) -> Option<Element<'_, Message>> {
    let confirm = model.state.confirm.as_ref()?;
    let count = confirm.targets.count();
    let quiet = |content: String| {
        text(content)
            .size(theme::SIZE_CONTROL)
            .style(theme::ink(Token::TextSecondary))
    };
    let mut body = column![
        title(format!("Paste settings to {count} photos?")),
        text(format!(
            "From {}: {}",
            confirm.clipboard.source.name,
            confirm.clipboard.labels().join(", ")
        ))
        .size(theme::SIZE_CONTROL),
        quiet(
            "This adds one step to each photo\u{2019}s history. To undo it later, use each photo\u{2019}s own history."
                .into()
        ),
    ]
    .spacing(12);
    if !confirm.skip.is_empty() {
        body = body.push(quiet(confirm.skip.clone()));
    }
    let body = body.push(
        row![
            Space::new().width(Length::Fill),
            button("Cancel", C::Cancel),
            text_button(
                &format!("Paste to {count}"),
                ButtonTone::Primary,
                ButtonSize::Compact,
                Some(msg(C::Confirm))
            )
        ]
        .spacing(8),
    );
    Some(
        stack![
            mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill)
            )
            .on_press(msg(C::Cancel))
            .interaction(iced::mouse::Interaction::Idle),
            container(
                container(body)
                    .padding(24)
                    .width(460)
                    .style(theme::sheet_surface)
            )
            .center(Length::Fill),
        ]
        .into(),
    )
}

pub(crate) fn card(model: &CopyModel) -> Element<'_, Message> {
    let Some(clipboard) = &model.state.clipboard else {
        return Space::new().into();
    };
    let quiet = |content: String| {
        text(content)
            .size(theme::SIZE_CAPTION)
            .style(theme::ink(Token::TextTertiary))
    };
    column![
        text(format!("Copied from {}", clipboard.source.name))
            .size(theme::SIZE_CONTROL)
            .style(theme::ink(Token::Text)),
        quiet(format!(
            "{} \u{b7} {}",
            clipboard.labels().join(", "),
            clipboard.age(now())
        )),
        text_button(
            &format!("Paste settings to {}", model.targets),
            ButtonTone::Primary,
            ButtonSize::Compact,
            model.paste_refusal.is_none().then(|| msg(C::Paste))
        ),
    ]
    .spacing(6)
    .into()
}

pub(crate) fn cell_menu(model: &CopyModel) -> Option<Element<'_, Message>> {
    let (at, source, targets) = model.menu.as_ref()?;
    use crate::app::message::{develop::DevelopMessage, view::ViewMessage};
    let is_reference = model.reference.as_ref() == Some(&source.asset);
    let items = vec![
        (
            if is_reference {
                "Hide reference photo".into()
            } else {
                "Show as reference photo".into()
            },
            Message::View(ViewMessage::Reference(
                (!is_reference).then(|| source.asset.clone()),
            )),
        ),
        (
            match targets.count() {
                1 => "Paste settings to this photo".into(),
                count => format!("Paste settings to {count} photos"),
            },
            msg(C::PasteTo(targets.clone())),
        ),
        (
            format!("Copy settings from {}", source.name),
            msg(C::Copy {
                choose: false,
                source: Some(source.clone()),
            }),
        ),
        (
            "Copy settings…".into(),
            msg(C::Copy {
                choose: true,
                source: Some(source.clone()),
            }),
        ),
        (
            "Select all".into(),
            Message::Develop(DevelopMessage::SelectAll),
        ),
        (
            "Select only the open photo".into(),
            Message::Develop(DevelopMessage::SelectOnly),
        ),
    ];
    let entries = items
        .into_iter()
        .map(|(label, message)| {
            let reason = match &message {
                Message::CopySettings(C::PasteTo(_)) => model.paste_refusal.clone(),
                Message::CopySettings(C::Copy { .. }) if model.state.pending => {
                    Some("Waiting for the settings capture".into())
                }
                _ => None,
            };
            luxforge_ui::MenuEntry::Item(luxforge_ui::MenuItem {
                icon: None,
                label,
                trailing: None,
                on_press: reason.is_none().then_some(message),
                reason,
            })
        })
        .collect();
    Some(
        stack![
            mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill)
            )
            .on_press(msg(C::Cancel))
            .on_right_press(msg(C::Cancel))
            .interaction(iced::mouse::Interaction::Idle),
            container(luxforge_ui::menu_list(entries)).padding(iced::Padding {
                top: (at.1 - 190.0 - luxforge_ui::theme::MENU_ITEM_HEIGHT).max(0.0),
                left: at.0.max(0.0),
                ..iced::Padding::default()
            }),
        ]
        .into(),
    )
}

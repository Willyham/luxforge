//! The command palette: its query, its selection and running one entry, which is always an
//! existing message, so the palette reaches nothing the panels, the title bar and the Settings
//! sheet cannot.
use super::{
    Editor,
    message::{
        Message, action::ActionMessage, export::ExportMessage, history::HistoryMessage,
        modules::ModulesMessage, palette::PaletteMessage, performance::PerformanceMessage,
        settings::SettingsMessage, theme::ThemeMessage, view::ViewMessage,
    },
};
use crate::state::control_tree::walk;
use crate::state::palette::{PaletteAction, Panel, RevealTarget, Revealed};
use crate::state::tools::{self, RevealKey};
use crate::view;
use iced::{Subscription, Task, widget::operation};
use luxforge_core::{Control, ModuleLayout};
use serde_json::{Value, json};
use std::time::Duration;

/// How long a revealed section or control stays marked.
const REVEAL_MARK: Duration = Duration::from_millis(1600);

impl Editor {
    /// One command palette message.
    pub(super) fn palette_update(&mut self, message: PaletteMessage) -> Task<Message> {
        match message {
            PaletteMessage::Open => {
                self.palette.open = true;
                self.palette.query.clear();
                self.palette.selected = 0;
                // The palette lists one entry per export preset, as the API lists them now.
                self.list_export_presets();
                return operation::focus(view::palette::QUERY_ID);
            }
            PaletteMessage::Close => self.palette.open = false,
            PaletteMessage::Query(query) => {
                self.palette.query = query;
                self.palette.selected = 0;
            }
            PaletteMessage::Move(delta) => {
                let last = self.workspace.palette.entries.len().saturating_sub(1);
                let moved = self.palette.selected as i64 + i64::from(delta);
                self.palette.selected = moved.clamp(0, last as i64) as usize;
            }
            PaletteMessage::Run => {
                let chosen = self
                    .workspace
                    .palette
                    .entries
                    .get(self.palette.selected)
                    .map(|entry| entry.action.clone());
                self.palette.open = false;
                return match chosen {
                    Some(PaletteAction::Reveal(target)) => self.reveal(target),
                    Some(PaletteAction::Run { action, preset }) => {
                        self.dispatch(Message::Action(ActionMessage::Run { action, preset }))
                    }
                    Some(PaletteAction::Mode(mode)) => {
                        self.dispatch(Message::View(ViewMessage::SetMode(mode)))
                    }
                    Some(PaletteAction::TogglePanel(panel)) => {
                        self.dispatch(Message::View(ViewMessage::TogglePanel(panel)))
                    }
                    Some(PaletteAction::TogglePerformance) => {
                        self.dispatch(Message::Performance(PerformanceMessage::Toggle))
                    }
                    Some(PaletteAction::ToggleThirds) => {
                        self.dispatch(Message::View(ViewMessage::ToggleThirds))
                    }
                    Some(PaletteAction::ToggleInformation) => {
                        self.dispatch(Message::View(ViewMessage::ToggleInformation))
                    }
                    Some(PaletteAction::ToggleReference) => {
                        self.dispatch(Message::View(ViewMessage::ToggleReference))
                    }
                    Some(PaletteAction::ProofChoose) => self.dispatch(Message::Export(
                        ExportMessage::Proof(super::proof::ProofMessage::Choose),
                    )),
                    Some(PaletteAction::ProofPaper) => self.dispatch(Message::Export(
                        ExportMessage::Proof(super::proof::ProofMessage::Paper),
                    )),
                    Some(PaletteAction::ProofStop) => self.dispatch(Message::Export(
                        ExportMessage::Proof(super::proof::ProofMessage::Stop),
                    )),
                    Some(PaletteAction::Fit) => self.dispatch(Message::View(ViewMessage::Fit)),
                    Some(PaletteAction::HundredPercent) => {
                        self.dispatch(Message::View(ViewMessage::HundredPercent))
                    }
                    Some(PaletteAction::Host(command)) => self.dispatch(command.message()),
                    Some(PaletteAction::Undo) => {
                        self.dispatch(Message::History(HistoryMessage::Undo))
                    }
                    Some(PaletteAction::Redo) => {
                        self.dispatch(Message::History(HistoryMessage::Redo))
                    }
                    Some(PaletteAction::ReturnCurrent) => {
                        self.dispatch(Message::History(HistoryMessage::ReturnCurrent))
                    }
                    Some(PaletteAction::Restore) => {
                        self.dispatch(Message::History(HistoryMessage::Restore))
                    }
                    Some(PaletteAction::Compare) => {
                        self.dispatch(Message::History(HistoryMessage::CompareToggle))
                    }
                    Some(PaletteAction::Export { reference }) => {
                        self.dispatch(Message::Export(ExportMessage::OpenSheet { reference }))
                    }
                    Some(PaletteAction::ExportAgain) => {
                        self.dispatch(Message::Export(ExportMessage::Again))
                    }
                    Some(PaletteAction::ExportWithPreset(preset_id)) => {
                        self.dispatch(Message::Export(ExportMessage::WithPreset(preset_id)))
                    }
                    Some(PaletteAction::Settings(tab)) => {
                        self.dispatch(Message::Settings(SettingsMessage::Open(tab)))
                    }
                    Some(PaletteAction::Theme(id)) => {
                        self.dispatch(Message::Theme(ThemeMessage::Choose(id)))
                    }
                    Some(PaletteAction::CheckForUpdates) => self.dispatch(Message::Update(
                        crate::app::message::update::UpdateMessage::Check,
                    )),
                    Some(PaletteAction::Customize(toolset)) => {
                        self.dispatch(Message::Modules(ModulesMessage::Customize {
                            toolset,
                            module: None,
                        }))
                    }
                    Some(PaletteAction::SetEnabled { module, enabled }) => {
                        self.dispatch(Message::Modules(ModulesMessage::SetEnabled {
                            module,
                            enabled,
                        }))
                    }
                    None => Task::none(),
                };
            }
            PaletteMessage::RunIndex(index) => {
                self.palette.selected = index;
                return self.dispatch(Message::Palette(PaletteMessage::Run));
            }
            PaletteMessage::Unmark(sequence) => {
                if self
                    .palette
                    .revealed
                    .as_ref()
                    .is_some_and(|revealed| revealed.sequence == sequence)
                {
                    self.palette.revealed = None;
                }
            }
        }
        Task::none()
    }

    /// Open the target's section and collapse every other, open the groups and the tab that hold
    /// its control, show the tools panel if it is hidden, and mark the target for a moment. Every
    /// change is this client's view state, exactly what clicking the headers and the tab would set;
    /// the panel scrolls to the target in [`after_derive`] once it is drawn, and [`subscription`]
    /// ends the mark.
    fn reveal(&mut self, target: RevealTarget) -> Task<Message> {
        let mut views: Vec<Value> = Vec::new();
        for module in &self.modules {
            self.controls
                .expanded
                .insert(module.id.clone(), module.id == target.module_id);
        }
        if let (Some((path, key)), Some(module)) = (
            &target.control,
            tools::module_of(&self.modules, &target.module_id),
        ) {
            // The groups holding the control, and a revealed group itself.
            let groups = match key {
                RevealKey::Group(_) => path.len(),
                RevealKey::Field(_) => path.len().saturating_sub(1),
            };
            for depth in 1..=groups {
                self.controls
                    .ui
                    .group_expanded
                    .insert(tools::group_key(&module.id, &path[..depth]), true);
            }
            // Every tab row on the way shows the tab that holds the control: the module's own row
            // and any nested group's, selected through the session as a click on the tab would.
            let mut controls = &module.controls[..];
            let mut layout = module.layout;
            let mut row: Option<String> = None;
            for index in path.iter().take(groups) {
                let Some(control) = controls.get(*index) else {
                    break;
                };
                if layout == ModuleLayout::Tabs
                    && let Some(tab) = control.tab_id()
                {
                    views.push(json!(luxforge_core::ViewSelection {
                        module: module.id.clone(),
                        group: row.clone(),
                        view: tab.to_owned(),
                    }));
                }
                (row, layout) = match control {
                    Control::Group(group) => (group.id.clone(), group.layout),
                    Control::View(_) => (None, ModuleLayout::Stacked),
                    _ => break,
                };
                controls = control.children();
            }
        }
        // A region slider is under its curve's first channel, the one it shapes.
        if let Some((_, RevealKey::Field((action, parameter)))) = &target.control {
            let curve = self.modules.iter().find_map(|module| {
                walk(&module.controls).find_map(|control| match control {
                    Control::Curve(curve)
                        if &curve.action == action
                            && curve.regions.as_ref().is_some_and(|regions| {
                                regions.parameters().any(|name| name == parameter)
                            }) =>
                    {
                        Some((
                            curve.action.clone(),
                            curve.channels.first()?.parameter.clone(),
                        ))
                    }
                    _ => None,
                })
            });
            if let Some(key) = curve {
                let curve = self.controls.ui.curve_mut(key);
                if curve.channel != 0 {
                    (curve.channel, curve.point) = (0, None);
                }
            }
        }
        let views = if views.is_empty() {
            Task::none()
        } else {
            crate::app::tasks::workspace_task(
                self.owner.clone(),
                self.client,
                json!({ "views": views }),
            )
        };
        self.palette.reveal_sequence += 1;
        self.palette.revealed = Some(Revealed {
            target,
            sequence: self.palette.reveal_sequence,
            scrolled: false,
        });
        if self.session.workspace.tools_panel {
            views
        } else {
            Task::batch([
                views,
                self.dispatch(Message::View(ViewMessage::TogglePanel(Panel::Tools))),
            ])
        }
    }
}

/// After the screen is derived: scroll the tools panel to a reveal's target once the panel draws
/// it. The scroll is measured on the laid-out panel, so it runs as a widget operation after this
/// update's view is built.
pub(super) fn after_derive(editor: &mut Editor) -> Task<Message> {
    if !editor.workspace.title.tools_panel_open {
        return Task::none();
    }
    match editor.palette.revealed.as_mut() {
        Some(revealed) if !revealed.scrolled => {
            revealed.scrolled = true;
            view::tools_panel::scroll_to_revealed()
        }
        _ => Task::none(),
    }
}

/// The mark's timeout, only while a reveal is marked. It is keyed by the reveal's sequence, so a
/// newer reveal starts its own full timeout rather than inheriting the older one's.
pub(super) fn subscription(editor: &Editor) -> Subscription<Message> {
    let Some(revealed) = &editor.palette.revealed else {
        return Subscription::none();
    };
    iced::time::every(REVEAL_MARK)
        .with(revealed.sequence)
        .map(|(sequence, _)| Message::Palette(PaletteMessage::Unmark(sequence)))
}

//! Lines drawn on the photograph for a module's action
//! ([`luxforge_core::CanvasInteraction::DrawLines`]): what is drawn, the content map it is placed
//! through, and the one commit each change makes once there are enough lines.
//!
//! The lines live on the content, so they stay on what they were drawn along while the correction
//! moves it under them. They are this desktop's alone and go when the mode does.
use super::{
    Editor,
    draft::GestureId,
    gesture::Starting,
    message::{Message, pointer::PointerMessage},
    outcome::Outcome,
    tasks::transform_task_to,
};
use crate::{brush::ContentMap, state::tools};
use iced::Task;
use luxforge_core::{AssetId, EntryId, MappingDescriptor};
use serde_json::{Map, json};

/// A line's two ends, as fractions of the content stage's width and height.
pub(crate) type Ends = [[f64; 2]; 2];

/// The lines of the mode on screen.
#[derive(Debug)]
pub(crate) struct DrawnLines {
    asset: AssetId,
    mode: String,
    lines: Vec<Ends>,
    /// The lines changed since the action last ran.
    changed: bool,
    map: Option<ContentMap>,
    /// The entry the map was asked for, and the question while it is out.
    entry: Option<EntryId>,
    request: Option<GestureId>,
}

/// What the lines' canvas is drawn from.
#[derive(Clone, Copy)]
pub(crate) struct LinesData<'a> {
    pub(crate) map: &'a ContentMap,
    pub(crate) lines: &'a [Ends],
    /// The map is the shown photograph's, so a press can be placed.
    pub(crate) placed: bool,
}

/// The action of the mode on screen, its parameter and how many lines it takes.
struct Target {
    action: String,
    parameter: String,
    least: usize,
    most: usize,
}

impl Editor {
    fn lines_target(&self) -> Option<Target> {
        match tools::canvas_pick(&self.modules, &self.session.workspace.mode)? {
            tools::CanvasPick::Lines {
                action,
                lines,
                least,
                most,
            } => Some(Target {
                action: action.to_owned(),
                parameter: lines.to_owned(),
                least,
                most,
            }),
            _ => None,
        }
    }

    /// A line was drawn, or one end of line `replaces` was put elsewhere.
    pub(super) fn line_drawn(&mut self, replaces: Option<usize>, ends: Ends) -> Task<Message> {
        let Some(target) = self.lines_target() else {
            return Task::none();
        };
        let Some(drawn) = &mut self.controls.lines else {
            return Task::none();
        };
        match replaces {
            Some(index) => match drawn.lines.get_mut(index) {
                Some(line) => *line = ends,
                None => return Task::none(),
            },
            None if drawn.lines.len() == target.most => {
                self.status.text = format!(
                    "{} lines at most; right-click one to remove it",
                    target.most
                );
                self.outcome(Outcome::PickEnded);
                return Task::none();
            }
            None => drawn.lines.push(ends),
        }
        self.lines_changed(&target)
    }

    pub(super) fn line_removed(&mut self, index: usize) -> Task<Message> {
        let Some(target) = self.lines_target() else {
            return Task::none();
        };
        match &mut self.controls.lines {
            Some(drawn) if index < drawn.lines.len() => drawn.lines.remove(index),
            _ => return Task::none(),
        };
        self.lines_changed(&target)
    }

    /// Too few lines ask for nothing, and what an earlier set made of the photograph stays.
    fn lines_changed(&mut self, target: &Target) -> Task<Message> {
        let Some(drawn) = &mut self.controls.lines else {
            return Task::none();
        };
        let count = drawn.lines.len();
        drawn.changed = count >= target.least;
        self.event("canvas_lines", || json!({"lines": count}));
        if count < target.least {
            let more = target.least - count;
            self.status.text = format!("Draw {more} more line{}", if more == 1 { "" } else { "s" });
            self.outcome(Outcome::PickEnded);
            return Task::none();
        }
        self.submit_lines()
    }

    /// Commit the changed lines once nothing else is in flight; the next update tries again.
    fn submit_lines(&mut self) -> Task<Message> {
        if self.busy
            || !self
                .controls
                .lines
                .as_ref()
                .is_some_and(|drawn| drawn.changed)
        {
            return Task::none();
        }
        let Some(target) = self.lines_target() else {
            return Task::none();
        };
        let Some(drawn) = &mut self.controls.lines else {
            return Task::none();
        };
        drawn.changed = false;
        let ends: Vec<[f64; 2]> = drawn.lines.iter().flatten().copied().collect();
        if let Some(reason) = self.gesture_refusal(Starting::Pick) {
            self.status.text = reason;
            self.outcome(Outcome::PickEnded);
            return Task::none();
        }
        let fields = Map::from_iter([(target.parameter, json!(ends))]);
        match self.request(&target.action, &fields) {
            Ok((method, request)) => {
                self.outcome(Outcome::PickCommitting);
                self.command(method, request)
            }
            Err(message) => {
                self.status.text = message;
                self.outcome(Outcome::PickEnded);
                Task::none()
            }
        }
    }

    /// After every message: the lines go with their mode and photograph, the map follows the entry
    /// on screen, and lines that waited for a request in flight are sent.
    pub(super) fn follow_lines(&mut self) -> Task<Message> {
        let asset = self
            .document
            .state
            .as_ref()
            .map(|state| state.asset.id.clone());
        let mode = &self.session.workspace.mode;
        let Some(asset) = asset.filter(|_| self.lines_target().is_some()) else {
            self.controls.lines = None;
            return Task::none();
        };
        if !self
            .controls
            .lines
            .as_ref()
            .is_some_and(|drawn| drawn.asset == asset && &drawn.mode == mode)
        {
            self.controls.lines = Some(DrawnLines {
                asset: asset.clone(),
                mode: mode.clone(),
                lines: Vec::new(),
                changed: false,
                map: None,
                entry: None,
                request: None,
            });
        }
        let entry = self.displayed_entry();
        let mut tasks = Vec::new();
        if self
            .controls
            .lines
            .as_ref()
            .is_some_and(|drawn| drawn.entry != entry)
        {
            let id = self.next_gesture();
            if let Some(drawn) = &mut self.controls.lines {
                drawn.entry = entry.clone();
                drawn.request = Some(id);
            }
            tasks.push(transform_task_to(
                self.owner.clone(),
                self.client,
                id,
                asset,
                entry,
                |id, result| Message::Pointer(PointerMessage::LinesPlaced(id, result)),
            ));
        }
        tasks.push(self.submit_lines());
        Task::batch(tasks)
    }

    pub(super) fn lines_placed(
        &mut self,
        id: GestureId,
        result: Result<MappingDescriptor, String>,
    ) {
        let Some(drawn) = self
            .controls
            .lines
            .as_mut()
            .filter(|drawn| drawn.request == Some(id))
        else {
            return;
        };
        drawn.request = None;
        match result {
            Ok(map) => drawn.map = ContentMap::from_descriptor(map),
            Err(error) => {
                drawn.map = None;
                self.status.text = format!("Drawing unavailable: {error}");
            }
        }
    }

    /// The lines over the photograph. A slider's draft moves the picture and not the map, so they
    /// stand aside until it ends.
    pub(crate) fn lines_canvas(&self) -> Option<LinesData<'_>> {
        let drawn = self.controls.lines.as_ref()?;
        if self.drafting_control().is_some() {
            return None;
        }
        Some(LinesData {
            map: drawn.map.as_ref()?,
            lines: &drawn.lines,
            placed: drawn.request.is_none(),
        })
    }

    /// The line a scripted drag between two pixels of the frame draws.
    pub(super) fn scripted_line(&self, from: [u32; 2], to: [u32; 2]) -> Option<Ends> {
        let data = self.lines_canvas().filter(|data| data.placed)?;
        let place = |[x, y]: [u32; 2]| {
            data.map
                .to_content(f64::from(x) + 0.5, f64::from(y) + 0.5)
                .map(|(x, y)| [x, y])
        };
        Some([place(from)?, place(to)?])
    }

    /// Whether the mode on screen takes drawn lines.
    pub(super) fn draws_lines(&self) -> bool {
        self.lines_target().is_some()
    }

    #[cfg(test)]
    pub(super) fn drawn_lines(&self) -> Vec<Ends> {
        self.controls
            .lines
            .as_ref()
            .map(|drawn| drawn.lines.clone())
            .unwrap_or_default()
    }
}

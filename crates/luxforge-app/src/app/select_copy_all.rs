//! Copy all to folder… ([connected cameras](../../../../docs/design/connected-cameras.md#copying-everything-to-a-folder)):
//! the title bar's and the connection notice's button opens the native folder dialog, and the folder
//! it chose is sent to `device.sync`, or `card.sync` for a card, in an owner task, as any client
//! sends it, with the selection or the view as its `targets` when the button offered those. The
//! job's progress is the activity board's, its Cancel `job.cancel`, and its end reaches the desktop through its own
//! `job.wait` reader (`app/long_work.rs`), so the notice comes even when the window was hidden.
use crate::app::{
    Editor,
    message::{Message, select::SelectMessage},
    tasks::{call, owner_task},
};
use crate::state::{
    select::Connected,
    select_copy_all::{CopyAll, Narrowed, copy_request, dialog_title, ended, refused},
};
use iced::Task;
use luxforge_core::{ClientId, OwnerHandle, catalog_types::SyncTargets};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Send [`copy_request`]: its job.
pub(crate) fn copy_all_now(
    owner: &OwnerHandle,
    client: ClientId,
    source: &Connected,
    folder: &Path,
    targets: Option<&SyncTargets>,
) -> Result<String, String> {
    let (method, params) = copy_request(source, folder, targets);
    let (started, _) = call(owner, client, method, params)?;
    started["job_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{method} answered no job: {started}"))
}

impl Editor {
    /// The native folder dialog, for where `source`'s files go.
    pub(super) fn choose_copy_folder(
        &mut self,
        source: Connected,
        name: String,
        narrowed: Option<Narrowed>,
    ) -> Task<Message> {
        if self.view_state.picker_open || self.evidence.is_some() {
            return Task::none();
        }
        self.view_state.picker_open = true;
        let title = dialog_title(&name, narrowed.as_ref());
        Task::perform(
            async move {
                rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().to_path_buf())
            },
            move |folder| {
                Message::Select(SelectMessage::CopyAllPicked {
                    source: source.clone(),
                    name: name.clone(),
                    narrowed: narrowed.clone(),
                    folder,
                })
            },
        )
    }

    /// Send the copy into the folder the dialog chose. Choosing one answers the notice that offered
    /// its source.
    pub(super) fn copy_all(
        &mut self,
        source: Connected,
        name: String,
        narrowed: Option<Narrowed>,
        folder: PathBuf,
    ) -> Task<Message> {
        let state = &mut self.select.state;
        if state.copying.contains_key(&source) {
            return Task::none();
        }
        if state.card_notice.as_ref() == Some(&source) {
            state.card_notice = None;
        }
        state.copied = None;
        state.copying.insert(
            source.clone(),
            CopyAll {
                name,
                folder: folder.clone(),
                job: None,
            },
        );
        let (owner, client) = (self.owner.clone(), self.client);
        let asked = source.clone();
        owner_task(
            move || {
                let targets = narrowed.as_ref().map(|narrowed| &narrowed.targets);
                copy_all_now(&owner, client, &asked, &folder, targets)
            },
            move |result| {
                Message::Select(SelectMessage::CopyAllStarted {
                    source: source.clone(),
                    result,
                })
            },
        )
    }

    pub(super) fn copy_all_started(&mut self, source: Connected, result: Result<String, String>) {
        let state = &mut self.select.state;
        match result {
            Ok(job) => {
                if let Some(copy) = state.copying.get_mut(&source) {
                    copy.job = Some(job);
                }
            }
            Err(error) => {
                if let Some(copy) = state.copying.remove(&source) {
                    state.copied = Some(refused(&copy, &error));
                }
            }
        }
    }

    pub(super) fn copy_all_ended(&mut self, job: &str, result: Result<Value, String>) {
        let state = &mut self.select.state;
        let source = state
            .copying
            .iter()
            .find(|(_, copy)| copy.job.as_deref() == Some(job))
            .map(|(source, _)| source.clone());
        if let Some(copy) = source.and_then(|source| state.copying.remove(&source)) {
            state.copied = Some(ended(&copy, &result));
        }
    }
}

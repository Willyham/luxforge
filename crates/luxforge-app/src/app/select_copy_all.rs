//! Copy all to folder… ([connected cameras](../../../../docs/design/connected-cameras.md#copying-everything-to-a-folder)):
//! the title bar's and the connection notice's button opens the native folder dialog, and the folder
//! it chose is sent to `device.sync` in an owner task, as any client sends it, with the selection or
//! the view as its `targets` when the button offered those. The job's progress is
//! the activity board's, its Cancel `job.cancel`, and its end reaches the desktop through its own
//! `job.wait` reader (`app/long_work.rs`), so the notice comes even when the window was hidden.
use crate::app::{
    Editor,
    message::{Message, select::SelectMessage},
    tasks::{call, owner_task},
};
use crate::state::{
    select::Connected,
    select_copy_all::{CopyAll, Narrowed, dialog_title, ended, refused},
};
use iced::Task;
use luxforge_core::{
    ClientId, OwnerHandle,
    catalog_types::{DeviceKey, SyncTargets},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Ask for `device.sync` of everything on `device`, or of `targets`, into `folder`: its job.
pub(crate) fn copy_all_now(
    owner: &OwnerHandle,
    client: ClientId,
    device: DeviceKey,
    folder: &Path,
    targets: Option<&SyncTargets>,
) -> Result<String, String> {
    let mut params = json!({"device_id": device, "folder": folder});
    if let Some(targets) = targets {
        params["targets"] = json!(targets);
    }
    let (started, _) = call(owner, client, "device.sync", params)?;
    started["job_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("device.sync answered no job: {started}"))
}

impl Editor {
    /// The native folder dialog, for where `device`'s files go.
    pub(super) fn choose_copy_folder(
        &mut self,
        device: DeviceKey,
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
                    device_id: device,
                    name: name.clone(),
                    narrowed: narrowed.clone(),
                    folder,
                })
            },
        )
    }

    /// Send `device.sync` for the folder the dialog chose. Choosing one answers the notice that
    /// offered the device.
    pub(super) fn copy_all(
        &mut self,
        device: DeviceKey,
        name: String,
        narrowed: Option<Narrowed>,
        folder: PathBuf,
    ) -> Task<Message> {
        let state = &mut self.select.state;
        if state.copying.contains_key(&device) {
            return Task::none();
        }
        if state.card_notice == Some(Connected::Device(device)) {
            state.card_notice = None;
        }
        state.copied = None;
        state.copying.insert(
            device,
            CopyAll {
                name,
                folder: folder.clone(),
                job: None,
            },
        );
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || {
                let targets = narrowed.as_ref().map(|narrowed| &narrowed.targets);
                copy_all_now(&owner, client, device, &folder, targets)
            },
            move |result| {
                Message::Select(SelectMessage::CopyAllStarted {
                    device_id: device,
                    result,
                })
            },
        )
    }

    pub(super) fn copy_all_started(&mut self, device: DeviceKey, result: Result<String, String>) {
        let state = &mut self.select.state;
        match result {
            Ok(job) => {
                if let Some(copy) = state.copying.get_mut(&device) {
                    copy.job = Some(job);
                }
            }
            Err(error) => {
                if let Some(copy) = state.copying.remove(&device) {
                    state.copied = Some(refused(&copy, &error));
                }
            }
        }
    }

    pub(super) fn copy_all_ended(&mut self, job: &str, result: Result<Value, String>) {
        let state = &mut self.select.state;
        let device = state
            .copying
            .iter()
            .find(|(_, copy)| copy.job.as_deref() == Some(job))
            .map(|(device, _)| *device);
        if let Some(copy) = device.and_then(|device| state.copying.remove(&device)) {
            state.copied = Some(ended(&copy, &result));
        }
    }
}

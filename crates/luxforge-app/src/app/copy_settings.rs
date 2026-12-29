//! Settings capture runs off the update loop; every paste follows the shared command path.
use super::{
    Editor,
    message::{Message, copy_settings::CopySettingsMessage as C, develop::DevelopMessage},
    tasks::{call, owner_task, request},
};
use crate::state::{
    copy_settings::{
        Chooser, Clipboard, Confirmation, CopyModel, Group, Source, Targets, part_checked, part_id,
        source_name,
    },
    presets::{PresetForm, settings_groups},
    select::{SelectionModel, Shown},
    select_catalog::BatchKind,
};
use iced::Task;
use luxforge_core::{
    ClientId, EditorState, GroupState, OwnerHandle, PastePart, SettingsGroups, SettingsOrigin,
    SourceTag, catalog_types::RowItem,
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

fn message(value: C) -> Message {
    Message::CopySettings(value)
}

fn read_source(
    owner: &OwnerHandle,
    client: ClientId,
    mut source: Source,
) -> Result<(Source, luxforge_core::SourceTag), String> {
    let (value, _) = call(
        owner,
        client,
        "asset.state",
        json!({"asset_id": source.asset}),
    )?;
    let state: EditorState = serde_json::from_value(value).map_err(|error| error.to_string())?;
    source.entry = Some(source.entry.unwrap_or(state.current_entry.id));
    if source.name.is_empty() {
        source.name = state
            .asset
            .locator
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    Ok((source, state.asset.source.tag()))
}

/// Copy: the checked groups captured by identity from the source's entry, read when Copy runs.
pub(crate) fn capture_now(
    owner: &OwnerHandle,
    client: ClientId,
    source: Source,
    groups: &SettingsGroups,
    form: &PresetForm,
) -> Result<Arc<Clipboard>, String> {
    let ids = form.capture_ids(groups);
    let (source, kind) = read_source(owner, client, source)?;
    let mut parts: Vec<_> = PastePart::ALL
        .into_iter()
        .filter(|part| part_checked(form, *part))
        .collect();
    if parts.contains(&PastePart::Masks) {
        // A photograph without masks has none to bring, however the last choice stood.
        let answer = groups_of(owner, client, &source)?;
        parts.retain(|part| {
            *part != PastePart::Masks
                || answer
                    .parts
                    .iter()
                    .any(|held| held.part == *part && held.custom)
        });
    }
    if ids.is_empty() && parts.is_empty() {
        return Err("Choose at least one group of settings".into());
    }
    let params = json!({"asset_id": source.asset, "entry_id": source.entry, "groups": ids});
    let settings = if ids.is_empty() {
        serde_json::Map::new()
    } else {
        let (captured, _) = call(owner, client, "preset.capture", params.clone())?;
        captured["settings"]
            .as_object()
            .ok_or("Capture returned no settings")?
            .clone()
    };
    Ok(Arc::new(Clipboard {
        capture: json!({"method":"preset.capture", "params":params}),
        parts,
        source,
        kind,
        settings,
        groups: groups
            .groups
            .iter()
            .filter(|group| ids.contains(&group.id))
            .cloned()
            .collect(),
        copied_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    }))
}

/// `preset.groups` of the source's entry.
fn groups_of(
    owner: &OwnerHandle,
    client: ClientId,
    source: &Source,
) -> Result<SettingsGroups, String> {
    let (answer, _) = call(
        owner,
        client,
        "preset.groups",
        json!({"asset_id": source.asset, "entry_id": source.entry}),
    )?;
    serde_json::from_value(answer).map_err(|error| error.to_string())
}

/// The chooser: one `preset.groups` read of the source's entry, which says for every group whether
/// it is Custom or Original there, or why capture refuses it. A refused group starts unchecked.
pub(crate) fn inspect_now(
    owner: &OwnerHandle,
    client: ClientId,
    source: Source,
    mut form: PresetForm,
) -> Result<Chooser, String> {
    let (resolved, kind) = read_source(owner, client, source.clone())?;
    let answer = groups_of(owner, client, &resolved)?;
    let rows = answer
        .groups
        .into_iter()
        .map(|group| {
            let reason = group.reason.clone().or_else(|| group.unavailable.clone());
            if reason.is_some() {
                form.checked.insert(group.id.clone(), false);
            }
            Group {
                custom: group.state == Some(GroupState::Custom),
                reason,
                group,
            }
        })
        .collect();
    Ok(Chooser {
        source,
        inspected_entry: resolved.entry.unwrap(),
        kind,
        groups: rows,
        parts: answer.parts,
        form,
    })
}

impl Editor {
    pub(crate) fn copy_source(&self) -> Result<Source, String> {
        if self.view_state.copy_settings.pending {
            return Err("Waiting for the settings capture".into());
        }
        if self.select.state.shown == Shown::Select {
            if !self.select.state.over_catalog() {
                return Err("Only developed photos have settings".into());
            }
            let selection = SelectionModel::of(&self.session.browse, self.select.state.revision());
            let row = selection
                .active
                .and_then(|position| self.select.state.rows.row(position))
                .ok_or("Select a photo first")?;
            return match &row.item {
                RowItem::Photo { asset_id } => Ok(Source {
                    asset: asset_id.clone(),
                    entry: None,
                    name: row.file_name.clone(),
                }),
                _ => Err("Only developed photos have settings".into()),
            };
        }
        let state = self.document.state.as_ref().ok_or("No photo is open")?;
        if self.busy {
            return Err(crate::state::IN_FLIGHT.into());
        }
        let entry = self
            .displayed_entry()
            .ok_or("No history entry is displayed")?;
        Ok(Source {
            asset: state.asset.id.clone(),
            entry: (entry != state.current_entry.id).then_some(entry),
            name: state
                .asset
                .locator
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        })
    }

    pub(crate) fn paste_targets(&self) -> Targets {
        if self.select.state.shown == Shown::Select {
            let selection = SelectionModel::of(&self.session.browse, self.select.state.revision());
            Targets::Selection {
                revision: self.session.browse.revision,
                ranges: selection.ranges,
                count: selection.count,
            }
        } else {
            Targets::Assets(
                // The strip's selection; the open photograph alone when none of the strip's is
                // selected, as when it is not in the Develop folder.
                self.develop
                    .state
                    .strip
                    .as_ref()
                    .map(|strip| strip.selected_assets())
                    .filter(|selected| !selected.is_empty())
                    .unwrap_or_else(|| {
                        self.document
                            .state
                            .as_ref()
                            .map(|state| vec![state.asset.id.clone()])
                            .unwrap_or_default()
                    }),
            )
        }
    }

    pub(crate) fn paste_refusal(&self, previous: bool) -> Option<String> {
        if self.view_state.copy_settings.pending {
            return Some("Waiting for the settings capture".into());
        }
        if self.view_state.copy_settings.batch_pending {
            return Some("Waiting for the settings request".into());
        }
        if previous
            && (self.select.state.shown == Shown::Select
                || self.view_state.copy_settings.previous.is_none())
        {
            return Some("No previous photo in this window".into());
        }
        if !previous && self.view_state.copy_settings.clipboard.is_none() {
            return Some(format!(
                "Nothing copied yet · Copy settings {}",
                crate::state::host_commands::HostCommand::CopySettingsChoosing.glyphs()
            ));
        }
        if let Some(batch) = self.select.state.catalog.running() {
            return Some(format!("Waiting for the batch: {}", batch.running()));
        }
        if self.select.state.shown == Shown::Select {
            return self.batch_refusal();
        }
        // The open photograph's refusal (a historical preview, a gesture) belongs to a paste into
        // it alone; a batch simply skips a photograph it cannot write and reports it.
        if self.paste_targets().count() > 1 {
            return None;
        }
        self.action_refusal("apply-settings")
    }

    pub(crate) fn copy_model(&self) -> CopyModel {
        CopyModel {
            reference: self
                .session
                .workspace
                .reference
                .as_ref()
                .map(|photo| photo.asset_id.clone()),
            menu: self
                .view_state
                .copy_settings
                .cell_menu
                .and_then(|(index, at)| {
                    let set = self.develop.state.strip.as_ref()?;
                    let photo = set.photo(index)?;
                    let source = Source {
                        asset: photo.asset_id.clone(),
                        entry: None,
                        name: photo.name.clone(),
                    };
                    let targets = Targets::Assets(if set.selected(index) {
                        set.selected_assets()
                    } else {
                        vec![photo.asset_id.clone()]
                    });
                    let at = (
                        at.0.min(
                            (self.view_state.window.0 - luxforge_ui::theme::MENU_WIDTH).max(0.0),
                        ),
                        at.1.min(self.view_state.window.1),
                    );
                    Some((at, source, targets))
                }),
            report: self
                .select
                .state
                .catalog
                .report
                .then(|| {
                    crate::state::select_catalog::sheet(
                        &self.select.state,
                        &SelectionModel::of(&self.session.browse, self.select.state.revision()),
                    )
                })
                .flatten(),
            batch_report: self
                .select
                .state
                .catalog
                .batch
                .as_ref()
                .is_some_and(|batch| {
                    matches!(
                        batch.end,
                        Some(crate::state::select_catalog::BatchEnd::Done(_))
                    )
                }),
            state: self.view_state.copy_settings.clone(),
            copy_refusal: self.copy_source().err(),
            paste_refusal: self.paste_refusal(false),
            previous_refusal: self.paste_refusal(true),
            targets: if self.select.state.shown == Shown::Select {
                self.session.browse.selection.count as usize
            } else {
                self.develop
                    .state
                    .strip
                    .as_ref()
                    .map(|strip| strip.selected_count())
                    .filter(|count| *count > 0)
                    .unwrap_or(usize::from(self.document.state.is_some()))
            },
        }
    }

    pub(crate) fn copy_settings_update(&mut self, event: C) -> Task<Message> {
        match event {
            C::BatchStarted {
                kind,
                params,
                count,
                names,
                result,
            } => {
                self.view_state.copy_settings.batch_pending = false;
                return self.adopt_batch_start(kind, params, count, names, result);
            }
            C::Copy { choose, source } => {
                self.view_state.copy_settings.cell_menu = None;
                self.select.state.catalog.context_at = None;
                self.select.state.catalog.menu = None;
                let source = match source.map(Ok).unwrap_or_else(|| self.copy_source()) {
                    Ok(source) => source,
                    Err(reason) => {
                        self.status.text = reason;
                        return Task::none();
                    }
                };
                return self.capture_settings(source, choose, false, None);
            }
            C::Chosen => {
                let Some(chooser) = self.view_state.copy_settings.chooser.clone() else {
                    return Task::none();
                };
                return self.capture_settings(chooser.source, false, false, Some(chooser.form));
            }
            C::Previous => {
                if let Some(reason) = self.paste_refusal(true) {
                    self.status.text = reason;
                    return Task::none();
                }
                if let Some(mut source) = self.view_state.copy_settings.previous.clone() {
                    source.entry = None;
                    self.view_state.copy_settings.previous_target = self
                        .document
                        .state
                        .as_ref()
                        .map(|state| state.asset.id.clone());
                    return self.capture_settings(source, false, true, None);
                }
            }
            C::Check { id, checked } => {
                if let Some(chooser) = &mut self.view_state.copy_settings.chooser
                    && (chooser
                        .groups
                        .iter()
                        .any(|group| group.group.id == id && group.reason.is_none())
                        || chooser.parts.iter().any(|part| part_id(part.part) == id))
                {
                    chooser.form.checked.insert(id, checked);
                }
            }
            C::CheckMany {
                module,
                edited,
                checked,
            } => {
                if let Some(chooser) = &mut self.view_state.copy_settings.chooser {
                    // All means every setting; None clears what was asked for beside them too.
                    if module.is_none() && !checked {
                        for part in &chooser.parts {
                            chooser.form.checked.insert(part_id(part.part), false);
                        }
                    }
                    for group in &chooser.groups {
                        if module
                            .as_ref()
                            .is_none_or(|module| &group.group.module_title == module)
                        {
                            chooser.form.checked.insert(
                                group.group.id.clone(),
                                group.reason.is_none() && checked && (!edited || group.custom),
                            );
                        }
                    }
                }
            }
            C::CopyReport => {
                if let Some(crate::state::select_catalog::BatchEnd::Done(report)) = self
                    .select
                    .state
                    .catalog
                    .batch
                    .as_ref()
                    .and_then(|batch| batch.end.as_ref())
                {
                    return iced::clipboard::write(
                        serde_json::to_string_pretty(report).unwrap_or_default(),
                    );
                }
            }
            C::Cancel => {
                self.select.state.catalog.report = false;
                let state = &mut self.view_state.copy_settings;
                state.serial += 1;
                state.pending = false;
                state.cell_menu = None;
                state.chooser = None;
                state.confirm = None;
            }
            C::Inspected { serial, result } => {
                if serial != self.view_state.copy_settings.serial {
                    return Task::none();
                }
                self.view_state.copy_settings.pending = false;
                match result {
                    Ok(chooser) => self.view_state.copy_settings.chooser = Some(chooser),
                    Err(reason) => self.status.text = reason,
                }
            }
            C::Captured {
                serial,
                result,
                previous,
            } => {
                if serial != self.view_state.copy_settings.serial {
                    return Task::none();
                }
                self.view_state.copy_settings.pending = false;
                match result {
                    Ok(clipboard) => {
                        self.usage_interaction(
                            if previous {
                                luxforge_core::usage::Feature::SettingsPastePrevious
                            } else {
                                luxforge_core::usage::Feature::SettingsCopy
                            },
                            true,
                        );
                        if previous {
                            let target = self.view_state.copy_settings.previous_target.take();
                            if self.document.state.as_ref().map(|state| &state.asset.id)
                                != target.as_ref()
                            {
                                self.status.text =
                                    "Photo changed before Paste from previous finished".into();
                                return Task::none();
                            }
                            return self.paste_single(&clipboard);
                        }
                        if let Some(chooser) = self.view_state.copy_settings.chooser.take() {
                            self.view_state.copy_settings.remembered = chooser.form.checked;
                        }
                        self.view_state.copy_settings.request = Some(clipboard.capture.clone());
                        self.status.text = format!(
                            "Copied {} group{} from {} · Paste {}",
                            clipboard.total(),
                            if clipboard.total() == 1 { "" } else { "s" },
                            clipboard.source.name,
                            crate::state::host_commands::HostCommand::PasteSettings.glyphs()
                        );
                        self.view_state.copy_settings.clipboard = Some(clipboard);
                    }
                    Err(reason) => self.status.text = reason,
                }
            }
            C::Paste => {
                let targets = self.paste_targets();
                return self.copy_settings_update(C::PasteTo(targets));
            }
            C::PasteTo(targets) => {
                self.view_state.copy_settings.cell_menu = None;
                self.select.state.catalog.menu = None;
                self.select.state.catalog.context_at = None;
                if let Some(reason) = self.paste_refusal(false) {
                    self.status.text = reason;
                    return Task::none();
                }
                let Some(clipboard) = self.view_state.copy_settings.clipboard.clone() else {
                    return Task::none();
                };
                if targets.count() > 1 {
                    let skip = self.skip_notice(&clipboard);
                    self.view_state.copy_settings.confirm = Some(Confirmation {
                        clipboard,
                        targets,
                        skip,
                    });
                } else {
                    return self.paste_to(clipboard, targets);
                }
            }
            C::Confirm => {
                let Some(confirm) = self.view_state.copy_settings.confirm.take() else {
                    return Task::none();
                };
                if confirm.targets != self.paste_targets() {
                    self.status.text = "The selection changed; confirm the new selection".into();
                    return self.copy_settings_update(C::Paste);
                }
                if let Some(reason) = self.paste_refusal(false) {
                    self.status.text = reason;
                    return Task::none();
                }
                return self.paste_to(confirm.clipboard, confirm.targets);
            }
        }
        Task::none()
    }

    /// What the confirmation says a paste to the selected photographs will skip
    /// ([`Clipboard::skip_notice`]), over their kinds when this window holds them.
    fn skip_notice(&self, clipboard: &Clipboard) -> String {
        let kinds: Option<Vec<SourceTag>> = if self.select.state.shown == Shown::Select {
            let selection = SelectionModel::of(&self.session.browse, self.select.state.revision());
            crate::state::select_catalog::selected_rows(&self.select.state, &selection)
                .map(|rows| rows.iter().map(|row| row.kind).collect())
        } else {
            self.develop
                .state
                .strip
                .as_ref()
                .and_then(|strip| {
                    strip
                        .photos
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| strip.selected(*index))
                        .map(|(_, photo)| photo.kind)
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|kinds| !kinds.is_empty())
        };
        clipboard.skip_notice(kinds.as_deref())
    }

    pub(crate) fn copy_settings_summary(&self) -> Value {
        let state = &self.view_state.copy_settings;
        json!({
            "pending": state.pending,
            "clipboard": state.clipboard.as_ref().map(|clip| json!({"asset": clip.source.asset, "entry": clip.source.entry, "name": clip.source.name, "kind": clip.kind, "groups": clip.labels(), "settings": clip.settings, "copied_at": clip.copied_at})),
            "chooser": state.chooser.as_ref().map(|chooser| json!({"name": chooser.source.name, "entry": chooser.inspected_entry, "kind": chooser.kind, "groups": chooser.groups.iter().map(|row| json!({"id":row.group.id,"label":row.group.title,"custom":row.custom,"reason":row.reason,"checked":chooser.form.is_checked(&row.group)})).collect::<Vec<_>>() })),
            "confirmation": state.confirm.as_ref().map(|confirm| json!({"count": confirm.targets.count(),"source":confirm.clipboard.source.name,"skip":confirm.skip})),
            "previous": state.previous.as_ref().map(|source| &source.asset),
            "request": state.request,
            "paste_refusal": self.workspace.copy_settings.paste_refusal,
        })
    }

    fn capture_settings(
        &mut self,
        source: Source,
        choose: bool,
        previous: bool,
        form: Option<PresetForm>,
    ) -> Task<Message> {
        if self.view_state.copy_settings.pending {
            return Task::none();
        }
        let groups = settings_groups(&self.modules, self.developer, self.settings.flags.as_ref());
        let form = form.unwrap_or_else(|| self.view_state.copy_settings.form());
        self.view_state.copy_settings.serial += 1;
        self.view_state.copy_settings.pending = true;
        let serial = self.view_state.copy_settings.serial;
        let (owner, client) = (self.owner.clone(), self.client);
        if choose {
            owner_task(
                move || inspect_now(&owner, client, source, form),
                move |result| message(C::Inspected { serial, result }),
            )
        } else {
            self.view_state.copy_settings.request = Some(
                json!({"method": "preset.capture", "params": {"asset_id": source.asset, "entry_id": source.entry, "groups": form.capture_ids(&groups)}}),
            );
            owner_task(
                move || capture_now(&owner, client, source, &groups, &form),
                move |result| {
                    message(C::Captured {
                        serial,
                        result,
                        previous,
                    })
                },
            )
        }
    }

    fn paste_single(&mut self, clipboard: &Clipboard) -> Task<Message> {
        if let Some(reason) = self.action_refusal("apply-settings") {
            self.status.text = reason;
            return Task::none();
        }
        match self.request("apply-settings", &clipboard.parameters()) {
            Ok((method, params)) => {
                self.view_state.copy_settings.request =
                    Some(json!({"method": method, "params": params}));
                if let Some(request_id) = params["mutation"]["request_id"].as_str() {
                    self.view_state.copy_settings.paste_request =
                        Some((request_id.into(), Arc::new(clipboard.clone())));
                }
                self.command(method, params)
            }
            Err(reason) => {
                self.status.text = reason;
                Task::none()
            }
        }
    }

    /// Auto Sync starts from the open photograph as it is: only what changes from here is passed on.
    pub(crate) fn toggle_auto_sync(&mut self) {
        let head = self
            .document
            .state
            .as_ref()
            .map(|state| state.current_entry.id.clone());
        if let Some(strip) = &mut self.develop.state.strip {
            strip.synced = match strip.synced.take() {
                Some(_) => None,
                None => head.filter(|_| strip.selected_count() > 1),
            };
            self.status.text = if strip.synced.is_some() {
                format!(
                    "Auto Sync on: {} photos take each settings change",
                    strip.selected_count()
                )
            } else {
                "Auto Sync off".into()
            };
        }
    }

    /// With Auto Sync on and the open photograph at a new entry, read which settings changed since
    /// the last one passed on. One change is passed on at a time: entries made while a batch runs
    /// go together once it ends. Selecting one photograph alone ends it.
    pub(crate) fn auto_sync(&mut self) -> Task<Message> {
        let busy = self.view_state.copy_settings.batch_pending
            || self.select.state.catalog.running().is_some();
        let (Some(strip), Some(state)) = (&mut self.develop.state.strip, &self.document.state)
        else {
            return Task::none();
        };
        let Some(from) = strip.synced.clone() else {
            return Task::none();
        };
        let mut targets = strip.selected_assets();
        if targets.len() < 2 || !targets.contains(&state.asset.id) {
            strip.synced = None;
            return Task::none();
        }
        let head = state.current_entry.id.clone();
        if busy || head == from {
            return Task::none();
        }
        strip.synced = Some(head.clone());
        targets.retain(|asset| *asset != state.asset.id);
        let source = Source {
            asset: state.asset.id.clone(),
            entry: Some(head.clone()),
            name: state
                .asset
                .locator
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        };
        self.view_state.copy_settings.batch_pending = true;
        let (owner, client) = (self.owner.clone(), self.client);
        let params = json!({"asset_id": source.asset, "entry_id": head, "changed_from": from});
        owner_task(
            move || call(&owner, client, "preset.capture", params).map(|(answer, _)| answer),
            move |result| {
                Message::Develop(DevelopMessage::SyncRead {
                    source,
                    targets,
                    result,
                })
            },
        )
    }

    /// Paste what changed onto the photographs that were selected when it did.
    pub(crate) fn sync_changes(
        &mut self,
        source: Source,
        targets: Vec<luxforge_core::AssetId>,
        result: Result<Value, String>,
    ) -> Task<Message> {
        self.view_state.copy_settings.batch_pending = false;
        let settings = match result {
            Ok(mut answer) => answer["settings"].take(),
            Err(reason) => {
                self.status.text = format!("Auto Sync could not read the change: {reason}");
                return Task::none();
            }
        };
        if settings.as_object().is_none_or(serde_json::Map::is_empty) {
            return Task::none();
        }
        let targets = Targets::Assets(targets);
        let origin = SettingsOrigin::Paste {
            source: source_name(&source.name),
            source_asset: Some(source.asset),
            source_entry: None,
            include: Vec::new(),
        };
        let params = json!({"targets": targets.params(), "settings": settings, "origin": origin, "mutation": request()});
        self.view_state.copy_settings.request =
            Some(json!({"method": "batch.apply-settings", "params": params}));
        self.start_settings_batch(
            BatchKind::Paste {
                source: source.name,
            },
            params,
            targets,
        )
    }

    fn paste_to(&mut self, clipboard: Arc<Clipboard>, targets: Targets) -> Task<Message> {
        if let Targets::Assets(ids) = &targets
            && ids.len() == 1
            && self
                .document
                .state
                .as_ref()
                .is_some_and(|state| state.asset.id == ids[0])
            && self.select.state.shown == Shown::Develop
        {
            return self.paste_single(&clipboard);
        }
        let mut params = Value::Object(clipboard.parameters());
        params["targets"] = targets.params();
        params["mutation"] = json!(request());
        self.start_settings_batch(
            BatchKind::Paste {
                source: clipboard.source.name.clone(),
            },
            params,
            targets,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::import_and_adopt;
    use luxforge_testbase::paths;
    /// The built-in settings group capturing `action`'s `field`.
    fn group_with(action: &str, field: &str) -> luxforge_core::SettingsGroup {
        luxforge_core::settings_groups(luxforge_core::ModuleRegistry::builtin().descriptors())
            .groups
            .into_iter()
            .find(|group| {
                group
                    .fields
                    .get(action)
                    .is_some_and(|fields| fields.iter().any(|f| f == field))
            })
            .unwrap_or_else(|| panic!("a group capturing {action}.{field}"))
    }

    /// A paste's status reads its answer: the outcome and the skipped settings say how many of the
    /// copied groups applied and which were skipped, and a no-op says nothing changed.
    #[test]
    fn copy_settings_status_correlates_the_mutation_and_reads_applied_and_skipped_groups() {
        use crate::app::{message::sync::SyncMessage, tasks, testing};
        let catalog = paths::temp_catalog("copy-settings-status");
        let (mut editor, asset, _) = testing::real_photo_at(&catalog, &paths::jpeg());
        let clipboard = Clipboard {
            source: Source {
                asset: asset.clone(),
                entry: None,
                name: "source.NEF".into(),
            },
            kind: luxforge_core::SourceTag::Raw,
            settings: json!({"set-basic":{"exposure":0.6}, "set-raw":{"white-balance":"as-shot"}})
                .as_object()
                .unwrap()
                .clone(),
            groups: vec![
                group_with("set-basic", "exposure"),
                group_with("set-basic", "temperature"),
            ],
            parts: Vec::new(),
            copied_at: 0,
            capture: Value::Null,
        };
        let target = paths::jpeg()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for unchanged in [false, true] {
            let _ = editor.paste_single(&clipboard);
            let sent = editor.view_state.copy_settings.request.clone().unwrap();
            assert_eq!(sent["method"], "edit.apply-settings");
            assert_eq!(
                sent["params"]["origin"],
                json!({"kind": "paste", "source": "source.NEF", "source_asset": asset})
            );
            let refresh = tasks::command_now(
                &editor.owner,
                editor.client,
                asset.clone(),
                "edit.apply-settings",
                sent["params"].clone(),
                None,
            )
            .unwrap();
            assert_eq!(
                refresh.mutation_request.as_deref(),
                sent["params"]["mutation"]["request_id"].as_str()
            );
            assert_ne!(
                refresh.mutation_request, refresh.request,
                "transport and mutation identities are distinct"
            );
            let reason = refresh.skipped[0].reason.clone();
            let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(refresh)))));
            let Some(crate::state::status::Happened::Pasted(sentence)) = &editor.status.happened
            else {
                panic!(
                    "paste status was not retained: {:?}",
                    editor.status.happened
                );
            };
            let expected = if unchanged {
                format!(
                    "Nothing changed: {target} already has the settings that apply \u{b7} White balance skipped: {reason}"
                )
            } else {
                format!(
                    "Pasted 1 of 2 groups from source.NEF \u{b7} White balance skipped: {reason} \u{b7} Undo \u{2318}Z"
                )
            };
            assert_eq!(sentence, &expected);
            assert_eq!(editor.document.state.as_ref().unwrap().revision, 1);
            assert!(editor.view_state.copy_settings.paste_request.is_none());
        }
        testing::finish(editor, catalog);
    }

    /// Pasting from a photograph whose file name is as long as a platform allows works, and the
    /// history label shortens the name in the middle.
    #[test]
    fn copy_settings_pastes_from_a_source_with_the_longest_file_name() {
        use crate::app::{tasks, testing};
        let catalog = paths::temp_catalog("copy-settings-long-name");
        let (mut editor, asset, _) = testing::real_photo_at(&catalog, &paths::jpeg());
        let name = format!("{}.NEF", "a".repeat(251));
        assert_eq!(name.len(), 255, "the longest file name a platform allows");
        let clipboard = Clipboard {
            source: Source {
                asset: asset.clone(),
                entry: None,
                name: name.clone(),
            },
            kind: luxforge_core::SourceTag::Raw,
            settings: json!({"set-basic":{"exposure":0.6}})
                .as_object()
                .unwrap()
                .clone(),
            groups: vec![group_with("set-basic", "exposure")],
            parts: Vec::new(),
            copied_at: 0,
            capture: Value::Null,
        };
        let _ = editor.paste_single(&clipboard);
        let sent = editor.view_state.copy_settings.request.clone().unwrap();
        assert_eq!(sent["params"]["origin"]["source"], json!(name));
        tasks::command_now(
            &editor.owner,
            editor.client,
            asset.clone(),
            "edit.apply-settings",
            sent["params"].clone(),
            None,
        )
        .expect("a 255-byte file name pastes");
        let (state, _) = call(
            &editor.owner,
            editor.client,
            "asset.state",
            json!({"asset_id": asset}),
        )
        .unwrap();
        let label = state["current_entry"]["label"].as_str().unwrap();
        assert!(
            label.starts_with("Paste settings from aaaa") && label.ends_with("aaa.NEF"),
            "{label}"
        );
        assert!(label.contains('\u{2026}'), "{label}");
        testing::finish(editor, catalog);
    }

    #[test]
    fn copy_settings_capture_is_a_snapshot_and_captions_read_the_named_entry() {
        let path = paths::temp_catalog("copy-settings-capture");
        let (owner, join) = OwnerHandle::start(&path).unwrap();
        let client = owner.register();
        let asset = import_and_adopt(&owner, client, &paths::jpeg());
        let (state, _) = call(&owner, client, "asset.state", json!({"asset_id": asset})).unwrap();
        let original = serde_json::from_value(state["current_entry"]["id"].clone()).unwrap();
        call(&owner, client, "edit.set-basic", json!({"asset_id": asset, "exposure": 1, "mutation": {"expected_revision": 0, "request_id": "expose", "actor": "copy-test"}})).unwrap();
        let groups =
            luxforge_core::settings_groups(luxforge_core::ModuleRegistry::builtin().descriptors());
        let source = Source {
            asset: asset.clone(),
            entry: None,
            name: "source.jpg".into(),
        };
        let copied = capture_now(
            &owner,
            client,
            source.clone(),
            &groups,
            &PresetForm::default(),
        )
        .unwrap();
        assert_eq!(copied.settings["set-basic"]["exposure"].as_f64(), Some(1.0));
        let (independent, _) = call(&owner, client, "preset.capture", json!({"asset_id": asset, "entry_id": copied.source.entry, "groups": PresetForm::default().capture_ids(&groups)})).unwrap();
        assert_eq!(independent["settings"], json!(copied.settings));
        let chooser = inspect_now(&owner, client, source.clone(), PresetForm::default()).unwrap();
        assert!(
            chooser
                .groups
                .iter()
                .find(|row| row.group.id == "luxforge.basic/tone")
                .unwrap()
                .custom
        );
        // Parity: the desktop's groups over its module listing are what `preset.groups` answers,
        // with every experiment the listing declares on, and the chooser's rows are exactly an
        // independent client's answer for that entry.
        let (listed, _) = call(&owner, client, "module.list", json!({})).unwrap();
        let listed: Vec<luxforge_core::ModuleDescriptor> =
            luxforge_core::module_layout::listed_descriptors(listed["modules"].clone()).unwrap();
        let (answer, _) = call(&owner, client, "preset.groups", json!({})).unwrap();
        assert_eq!(
            serde_json::to_value(settings_groups(
                &listed,
                false,
                Some(&crate::state::testing::flags_on(&[
                    luxforge_core::flags::GRAIN
                ]))
            ))
            .unwrap(),
            answer
        );
        let (described, _) = call(
            &owner,
            client,
            "preset.groups",
            json!({"asset_id": asset, "entry_id": chooser.inspected_entry}),
        )
        .unwrap();
        let described: SettingsGroups = serde_json::from_value(described).unwrap();
        assert_eq!(
            chooser
                .groups
                .iter()
                .map(|row| row.group.clone())
                .collect::<Vec<_>>(),
            described.groups
        );
        assert_eq!(
            chooser
                .groups
                .iter()
                .filter(|row| row.custom)
                .map(|row| row.group.id.as_str())
                .collect::<Vec<_>>(),
            ["luxforge.basic/tone"]
        );
        let historic = Source {
            entry: Some(original),
            ..source
        };
        let historic =
            capture_now(&owner, client, historic, &groups, &PresetForm::default()).unwrap();
        assert_eq!(
            historic.settings["set-basic"]["exposure"].as_f64(),
            Some(0.0)
        );
        call(&owner, client, "edit.set-basic", json!({"asset_id": asset, "exposure": -1, "mutation": {"expected_revision": 1, "request_id": "change", "actor": "copy-test"}})).unwrap();
        assert_eq!(copied.settings["set-basic"]["exposure"].as_f64(), Some(1.0));
        owner.stop();
        join.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

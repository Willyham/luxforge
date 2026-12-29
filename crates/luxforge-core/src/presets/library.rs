//! The preset library: named settings sets in the catalog's `presets` table, beside history, so
//! they share its single owner, its atomic writes and its backup.
//!
//! Everything here is catalog and text work for the owner thread. A record is a settings set of at
//! most 16 × 64 fields plus its import report, an import parses at most
//! [`MAX_PRESET_BYTES`](super::MAX_PRESET_BYTES) of text, which is kept verbatim, and capture reads
//! the stored payloads of one entry. Nothing opens a source, decodes, renders or hashes pixels.
//! Writes are short `BEGIN IMMEDIATE` transactions through the catalog's one `write` helper.
//! `docs/design/presets.md` is the contract.
use super::{
    ImportReport, PresetExport, PresetOrigin, ReportCounts, export_document, inspect_preset,
    parse_preset, validate_settings,
};
use crate::{
    AssetId, EditorService, EntryId, Error, MAX_PRESET_NAME, MAX_SETTINGS_ACTIONS,
    MAX_SETTINGS_FIELDS, ModuleRegistry, MutationOutcome, PresetId,
    editor::{decode, encode, now_ms, write},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// The most presets one library holds; creating or importing one more is a `resource-limit`
/// error.
pub(super) const MAX_PRESETS: usize = 1_000;
/// The longest group name, in characters.
pub(crate) const MAX_PRESET_GROUP: usize = 64;
/// The group a preset created in Luxforge takes when the request names none.
pub const USER_PRESET_GROUP: &str = "User presets";
/// The group an import takes when neither the request nor the file names one.
pub(super) const IMPORTED_PRESET_GROUP: &str = "Imported";

/// The longest actor, in bytes, as for versions and mutations.
const MAX_ACTOR: usize = 128;

/// One library preset as a client reads it. `preset.list` returns the [`PresetSummary`] form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetRecord<R = ImportReport> {
    pub id: PresetId,
    /// Trimmed, 1 to `MAX_PRESET_NAME` characters and no control characters.
    pub name: String,
    /// Trimmed, 1 to `MAX_PRESET_GROUP` characters and no control characters. The (group, name)
    /// pair is unique in the library, ignoring case.
    pub group: String,
    /// Checked against the registry, every action and field, when it was stored.
    pub settings: Map<String, Value>,
    pub origin: PresetOrigin,
    /// The import report, or `None` for a preset created in Luxforge.
    pub report: Option<R>,
    /// Who created the record or last changed it.
    pub actor: String,
    pub created_ms: i64,
    /// `created_ms` until an update changes the name, the group or the settings.
    pub updated_ms: i64,
    /// The actions of `settings` this registry cannot apply: unknown, not a field patch or provided
    /// by an unavailable module. Computed whenever the record is read and never stored, so a
    /// module disabled after the preset was saved is reported rather than silently skipped.
    pub unavailable: Vec<String>,
}

/// A `preset.list` row: the record with its report reduced to the four counts.
pub type PresetSummary = PresetRecord<ReportCounts>;

impl PresetRecord {
    /// The listing form of this record.
    pub(crate) fn summary(self) -> PresetSummary {
        PresetRecord {
            id: self.id,
            name: self.name,
            group: self.group,
            settings: self.settings,
            origin: self.origin,
            report: self.report.as_ref().map(ImportReport::counts),
            actor: self.actor,
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            unavailable: self.unavailable,
        }
    }
}

/// What `preset.update` did, with the record as it now stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresetUpdate {
    pub outcome: MutationOutcome,
    pub preset: PresetRecord,
}

/// The `record_json` column: the record without the columns beside it and without the computed
/// `unavailable` list.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    settings: Map<String, Value>,
    origin: PresetOrigin,
    report: Option<ImportReport>,
    actor: String,
    created_ms: i64,
    updated_ms: i64,
}

#[derive(Serialize)]
struct Written<'a> {
    settings: &'a Map<String, Value>,
    origin: &'a PresetOrigin,
    report: Option<&'a ImportReport>,
    actor: &'a str,
    created_ms: i64,
    updated_ms: i64,
}

impl<'a> Written<'a> {
    fn of(record: &'a PresetRecord) -> Self {
        Self {
            settings: &record.settings,
            origin: &record.origin,
            report: record.report.as_ref(),
            actor: &record.actor,
            created_ms: record.created_ms,
            updated_ms: record.updated_ms,
        }
    }
}

/// The columns every record read selects, in this order.
const RECORD_COLUMNS: &str = "id,name,group_name,record_json";

/// One row's record columns, before the JSON is decoded.
struct Columns {
    id: String,
    name: String,
    group: String,
    record_json: String,
}

fn columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<Columns> {
    Ok(Columns {
        id: row.get(0)?,
        name: row.get(1)?,
        group: row.get(2)?,
        record_json: row.get(3)?,
    })
}

fn unknown_preset(preset_id: &PresetId) -> Error {
    Error::validation(format!("unknown preset {preset_id}"))
}

/// Trimmed text of 1 to `max` characters with no control character.
fn printable(what: &str, value: &str, max: usize) -> Result<String, Error> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(Error::validation(format!(
            "preset {what} must contain 1..={max} printable characters"
        )));
    }
    Ok(value.to_owned())
}

fn checked_name(name: &str) -> Result<String, Error> {
    printable("name", name, MAX_PRESET_NAME)
}

fn checked_group(group: &str) -> Result<String, Error> {
    printable("group", group, MAX_PRESET_GROUP)
}

fn checked_actor(actor: &str) -> Result<(), Error> {
    if actor.is_empty() || actor.len() > MAX_ACTOR {
        return Err(Error::validation("actor must contain 1..128 characters"));
    }
    Ok(())
}

/// The actions of a settings set that this registry cannot apply, in key order: those
/// [`ModuleRegistry::patch_action`] refuses.
fn unavailable_actions(registry: &ModuleRegistry, settings: &Map<String, Value>) -> Vec<String> {
    settings
        .keys()
        .filter(|action_id| registry.settings_action(action_id).is_err())
        .cloned()
        .collect()
}

/// A stored row as a record, with `unavailable` computed against this registry. A record the
/// current shape cannot read is `incompatible` and is left as it is.
fn record(registry: &ModuleRegistry, columns: Columns) -> Result<PresetRecord, Error> {
    let stored: Stored = decode("invalid preset record", columns.record_json)?;
    Ok(PresetRecord {
        id: PresetId::parse(columns.id)?,
        name: columns.name,
        group: columns.group,
        unavailable: unavailable_actions(registry, &stored.settings),
        settings: stored.settings,
        origin: stored.origin,
        report: stored.report,
        actor: stored.actor,
        created_ms: stored.created_ms,
        updated_ms: stored.updated_ms,
    })
}

fn load(
    connection: &Connection,
    registry: &ModuleRegistry,
    preset_id: &PresetId,
) -> Result<PresetRecord, Error> {
    let columns = connection
        .query_row(
            &format!("SELECT {RECORD_COLUMNS} FROM presets WHERE id=?1"),
            [preset_id.as_str()],
            columns,
        )
        .optional()?
        .ok_or_else(|| unknown_preset(preset_id))?;
    record(registry, columns)
}

/// Refuse a library that already holds [`MAX_PRESETS`] presets.
fn ensure_room(tx: &Transaction<'_>) -> Result<(), Error> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM presets", [], |row| row.get(0))?;
    if count >= MAX_PRESETS as i64 {
        return Err(Error::resource_limit(format!(
            "the preset library holds at most {MAX_PRESETS} presets; delete one first"
        )));
    }
    Ok(())
}

/// Refuse a (group, name) pair another preset holds, ignoring case. The table's `NOCASE`
/// uniqueness folds ASCII only, so the comparison is made here with full Unicode lowercasing; it
/// reads the two short columns of at most [`MAX_PRESETS`] rows and decodes no record. `except` is
/// the preset being renamed, which may change the case of its own name.
fn ensure_unique(
    tx: &Transaction<'_>,
    group: &str,
    name: &str,
    except: Option<&PresetId>,
) -> Result<(), Error> {
    let (group_key, name_key) = (group.to_lowercase(), name.to_lowercase());
    let mut statement = tx.prepare("SELECT id,name,group_name FROM presets")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, existing_name, existing_group) = row?;
        if except.is_some_and(|except| except.as_str() == id) {
            continue;
        }
        if existing_group.to_lowercase() == group_key && existing_name.to_lowercase() == name_key {
            return Err(Error::conflict(format!(
                "group {existing_group:?} already holds a preset named {existing_name:?}; \
                     choose another name or group"
            )));
        }
    }
    Ok(())
}

impl EditorService {
    /// Every library preset, sorted by group and then by name, ignoring case. Each report is
    /// reduced to its counts and no imported text is read.
    pub(crate) fn presets(&self) -> Result<Vec<PresetSummary>, Error> {
        let mut statement = self
            .connection
            .prepare(&format!("SELECT {RECORD_COLUMNS} FROM presets"))?;
        let rows = statement.query_map([], columns)?;
        let mut presets = Vec::new();
        for row in rows {
            presets.push(record(self.registry(), row?)?.summary());
        }
        presets
            .sort_by_cached_key(|preset| (preset.group.to_lowercase(), preset.name.to_lowercase()));
        Ok(presets)
    }

    /// One library preset with its full report, and the imported file's text as it was sent, or
    /// `None` for a preset created in Luxforge.
    pub(crate) fn preset(
        &self,
        preset_id: &PresetId,
    ) -> Result<(PresetRecord, Option<String>), Error> {
        let (columns, source_text) = self
            .connection
            .query_row(
                &format!("SELECT {RECORD_COLUMNS},source_text FROM presets WHERE id=?1"),
                [preset_id.as_str()],
                |row| Ok((columns(row)?, row.get::<_, Option<String>>(4)?)),
            )
            .optional()?
            .ok_or_else(|| unknown_preset(preset_id))?;
        Ok((record(self.registry(), columns)?, source_text))
    }

    /// Store a settings set as a Luxforge preset, in `group` or [`USER_PRESET_GROUP`]. Every
    /// action and field is checked against the registry; a duplicate (group, name) pair is a
    /// `conflict` and a full library a `resource-limit` error, and neither writes anything.
    pub(crate) fn create_preset(
        &mut self,
        name: &str,
        group: Option<&str>,
        settings: &Map<String, Value>,
        actor: &str,
    ) -> Result<PresetRecord, Error> {
        checked_actor(actor)?;
        let name = checked_name(name)?;
        let group = checked_group(group.unwrap_or(USER_PRESET_GROUP))?;
        validate_settings(self.registry(), settings)?;
        let now = now_ms();
        let record = PresetRecord {
            id: PresetId::new(),
            name,
            group,
            settings: settings.clone(),
            origin: PresetOrigin::Luxforge {},
            report: None,
            actor: actor.to_owned(),
            created_ms: now,
            updated_ms: now,
            unavailable: Vec::new(),
        };
        self.insert_preset(&record, None)?;
        Ok(record)
    }

    /// Change a preset's name, group or settings. Nothing that differs is a no-op, which writes
    /// nothing and keeps `updated_ms`; a change records `actor` and the time. A rename onto
    /// another preset's (group, name) pair is a `conflict`. The origin and the import report stay
    /// what they were: they describe where the preset came from.
    pub(crate) fn update_preset(
        &mut self,
        preset_id: &PresetId,
        actor: &str,
        name: Option<&str>,
        group: Option<&str>,
        settings: Option<&Map<String, Value>>,
    ) -> Result<PresetUpdate, Error> {
        checked_actor(actor)?;
        let name = name.map(checked_name).transpose()?;
        let group = group.map(checked_group).transpose()?;
        let registry = self.registry().clone();
        if let Some(settings) = settings {
            validate_settings(&registry, settings)?;
        }
        let key = self.catalog_request.clone();
        write(&mut self.connection, |tx| {
            let mut preset = load(tx, &registry, preset_id)?;
            let changed = name.as_ref().is_some_and(|name| *name != preset.name)
                || group.as_ref().is_some_and(|group| *group != preset.group)
                || settings.is_some_and(|settings| *settings != preset.settings);
            if !changed {
                // The transaction commits having written nothing.
                let result = PresetUpdate {
                    outcome: MutationOutcome::NoOp,
                    preset,
                };
                crate::editor::catalog_requests::record(tx, key.as_ref(), &result)?;
                return Ok(result);
            }
            if let Some(name) = name {
                preset.name = name;
            }
            if let Some(group) = group {
                preset.group = group;
            }
            if let Some(settings) = settings {
                preset.settings = settings.clone();
                preset.unavailable = unavailable_actions(&registry, &preset.settings);
            }
            ensure_unique(tx, &preset.group, &preset.name, Some(preset_id))?;
            preset.actor = actor.to_owned();
            preset.updated_ms = now_ms();
            tx.execute(
                "UPDATE presets SET name=?2,group_name=?3,record_json=?4 WHERE id=?1",
                params![
                    preset_id.as_str(),
                    preset.name,
                    preset.group,
                    encode(&Written::of(&preset))?
                ],
            )?;
            let result = PresetUpdate {
                outcome: MutationOutcome::Applied,
                preset,
            };
            crate::editor::catalog_requests::record(tx, key.as_ref(), &result)?;
            Ok(result)
        })
    }

    /// Remove a preset: `Applied` when it existed and `NoOp` when it is absent. History entries
    /// that applied it keep their settings, because an entry stores what was applied.
    pub(crate) fn delete_preset(&mut self, preset_id: &PresetId) -> Result<MutationOutcome, Error> {
        let key = self.catalog_request.clone();
        write(&mut self.connection, |tx| {
            let removed = tx.execute("DELETE FROM presets WHERE id=?1", [preset_id.as_str()])?;
            let outcome = if removed == 0 {
                MutationOutcome::NoOp
            } else {
                MutationOutcome::Applied
            };
            crate::editor::catalog_requests::record(
                tx,
                key.as_ref(),
                &json!({"outcome":outcome,"deleted":outcome == MutationOutcome::Applied}),
            )?;
            Ok(outcome)
        })
    }

    /// The preset as a Luxforge preset document, which [`EditorService::import_preset`] reads
    /// back to the same name, group and settings.
    pub(crate) fn export_preset(&self, preset_id: &PresetId) -> Result<PresetExport, Error> {
        let preset = load(&self.connection, self.registry(), preset_id)?;
        if crate::modules::holds_profile(&preset.settings) {
            return Err(Error::unsupported_input(
                "this preset applies a creative profile, whose table only this catalog holds; \
                 import its .cube file where it is needed",
            ));
        }
        Ok(export_document(
            &preset.name,
            Some(&preset.group),
            &preset.settings,
        ))
    }

    /// `preset.inspect`: `{preset, report}` for what an import of this text would store, with
    /// nothing stored. The preset has the shape of a record with `id`, `actor`, `created_ms` and
    /// `updated_ms` null, the file's name, and the file's group or [`IMPORTED_PRESET_GROUP`]. A
    /// file that maps nothing still returns its report, with empty settings. The name and group
    /// are the file's, before any request override and the library's name rules, which only an
    /// import applies.
    pub(crate) fn inspect_import(
        &self,
        content: &str,
        file_name: Option<&str>,
    ) -> Result<Value, Error> {
        let imported = inspect_preset(content, file_name, self.registry())?;
        let group = imported
            .group
            .unwrap_or_else(|| IMPORTED_PRESET_GROUP.to_owned());
        let unavailable = unavailable_actions(self.registry(), &imported.settings);
        Ok(json!({
            "preset": {
                "id": null,
                "name": imported.name,
                "group": group,
                "settings": imported.settings,
                "origin": imported.origin,
                "report": imported.report,
                "actor": null,
                "created_ms": null,
                "updated_ms": null,
                "unavailable": unavailable,
            },
            "report": imported.report,
        }))
    }

    /// Import a preset file's text as a library preset. The request's `name` and `group` override
    /// the file's; the group falls back to [`IMPORTED_PRESET_GROUP`]. The text is kept verbatim so
    /// a later importer can map what this one could not. A parse error, a file that maps nothing,
    /// a duplicate or a full library stores nothing.
    pub(crate) fn import_preset(
        &mut self,
        content: &str,
        file_name: Option<&str>,
        name: Option<&str>,
        group: Option<&str>,
        actor: &str,
    ) -> Result<PresetRecord, Error> {
        checked_actor(actor)?;
        let imported = parse_preset(content, file_name, self.registry())?;
        let name = checked_name(name.unwrap_or(&imported.name))?;
        let group = checked_group(
            group
                .or(imported.group.as_deref())
                .unwrap_or(IMPORTED_PRESET_GROUP),
        )?;
        validate_settings(self.registry(), &imported.settings)?;
        let now = now_ms();
        let record = PresetRecord {
            id: PresetId::new(),
            name,
            group,
            unavailable: unavailable_actions(self.registry(), &imported.settings),
            settings: imported.settings,
            origin: imported.origin,
            report: Some(imported.report),
            actor: actor.to_owned(),
            created_ms: now,
            updated_ms: now,
        };
        self.insert_preset(&record, Some(content))?;
        Ok(record)
    }

    fn insert_preset(
        &mut self,
        record: &PresetRecord,
        source_text: Option<&str>,
    ) -> Result<(), Error> {
        let key = self.catalog_request.clone();
        write(&mut self.connection, |tx| {
            ensure_room(tx)?;
            ensure_unique(tx, &record.group, &record.name, None)?;
            tx.execute(
                "INSERT INTO presets (id,name,group_name,record_json,source_text) VALUES (?1,?2,?3,?4,?5)",
                params![
                    record.id.as_str(),
                    record.name,
                    record.group,
                    encode(&Written::of(record))?,
                    source_text
                ],
            )?;
            let answer = if source_text.is_some() {
                json!({"report":record.report,"preset":record})
            } else {
                json!({"preset":record})
            };
            crate::editor::catalog_requests::record(tx, key.as_ref(), &answer)?;
            Ok(())
        })
    }

    /// `preset.capture`: a settings set read from one entry's stack. `fields` maps field-patch
    /// actions to an array of their parameter names or to `true` for all of them.
    /// A declared analysis action accepts only `true` and captures its empty step, without
    /// analysing the source. Overlap with fields it overwrites is refused.
    ///
    /// The request names controls as the photo's section shows them, and capture resolves them for
    /// the photo's kind the way the section does ([`crate::resolve_control`]): a field whose control
    /// has a variant for this kind is superseded on the global target a preset addresses
    /// ([`ModuleRegistry::superseded`]), so it is captured as its variant's action instead, whole.
    /// So `{"set-basic": ["temperature", "tint"]}` — the White balance group — captures
    /// `set-basic`'s relative pair on a JPEG and `set-raw`'s development on a RAW photo, and a
    /// client never names the RAW module. A named action whose module does not apply to the photo
    /// is refused as an action of it would be.
    ///
    /// Each action reads the global layers of its module's effects — a masked layer is another
    /// target's, and a preset never reads or writes one. `true` captures the module's
    /// [`crate::ToolModule::settings`] for its one layer, which a module narrows to what a preset
    /// should carry (the RAW development's `{white-balance: as-shot}` under As shot), and every
    /// declared default without one; named fields take the module's `values` for that layer, and a
    /// missing value takes its default. Two or more layers are `validation: ambiguous`. A field with
    /// no value and no default is refused rather than left out.
    ///
    /// This reads stored payloads only, `O(layers × actions + controls)`: no source is opened and
    /// nothing is sampled or rendered, so a JPEG and a RAW entry cost the same.
    pub(crate) fn capture_preset(
        &self,
        asset_id: &AssetId,
        entry_id: &EntryId,
        fields: &Map<String, Value>,
    ) -> Result<Map<String, Value>, Error> {
        if fields.is_empty() || fields.len() > MAX_SETTINGS_ACTIONS {
            return Err(Error::validation(format!(
                "fields names 1 to {MAX_SETTINGS_ACTIONS} actions; this one names {}",
                fields.len()
            )));
        }
        let kind = self.state(asset_id)?.asset.source.tag();
        let entry = self.entry(asset_id, entry_id)?;
        self.capture_from(kind, &entry.snapshot.recipe.layers, fields)
    }

    /// [`Self::capture_preset`] from a stack already read: one photo's kind and one entry's
    /// layers, so `preset.groups` captures every group of one entry with one read of it.
    pub(super) fn capture_from(
        &self,
        kind: crate::SourceTag,
        layers: &[crate::Layer],
        fields: &Map<String, Value>,
    ) -> Result<Map<String, Value>, Error> {
        let registry = self.registry();
        // What to capture, per action, once the request is resolved for this photo: `None` for the
        // module's whole settings, or the named fields.
        let mut wanted: Vec<(String, Option<Vec<String>>)> = Vec::new();
        let mut settings = Map::new();
        let whole = |wanted: &mut Vec<(String, Option<Vec<String>>)>, action: &str| match wanted
            .iter_mut()
            .find(|(id, _)| id == action)
        {
            Some((_, names)) => *names = None,
            None => wanted.push((action.to_owned(), None)),
        };
        for (action_id, requested) in fields {
            let (_, action) = self.capture_action(registry, action_id, kind)?;
            if action.analysis.is_some() {
                if requested != &Value::Bool(true) {
                    return Err(Error::validation(format!(
                        "capture {action_id} requires true"
                    )));
                }
                settings.insert(action_id.clone(), json!({}));
                continue;
            }
            let names = requested_names(action_id, action, requested)?;
            let all = matches!(requested, Value::Bool(true));
            let mut kept = Vec::with_capacity(names.len());
            for name in names {
                match registry.superseded_field(action_id, name, kind) {
                    Some(field) => whole(&mut wanted, field.by_action),
                    None => kept.push(name.to_owned()),
                }
            }
            if kept.is_empty() {
                continue;
            }
            // `true` stays the module's whole settings unless a field of it was resolved away.
            let entry = if all && kept.len() == action.parameters.len() {
                None
            } else {
                Some(kept)
            };
            match wanted.iter_mut().find(|(id, _)| id == action_id) {
                Some((_, existing)) => match (existing.as_mut(), entry) {
                    (Some(existing), Some(entry)) => {
                        for name in entry {
                            if !existing.contains(&name) {
                                existing.push(name);
                            }
                        }
                    }
                    (_, None) => *existing = None,
                    (None, Some(_)) => {}
                },
                None => wanted.push((action_id.clone(), entry)),
            }
        }
        if wanted.len() > MAX_SETTINGS_ACTIONS {
            return Err(Error::validation(format!(
                "fields resolve to more than {MAX_SETTINGS_ACTIONS} actions"
            )));
        }
        for (action_id, names) in wanted {
            let (module, action) = self.capture_action(registry, &action_id, kind)?;
            let descriptor = module.descriptor();
            // A preset addresses the global layer, so capture reads the layer a preset step of this
            // action plans against, through the one lookup planning uses: the global target's,
            // never a masked layer's.
            let mut owned = None;
            for effect in &descriptor.effects {
                if let Some((_, layer)) = registry.own_layer(layers, &effect.id, None)? {
                    if owned.is_some() {
                        return Err(Error::validation(format!(
                            "ambiguous {} layers",
                            descriptor.title
                        )));
                    }
                    owned = Some(layer);
                }
            }
            let (values, names) = match (owned, names) {
                (Some(layer), None) => {
                    let captured =
                        module.settings(&layer.effect_id, layer.effect_format, &layer.payload)?;
                    settings.insert(action_id, Value::Object(captured));
                    continue;
                }
                (None, None) => (
                    Map::new(),
                    action
                        .parameters
                        .iter()
                        .map(|parameter| parameter.name.clone())
                        .collect(),
                ),
                (Some(layer), Some(names)) => (
                    module
                        .describe(&layer.effect_id, layer.effect_format, &layer.payload)?
                        .values,
                    names,
                ),
                (None, Some(names)) => (Map::new(), names),
            };
            let mut captured = Map::new();
            for name in names {
                let parameter = action
                    .parameter(&name)
                    .expect("every name was matched to a declared parameter above");
                let value = values
                    .get(&name)
                    .or(parameter.default.as_ref())
                    .ok_or_else(|| {
                        Error::validation(format!(
                            "parameter {name} of {action_id} has no default and the stack does \
                             not set it"
                        ))
                    })?;
                captured.insert(name, value.clone());
            }
            settings.insert(action_id, Value::Object(captured));
        }
        // The module's own reading of a payload must be a set the action accepts, or the capture
        // would hand the client a preset it cannot store or apply.
        validate_settings(registry, &settings)?;
        Ok(settings)
    }

    /// The presettable action a capture reads ([`ModuleRegistry::patch_action`]), from a module
    /// that applies to the photo.
    pub(super) fn capture_action<'r>(
        &self,
        registry: &'r ModuleRegistry,
        action_id: &str,
        kind: crate::SourceTag,
    ) -> Result<(crate::Provider<'r>, &'r crate::ActionDescriptor), Error> {
        let (module, action) = registry.settings_action(action_id)?;
        module.descriptor().check_applies_to(kind)?;
        Ok((module, action))
    }
}

/// The parameter names one action of a capture request asks for: every declared parameter for
/// `true`, or 1 to 64 distinct declared names.
fn requested_names<'a>(
    action_id: &str,
    action: &'a crate::ActionDescriptor,
    requested: &'a Value,
) -> Result<Vec<&'a str>, Error> {
    match requested {
        Value::Bool(true) => Ok(action
            .parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect()),
        Value::Array(names) if !names.is_empty() && names.len() <= MAX_SETTINGS_FIELDS => {
            let mut seen = HashSet::new();
            names
                .iter()
                .map(|name| {
                    let name = name.as_str().ok_or_else(|| {
                        Error::validation(format!(
                            "the fields of {action_id} must be parameter names"
                        ))
                    })?;
                    if action.parameter(name).is_none() {
                        return Err(Error::validation(format!(
                            "unknown parameter {name} for action {action_id}"
                        )));
                    }
                    if !seen.insert(name) {
                        return Err(Error::validation(format!(
                            "the fields of {action_id} name {name} twice"
                        )));
                    }
                    Ok(name)
                })
                .collect()
        }
        _ => Err(Error::validation(format!(
            "the fields of {action_id} must be true or an array of 1 to {MAX_SETTINGS_FIELDS} \
             parameter names"
        ))),
    }
}

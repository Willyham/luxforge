//! `batch.apply-settings` and `batch.export` on the owner. Each resolves its photographs and checks
//! its request on the owner, then runs as one job on the lane's worker
//! ([`LibraryLane`](super::LibraryLane)) that takes one photograph at a time through
//! [`JobContext::commit`], so a cancel between photographs keeps every one finished and does nothing
//! more:
//!
//! - **Apply settings**: each photograph on the owner through exactly the path
//!   `edit.apply-settings` takes, the module action against the photograph's current revision,
//!   announced as that call announces it.
//! - **Export**: each photograph's current entry planned on the owner as `export.write` plans it,
//!   then rendered, encoded and published on the worker through the export's own steps
//!   ([`export::write`]), streamed through the owner's tile service with the same reference
//!   fallback, one photograph at a time, with one set of settings, into their folder (the chosen
//!   one, or each photograph's own original's) under the export's naming rule; each written file
//!   is announced as a single export's is.
//!
//! A photograph whose stack needs a prepared source is prepared through the owner's one preparation
//! path first, as a client's request would be, and the worker waits for that off the owner. The
//! library side is `crate::library::batch`.
use super::{Call, JobContext, Owner, Task, selected};
use crate::api::owner::SYSTEM_CLIENT;
use crate::{
    AssetId, Error, ErrorKind, JobId, JobStatus, Mutation, MutationOutcome, SettingsOrigin,
    api::{ClientId, Origin, announce_once, methods::value, owner::export},
    catalog_types::{
        BatchWritten,
        api::{BatchApplySettings, BatchExport},
        jobs::{BATCH_EXPORT, BATCH_SETTINGS},
    },
    editor::{
        ExportPlan, PreparedAction,
        pixels::{DeferredRead, PixelAnswer, PixelMemo, Replay},
    },
    library::{
        batch::{self, Applied, Progress, SettingsApply},
        locate::Phase,
        targets,
    },
    modules::APPLY_SETTINGS,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{Receiver, sync_channel},
    },
};

/// How often one photograph's source is prepared before it is left out as still needing
/// preparation: another client's preparation may replace it in the editor's one prepared source
/// before the photograph is asked for again.
const PREPARATIONS: usize = 3;

/// `batch.apply-settings`: the inline set and its origin, or a library preset read once, checked
/// exactly as `edit.apply-settings` checks them — the module's parameters and parse
/// ([`PreparedAction::new`]) and the composite's rules ([`crate::presets::validate_composite`]), which
/// leave a step whose module does not apply to a photograph's kind to be skipped there — before a
/// job is published or any photograph changes. Then a `batch-settings` job applies it to each
/// photograph `targets` names as its own history entry, answering a
/// [`BatchReport`](crate::catalog_types::BatchReport).
pub(in crate::api) fn batch_apply_settings(
    owner: &mut Owner,
    call: &Call<'_>,
    params: BatchApplySettings,
) -> Result<Value, Error> {
    let (settings, origin) = match (params.settings, params.preset_id.clone(), params.origin) {
        (Some(settings), None, Some(origin)) => (settings, origin),
        // Nothing but its source's crop or masks is a paste too.
        (None, None, Some(origin)) if origin.included().is_some() => {
            (serde_json::Map::new(), origin)
        }
        (Some(_), None, None) => {
            return Err(Error::validation("origin is required with inline settings"));
        }
        (None, Some(preset_id), None) => {
            let (record, _) = owner.service.preset(&preset_id)?;
            let origin = SettingsOrigin::Preset {
                name: record.name,
                preset_id: Some(record.id),
            };
            (record.settings, origin)
        }
        (None, Some(_), Some(_)) => {
            return Err(Error::validation(
                "a library preset's origin is its name and identity; send origin only with settings",
            ));
        }
        (Some(_), Some(_), _) | (None, None, _) => {
            return Err(Error::validation(
                "send exactly one of settings and preset_id",
            ));
        }
    };
    let registry = owner.service.registry();
    let mut parameters = json!({"origin": origin});
    if params.preset_id.is_some() || !settings.is_empty() || origin.included().is_none() {
        crate::presets::validate_composite(registry, &settings)?;
        parameters["settings"] = json!(settings);
    }
    if let Some((asset, entry, _)) = origin.included() {
        owner.service.entry(asset, entry)?;
    }
    // A step of a module offered only under an experiment flag that is off refuses the whole set,
    // as `edit.apply-settings` refuses it, before any photograph changes.
    let needed: Vec<_> = settings
        .keys()
        .flat_map(|step| registry.needed_flags(step, None))
        .collect();
    owner.flags_on(&needed)?;
    let input =
        PreparedAction::new(owner.service.registry(), APPLY_SETTINGS, parameters)?.into_input();
    let assets = targets::assets(&owner.service, &params.targets, || {
        selected(owner, call.client)
    })?;
    let set = Arc::new(SettingsApply::new(
        input.parameters,
        origin,
        params.mutation.request_id,
        params.mutation.actor,
    ));
    queue_settings(owner, call, assets, set)
}

fn queue_settings(
    owner: &mut Owner,
    call: &Call<'_>,
    assets: Vec<(AssetId, crate::catalog_types::AssetRowId)>,
    set: Arc<SettingsApply>,
) -> Result<Value, Error> {
    let (client, origin) = (call.client, call.origin.clone());
    let tiles = Arc::clone(&owner.tiles);
    let resolved = json!({"assets":assets,"settings":set.parameters,"origin":set.origin});
    let task = Task {
        job_id: JobId::new(),
        job: &BATCH_SETTINGS,
        asset_id: only(&assets),
        detail: Some(format!(
            "{} \u{b7} {}",
            set.origin.label(),
            photographs(assets.len())
        )),
        origin: call.origin.clone(),
        work: Box::new(move |job| {
            let mut progress = Progress::new(job.control, assets.len());
            for (asset, _) in assets {
                job.pause(Phase::NextPhotograph);
                let (set, origin, target) = (set.clone(), origin.clone(), asset.clone());
                let applied = apply_on_worker(job, client, &tiles, origin, target, set);
                match applied {
                    Ok(Ok(Applied::Done(settings))) => progress.done(asset, None, settings),
                    Ok(Ok(Applied::Skipped(skip))) => progress.skip(skip),
                    Ok(Err(refused)) => progress.skip(batch::refused(&asset, &refused)),
                    Err(stopped) => return Box::new(move |_: &mut Owner| Err(stopped)),
                }
            }
            let report = progress.finish();
            Box::new(move |_: &mut Owner| value(report))
        }),
    };
    value(super::queue(owner, task, resolved)?)
}

/// One pass of a photograph's apply on the owner: its answer, or the read it deferred, with the
/// pass's replay and this photograph's memo as the owner left them.
enum ApplyPass {
    Done(Applied),
    Read {
        read: Box<DeferredRead>,
        replay: Replay,
        memo: PixelMemo,
    },
}

/// Apply the settings to one photograph through the owner's deferred-read replay
/// ([`Replay`]), driven from this lane's worker: each pass runs on the owner through the pass the
/// owner's own calls take ([`Owner::pixel_pass`]), after the owner has checked that what the last
/// read was read from is still current; each read is submitted to the same tile service, under
/// this job's cancellation and for no client, so only a cancel of the job stops it and a
/// disconnect never does, and the worker waits for it off the owner; and the replay stops at the
/// same bound. The photograph's memo is its own, so the caller's draft and session memo are
/// neither read nor changed, and JobContext's commit gate keeps a cancelled batch from committing
/// late.
fn apply_on_worker(
    job: &JobContext<'_>,
    client: ClientId,
    tiles: &Arc<dyn crate::tiles::TileService>,
    origin: Origin,
    asset: AssetId,
    set: Arc<SettingsApply>,
) -> Result<Result<Applied, Error>, Error> {
    let mut memo = PixelMemo::default();
    // The last read and its number among this photograph's reads.
    let mut answered: Option<(usize, PixelAnswer)> = None;
    loop {
        job.control.checkpoint()?;
        let (origin, asset, set, held, last) = (
            origin.clone(),
            asset.clone(),
            set.clone(),
            memo.clone(),
            answered.take(),
        );
        let pass = ask_owner(job, client, move |owner| {
            let mut memo = held.clone();
            let replay = match &last {
                None => Replay::First,
                Some((reads, answer)) => {
                    let current = owner.service.pixel_key_current(&answer.key, None)?;
                    Replay::answered(*reads, answer.clone(), current, &mut memo)
                }
            };
            let (result, deferred) = owner.pixel_pass(None, memo.clone(), |owner| {
                apply(owner, client, &origin, &asset, &set)
            });
            match deferred {
                Some(read) => Ok(ApplyPass::Read {
                    read: Box::new(read),
                    replay,
                    memo,
                }),
                None => result.map(ApplyPass::Done),
            }
        })?;
        let (read, replay, held) = match pass {
            Ok(ApplyPass::Done(applied)) => return Ok(Ok(applied)),
            Err(refused) => return Ok(Err(refused)),
            Ok(ApplyPass::Read { read, replay, memo }) => (read, replay, memo),
        };
        let reads = match replay.park() {
            Ok(reads) => reads,
            Err(refused) => return Ok(Err(refused)),
        };
        memo = held;
        let (send, receive) = sync_channel(1);
        tiles.submit(read.tile_call(
            SYSTEM_CLIENT,
            job.control.render_cancel().clone(),
            move |result| {
                let _ = send.send(result);
            },
        ));
        let answer = receive.recv().map_err(|_| job.control.cancelled_error())?;
        job.control.checkpoint()?;
        match answer {
            Ok(answer) => answered = Some((reads, answer)),
            Err(error) => return Ok(Err(error)),
        }
    }
}

/// Apply the set to one photograph as `edit.apply-settings` would, on the owner: left out while it
/// is in Removed, or while the caller's session holds a draft on it or previews its history;
/// answered as its first attempt was when this batch's request already applied it, before a
/// restart; otherwise the module action against its current revision under the request identity
/// derived for it, and a new entry announced naming the photograph and its revision.
fn apply(
    owner: &mut Owner,
    client: ClientId,
    origin: &Origin,
    asset: &AssetId,
    set: &SettingsApply,
) -> Result<Applied, Error> {
    if let Some(skip) = batch::removed(&owner.service.connection, asset)? {
        return Ok(Applied::Skipped(skip));
    }
    if let Some(running) = owner.host.locking_task(&owner.jobs, asset) {
        return Ok(Applied::Skipped(batch::skip(
            asset,
            batch::LOCKED,
            format!(
                "{} is running on it as job {}; wait for it or cancel it",
                running.method, running.job_id
            ),
        )));
    }
    if let Some(session) = owner.sessions.get(&client) {
        if session
            .draft
            .as_ref()
            .is_some_and(|draft| &draft.asset_id == asset)
        {
            return Ok(Applied::Skipped(batch::skip(
                asset,
                batch::DRAFT_OPEN,
                "an edit to it is still open; apply or cancel it first",
            )));
        }
        if !session.preview.can_edit(asset) {
            return Ok(Applied::Skipped(batch::skip(
                asset,
                batch::HISTORY_SELECTED,
                "its history is being previewed: return to current or restore the selected \
                 history entry before editing",
            )));
        }
    }
    let request_id = batch::request_id(&set.request_id, asset);
    let mutation = Mutation {
        expected_revision: owner.service.revision(asset)?,
        request_id,
        actor: set.actor.clone(),
    };
    let result =
        owner
            .service
            .run_action(asset, mutation, APPLY_SETTINGS, set.parameters.clone())?;
    if result.mutation.outcome != MutationOutcome::NoOp && !result.mutation.deduplicated {
        let changed = origin
            .clone()
            .changed(asset.clone(), Some(result.mutation.revision));
        announce_once(&mut owner.announced, &changed);
    }
    Ok(set.outcome(asset, result))
}

/// The batch export's catalog job, its activity label naming the format it writes, as a single
/// export's does: `Exporting JPEG`, `Exporting WebP` or `Exporting TIFF`.
fn batch_export_job(
    format: crate::ExportFormat,
) -> &'static crate::catalog_types::jobs::CatalogJob {
    use crate::{ExportFormat, catalog_types::jobs::CatalogJob};
    static JPEG: CatalogJob = CatalogJob {
        label: "Exporting JPEG",
        ..BATCH_EXPORT
    };
    static WEBP: CatalogJob = CatalogJob {
        label: "Exporting WebP",
        ..BATCH_EXPORT
    };
    static TIFF: CatalogJob = CatalogJob {
        label: "Exporting TIFF",
        ..BATCH_EXPORT
    };
    match format {
        ExportFormat::Jpeg => &JPEG,
        ExportFormat::Webp => &WEBP,
        ExportFormat::Tiff => &TIFF,
    }
}

/// `batch.export`: check the settings and a chosen folder, then start a `batch-export` job that
/// exports each photograph `targets` names as `export.write` would, answering a
/// [`BatchReport`](crate::catalog_types::BatchReport) with the files it wrote.
pub(in crate::api) fn batch_export(
    owner: &mut Owner,
    call: &Call<'_>,
    params: BatchExport,
) -> Result<Value, Error> {
    let settings = Arc::new(params.settings);
    // The one chosen folder, or none when each photograph goes beside its own original.
    let chosen = batch::export_folder(&settings.folder)?;
    let assets = targets::assets(&owner.service, &params.targets, || {
        selected(owner, call.client)
    })?;
    let acknowledgements = Arc::new(params.acknowledge_stale.unwrap_or_default());
    for (index, acknowledgement) in acknowledgements.iter().enumerate() {
        if acknowledgements[..index]
            .iter()
            .any(|earlier| earlier.asset_id == acknowledgement.asset_id)
        {
            return Err(Error::validation(format!(
                "acknowledge_stale names {} twice; send at most one a photo",
                acknowledgement.asset_id
            )));
        }
    }
    // Each photograph streams through the owner's tile service as `export.write`'s job does.
    let tiles = Arc::clone(&owner.tiles);
    let (client, origin) = (call.client, call.origin.clone());
    #[cfg(test)]
    let hold = owner.export_hold.clone();
    let detail = match chosen.as_deref().and_then(std::path::Path::file_name) {
        Some(name) => format!(
            "{} to {}",
            photographs(assets.len()),
            name.to_string_lossy()
        ),
        None => photographs(assets.len()),
    };
    let resolved = json!({"assets":assets,"settings":settings.as_ref(),"folder":chosen,"acknowledge_stale":acknowledgements.as_ref()});
    let task = Task {
        job_id: JobId::new(),
        job: batch_export_job(settings.format()),
        asset_id: only(&assets),
        detail: Some(detail),
        origin: call.origin.clone(),
        work: Box::new(move |job| {
            let mut progress = Progress::new(job.control, assets.len());
            // Each phase of a photograph's export is on the board, and a cancel stops it there.
            let phase = |phase: &'static str| {
                job.control.set_phase(phase);
                #[cfg(test)]
                if let Some(hold) = &hold {
                    hold(phase);
                }
                job.control.checkpoint()
            };
            for (asset, _) in assets {
                job.pause(Phase::NextPhotograph);
                let target = asset.clone();
                let (acknowledgements, planned_with) = (acknowledgements.clone(), settings.clone());
                let planned = match ask_owner(job, client, move |owner: &mut Owner| {
                    plan(owner, &target, &acknowledgements, &planned_with)
                }) {
                    Ok(planned) => planned,
                    Err(stopped) => return Box::new(move |_: &mut Owner| Err(stopped)),
                };
                let (plan, stem, folder) = match planned {
                    Ok(Planned::Export { plan, stem, folder }) => (plan, stem, folder),
                    Ok(Planned::Skipped(skip)) => {
                        progress.skip(skip);
                        continue;
                    }
                    Err(refused) => {
                        progress.skip(batch::export_refused(&asset, &refused));
                        continue;
                    }
                };
                let written =
                    batch::destination(&folder, &stem, &settings).and_then(|destination| {
                        let written = export::write(
                            *plan,
                            &destination,
                            &settings,
                            false,
                            tiles.as_ref(),
                            job.control,
                            &phase,
                            &mut |fraction, _| progress.within(fraction),
                        )?;
                        Ok(BatchWritten {
                            asset_id: asset.clone(),
                            path: destination.path().to_path_buf(),
                            renderer: written.renderer.into(),
                            quality: written.quality,
                        })
                    });
                match written {
                    Ok(written) => {
                        // The file is already visible: reconcile it even if cancellation won
                        // before the owner received this notification.
                        job.published(origin.clone(), None);
                        progress.done(asset, Some(written), Vec::new());
                    }
                    Err(mut refused)
                        if refused
                            .data
                            .as_deref()
                            .is_some_and(|data| data["published"] == true) =>
                    {
                        let report = value(progress.finish());
                        let mut data = refused
                            .data
                            .take()
                            .map(|data| *data)
                            .unwrap_or_else(|| json!({}));
                        match report {
                            Ok(report) => data["partial_report"] = report,
                            Err(error) => {
                                data["partial_report_error"] = json!(error.detail);
                                refused
                                    .detail
                                    .push_str("; the partial report could not be encoded");
                            }
                        }
                        data["asset_id"] = json!(asset);
                        refused.data = Some(Box::new(data));
                        #[cfg(test)]
                        if let Some(hold) = &hold {
                            hold("published-failure");
                        }
                        job.published(origin.clone(), Some(refused.clone()));
                        return Box::new(move |_: &mut Owner| Err(refused));
                    }
                    Err(stopped) if stopped.kind == ErrorKind::Cancelled => {
                        return Box::new(move |_: &mut Owner| Err(stopped));
                    }
                    Err(refused) => progress.skip(batch::export_refused(&asset, &refused)),
                }
            }
            let report = progress.finish();
            Box::new(move |_: &mut Owner| value(report))
        }),
    };
    value(super::queue(owner, task, resolved)?)
}

/// One photograph's export as the owner planned it.
enum Planned {
    /// Its current entry, frozen as `export.write` freezes it; the file stem the exported file is
    /// named from ([`export::export_stem`]); and the folder the settings put it in.
    Export {
        plan: Box<ExportPlan>,
        stem: String,
        folder: PathBuf,
    },
    Skipped(crate::catalog_types::BatchSkip),
}

/// Plan one photograph's export on the owner, as `export.write` plans its current entry: left out
/// while it is in Removed; refused as the single export would be, for a notice that refuses it
/// with the plan's words, a missing or offline original with the refusal availability names and an
/// unprepared source with what it needs.
fn plan(
    owner: &mut Owner,
    asset: &AssetId,
    acknowledgements: &[crate::BatchStaleAcknowledgement],
    settings: &crate::export::settings::ExportSettings,
) -> Result<Planned, Error> {
    if let Some(skip) = batch::removed(&owner.service.connection, asset)? {
        return Ok(Planned::Skipped(skip));
    }
    // Its current entry now, held to its acknowledgement when it holds stale frozen patches: one
    // without an exactly matching acknowledgement is skipped, never exported implicitly.
    let (entry_id, stale) = owner.service.export_stale(asset, None)?;
    let acknowledgement = acknowledgements
        .iter()
        .find(|acknowledgement| acknowledgement.asset_id == *asset)
        .map(|acknowledgement| {
            (
                &acknowledgement.entry_id,
                acknowledgement.operations.as_slice(),
            )
        });
    if let Err(refused) = crate::editor::acknowledged(&entry_id, stale.clone(), acknowledgement) {
        return Ok(Planned::Skipped(crate::catalog_types::BatchSkip {
            entry_id: Some(entry_id),
            stale,
            ..batch::skip(asset, crate::editor::STALE_UNACKNOWLEDGED, refused.detail)
        }));
    }
    // The notices that refuse it are the plan's, checked before anything is prepared.
    let target = owner.service.export_target(asset, Some(&entry_id))?;
    let stage = target.evaluation.identity()?;
    let original_folder = settings.folder.resolve(target.original.as_deref());
    if let Some(notice) = export::refusing_notice(
        settings,
        (stage.width, stage.height),
        target.original.as_deref(),
    ) {
        return Err(notice.refusal());
    }
    let stem = export::export_stem(owner, asset, target.original.as_deref())?
        .ok_or_else(|| Error::validation(format!("{asset} has no file name to export under")))?;
    drop(target);
    let plan = owner.service.export_plan(asset, Some(&entry_id))?;
    // A refusing notice already left out a photograph with no folder.
    let folder = original_folder.ok_or_else(|| Error::internal("an export with no folder"))?;
    Ok(Planned::Export {
        plan: Box::new(plan),
        stem,
        folder,
    })
}

/// What the owner answered for one photograph: its answer, or the source job to wait for before
/// asking again (any source job, when the source queue was full).
enum Asked<T> {
    Answered(Result<T, Error>),
    Wait {
        job: Option<JobId>,
        ended: Receiver<()>,
    },
}

/// Ask the owner for one photograph, between two of its messages, and answer what `ask` answered:
/// its value, or the refusal the single call would have answered. A refusal for want of a prepared
/// source queues that preparation through the owner's one path, for the calling client, as its own
/// request would; the worker waits for it to end, blocked on a channel the owner answers, and asks
/// again, at most [`PREPARATIONS`] times. `Err` only when the job stops: cancelled, or its owner
/// gone. A cancel while a preparation runs takes effect when that preparation ends.
fn ask_owner<T: Send + 'static>(
    job: &JobContext<'_>,
    client: ClientId,
    ask: impl Fn(&mut Owner) -> Result<T, Error> + Clone + Send + 'static,
) -> Result<Result<T, Error>, Error> {
    let mut waited = None;
    for _ in 0..=PREPARATIONS {
        let (answer, answered) = sync_channel(1);
        let (ask, prepared) = (ask.clone(), waited.take());
        job.commit(Box::new(move |owner: &mut Owner| {
            let _ = answer.send(asked(owner, client, prepared, ask));
            Ok(Value::Null)
        }))?;
        match answered.recv() {
            Ok(Asked::Answered(answer)) => return Ok(answer),
            Ok(Asked::Wait { job: source, ended }) => {
                // The owner answers when the job ends, or drops the wait as it stops.
                let _ = ended.recv();
                job.control.checkpoint()?;
                waited = source;
            }
            Err(_) => return Err(job.control.cancelled_error()),
        }
    }
    Ok(Err(Error::preparation_required(format!(
        "its original was prepared {PREPARATIONS} times and each time replaced before it was used"
    ))))
}

/// The owner's half of [`ask_owner`]: the refusal of a preparation this photograph waited for, which
/// asking again would only queue again; otherwise `ask`'s answer, or the preparation it needs,
/// queued, with a wait for it.
fn asked<T>(
    owner: &mut Owner,
    client: ClientId,
    prepared: Option<JobId>,
    ask: impl FnOnce(&mut Owner) -> Result<T, Error>,
) -> Asked<T> {
    if let Some(job) = &prepared
        && let Ok((JobStatus::Failed, _, Some(error))) = owner.jobs.outcome_for(job, client)
    {
        return Asked::Answered(Err(error.clone()));
    }
    match ask(owner) {
        Err(refused) if refused.needs().is_some() => {
            let refused = owner.prepare(client, refused);
            let (reply, ended) = sync_channel(1);
            match refused.preparation_job().cloned() {
                Some(job) => {
                    owner.await_source(client, Some(job.clone()), reply);
                    Asked::Wait {
                        job: Some(job),
                        ended,
                    }
                }
                None if refused.retries_after_source_job() => {
                    owner.await_source(client, None, reply);
                    Asked::Wait { job: None, ended }
                }
                None => Asked::Answered(Err(refused)),
            }
        }
        answer => Asked::Answered(answer),
    }
}

/// The photograph a batch of one names, which the activity board shows it for.
fn only(assets: &[(AssetId, crate::catalog_types::AssetRowId)]) -> Option<AssetId> {
    match assets {
        [(asset, _)] => Some(asset.clone()),
        _ => None,
    }
}

fn photographs(count: usize) -> String {
    match count {
        1 => "1 photo".to_owned(),
        count => format!("{count} photos"),
    }
}

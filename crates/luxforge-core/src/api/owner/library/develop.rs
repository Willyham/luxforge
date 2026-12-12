//! `pick.plan`, `pick.develop` and `asset.send-back` on the owner. A plan and the start of a
//! Develop are made here; the Develop's files are read on the lane's worker
//! ([`LibraryLane`](super::LibraryLane)), one at a time, and committed back here in batches
//! ([`JobContext::commit`]), each one library change announced as one event. The library side is
//! `crate::library::develop`.
use super::{Call, ClientId, Commit, JobContext, Owner, Task, change, retried, selected};
use crate::{
    Error, ErrorKind, JobId, MutationRequest,
    api::{Origin, methods::value},
    catalog_types::{
        DevelopOutcome, DevelopReport, DeviceKey, FileId, FilePlace, Targets, ViewItem, Volume,
        VolumeId,
        api::{AssetTargets, PickDevelop, PickPlan},
        jobs::DEVELOP_PICKS,
    },
    editor::{library_rows, now_ms, upsert_volume},
    library::{
        develop::{
            self, BATCH_FILES, BATCH_TIME, Decided, Destination, Developed, DeviceReaders,
            OnRemovable, Plan, PlannedFile, send_back,
        },
        folders::counted,
        journal::{self, Request},
        targets::{self, NamedPlace},
    },
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, time::Instant};

/// `pick.plan`: what developing the files `targets` names — or, with none, every pick in the
/// caller's view — would do, answering a [`DevelopPlan`](crate::catalog_types::DevelopPlan).
pub(in crate::api) fn pick_plan(
    owner: &mut Owner,
    call: &Call<'_>,
    params: PickPlan,
) -> Result<Value, Error> {
    let in_view = match params.targets {
        Some(_) => Vec::new(),
        None => super::super::views::current_items(owner, call.client)?,
    };
    let files = files(owner, call.client, params.targets.as_ref(), in_view)?;
    let mut volumes = HashMap::new();
    let plan = planned(owner, files, &mut volumes)?;
    let originals = originals(owner)?;
    value(plan.answer(&volumes, originals.as_deref()))
}

/// The originals folder a Develop copies card picks into now: the person's `originals_folder`,
/// else the Pictures folder's `Luxforge` folder; none when the host knows neither. Reads the small
/// preferences file.
fn originals(owner: &Owner) -> Result<Option<PathBuf>, Error> {
    let preferences = owner.host.preferences.read()?;
    Ok(owner.host.originals_folder(&preferences))
}

/// `pick.develop`: plan as `pick.plan` does, take each event's folder from `into`, refuse picks on
/// removable media that nothing covers, and start a `develop-picks` job that reads the files on
/// the lane's worker and commits them in batches, answering a
/// [`DevelopReport`](crate::catalog_types::DevelopReport). A retry of a Develop that committed is
/// answered, after a restart too, as a finished job with the report its recorded changes give.
pub(in crate::api) fn pick_develop(
    owner: &mut Owner,
    call: &Call<'_>,
    params: PickDevelop,
) -> Result<Value, Error> {
    let in_view = match params.targets {
        Some(_) => Vec::new(),
        None => super::super::views::current_items(owner, call.client)?,
    };
    let files = files(owner, call.client, params.targets.as_ref(), in_view)?;
    if files.is_empty() {
        return Err(Error::validation("there are no picks to develop"));
    }
    let mut volumes = HashMap::new();
    let plan = planned(owner, files, &mut volumes)?;
    let (destinations, of_event) =
        develop::destinations(&owner.service.connection, &plan, &params.into, now_ms())?;
    let use_copies = params.use_copies.unwrap_or(false);
    let confirm_removable = params.confirm_removable.unwrap_or(false);
    let copy_to_originals = params.copy_to_originals.unwrap_or(false);
    // A card's picks are covered by any of the three; a device's never by `confirm_removable`,
    // since a camera's or phone's photographs are copied before they are developed.
    if !copy_to_originals {
        uncovered(&plan, &volumes, use_copies, confirm_removable)?;
    }
    let mut devices = readers(owner, &plan);
    if !devices.is_empty() {
        // A device without part reads is read whole through the preview lane's spool.
        let index_dir = owner.service.index()?.dir().to_path_buf();
        devices.with_spool(owner.catalog.previews.spool(&index_dir));
    }
    // The originals folder, when some pick may be copied into it.
    let copy_to = match copy_to_originals && plan.files.iter().any(|file| file.removable.is_some())
    {
        false => None,
        true => Some(originals(owner)?.ok_or_else(|| {
            Error::not_ready(
                "there is no originals folder to copy into: set originals_folder with \
                 preferences.set",
            )
        })?),
    };
    let count = plan.files.len();
    let origin = call.origin.clone();
    let resolved = json!({"files":plan.files,"destinations":destinations,"of_event":of_event,"use_copies":use_copies,"confirm_removable":confirm_removable,"copy_to":copy_to});
    let job = DevelopJob {
        files: plan.files,
        of_event,
        destinations,
        use_copies,
        confirm_removable,
        copy_to,
        devices,
        #[cfg(test)]
        room: owner.originals_room,
        #[cfg(not(test))]
        room: None,
        method: call.request.method.clone(),
        mutation: params.mutation,
        origin: origin.clone(),
    };
    let task = Task {
        job_id: JobId::new(),
        job: &DEVELOP_PICKS,
        asset_id: None,
        detail: Some(counted(count, "file", "files")),
        origin,
        work: Box::new(move |context| job.run(context)),
    };
    value(super::queue(owner, task, resolved)?)
}

/// `asset.send-back`: send the photographs `targets` names back as one library change — each
/// one's record deleted and its file picked again — refused, changing nothing, when any has more
/// than its Original or its original is not where the catalog looks for it.
pub(in crate::api) fn asset_send_back(
    owner: &mut Owner,
    call: &Call<'_>,
    params: AssetTargets,
) -> Result<Value, Error> {
    let request = Request::new(&call.request.method, &params.mutation);
    if let Some(answer) = retried(owner, request)? {
        return value(answer);
    }
    let assets = targets::assets(&owner.service, &params.targets, || {
        selected(owner, call.client)
    })?;
    let planned = send_back::plan(&owner.service.connection, &assets, request, now_ms())?;
    value(change(owner, &call.origin, |tx| {
        for volume in &planned.volumes {
            upsert_volume(tx, volume)?;
        }
        journal::apply(tx, request, planned.changes, send_back::label)
    })?)
}

/// The files a plan or a Develop covers, on disk or on a connected device: those `targets` names,
/// picked or not, or with none, the picked files among the items of the caller's view.
fn files(
    owner: &Owner,
    client: ClientId,
    targets: Option<&Targets>,
    in_view: Vec<ViewItem>,
) -> Result<Vec<NamedPlace>, Error> {
    if let Some(targets) = targets {
        return targets::places(&owner.service, targets, || selected(owner, client));
    }
    let file_ids: Vec<FileId> = in_view
        .into_iter()
        .filter_map(|item| match item {
            ViewItem::File(id) => Some(id),
            ViewItem::Photo(_) | ViewItem::Input(_) => None,
        })
        .collect();
    if file_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut picked = Vec::new();
    for file in targets::places(&owner.service, &Targets::Files { file_ids }, || {
        selected(owner, client)
    })? {
        if library_rows::pick_at(&owner.service.connection, &file.place)?.is_some() {
            picked.push(file);
        }
    }
    Ok(picked)
}

/// The plan of `files`, reading the catalog and the index, and what the owner last heard of the
/// connected devices: a device's file is offline unless its device is connected, and a connected
/// device's volume is named as the device names itself now.
fn planned(
    owner: &Owner,
    files: Vec<NamedPlace>,
    volumes: &mut HashMap<VolumeId, Volume>,
) -> Result<Plan, Error> {
    let table = &owner.catalog.files.devices;
    for file in &files {
        if let FilePlace::Device(locator) = &file.place
            && let Some(label) = table.label(locator.device)
            && table.connected(locator.device)
        {
            let id = locator.device.volume_id();
            volumes.entry(id.clone()).or_insert_with(|| Volume {
                id,
                mount_point: PathBuf::new(),
                label,
                removable: true,
                platform_id: None,
                last_seen_ms: now_ms(),
            });
        }
    }
    let index = owner.service.index()?;
    develop::plan(
        &owner.service.connection,
        index.connection(),
        files,
        &|device| table.connected(device),
        volumes,
    )
}

/// The connected devices a Develop of `plan` reads, as the owner knows them now: each device its
/// picks are on, by the port's handle and whether it answers part reads when it is ready, else
/// with why it cannot be read. A lookup
/// in the port's registry; no device is asked anything.
fn readers(owner: &Owner, plan: &Plan) -> DeviceReaders {
    let table = &owner.catalog.files.devices;
    let mut readers = DeviceReaders::default();
    let mut seen = Vec::new();
    let companions = plan
        .files
        .iter()
        .filter_map(|file| file.companion.as_ref().map(|companion| &companion.place));
    for place in plan.files.iter().map(|file| &file.place).chain(companions) {
        let Some(locator) = place.device() else {
            continue;
        };
        let key = locator.device;
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        match table.readable(key) {
            Some((device, name, part_reads)) => readers.ready(key, device, name, part_reads),
            None => readers.unready(
                key,
                table
                    .unreadable(key)
                    .unwrap_or_else(|| format!("{} is not connected", table.name(key))),
            ),
        }
    }
    readers
}

/// Refuse a Develop with picks on a removable volume or a connected device that nothing covers:
/// not offline, and with no copy to verify when `use_copies` is set; a card's picks are covered
/// by `confirm_removable` too, a device's never. `conflict`, naming the first such volume or
/// device, how many picks it holds and their bytes, and what would develop them.
fn uncovered(
    plan: &Plan,
    volumes: &HashMap<VolumeId, Volume>,
    use_copies: bool,
    confirm_removable: bool,
) -> Result<(), Error> {
    let mut on: Vec<(&VolumeId, u32, u32, u64)> = Vec::new();
    for file in &plan.files {
        let Some(volume) = &file.removable else {
            continue;
        };
        let device = DeviceKey::of_volume(volume).is_some();
        if (use_copies && !file.copies.is_empty()) || (confirm_removable && !device) {
            continue;
        }
        let copied = u32::from(!file.copies.is_empty());
        match on.iter_mut().find(|(known, ..)| *known == volume) {
            Some((_, count, with_copy, bytes)) => {
                *count += 1;
                *with_copy += copied;
                *bytes += file.copied_bytes();
            }
            None => on.push((volume, 1, copied, file.copied_bytes())),
        }
    }
    let Some((volume, count, with_copy, bytes)) = on.first() else {
        return Ok(());
    };
    let label = volumes
        .get(*volume)
        .map_or_else(|| volume.to_string(), |known| known.label.clone());
    let picks = counted(*count as usize, "pick is", "picks are");
    let device = DeviceKey::of_volume(volume).is_some();
    let (on, remedy) = match (device, *with_copy > 0) {
        (false, true) => (
            "the removable volume",
            "copy_to_originals copies them to the originals folder, use_copies develops them \
             from their copies in indexed folders, confirm_removable from the volume itself",
        ),
        (false, false) => (
            "the removable volume",
            "copy_to_originals copies them to the originals folder; they have no copy in an \
             indexed folder; confirm_removable develops them from the volume itself",
        ),
        (true, true) => (
            "the connected device",
            "a camera's or phone's photographs must be copied before they are developed: \
             copy_to_originals copies them to the originals folder, use_copies develops them \
             from their copies in indexed folders; confirm_removable does not cover them",
        ),
        (true, false) => (
            "the connected device",
            "a camera's or phone's photographs must be copied before they are developed: \
             copy_to_originals copies them to the originals folder; they have no copy in an \
             indexed folder; confirm_removable does not cover them",
        ),
    };
    let kind = if device { "device" } else { "card" };
    Err(
        Error::conflict(format!("{picks} on {on} {label}: {remedy}")).with_data(json!({
            "volume_id": volume, "label": label, "kind": kind, "count": count,
            "with_copy": with_copy, "bytes": bytes,
        })),
    )
}

/// A Develop's work on the lane's worker: its planned files, event by event, each event's folder,
/// and how to treat removable media.
struct DevelopJob {
    files: Vec<PlannedFile>,
    /// Each event's folder: an index into `destinations`.
    of_event: Vec<usize>,
    destinations: Vec<Destination>,
    use_copies: bool,
    confirm_removable: bool,
    /// The originals folder card and device picks are copied into, with `copy_to_originals`.
    copy_to: Option<PathBuf>,
    /// The connected devices its picks are on, as the owner found them when it started.
    devices: DeviceReaders,
    /// The free space a test says the originals folder's volume has.
    room: Option<u64>,
    method: String,
    mutation: MutationRequest,
    origin: Origin,
}

impl DevelopJob {
    /// Run on the worker, answering the owner's half: the report, or the cancel.
    fn run(self, job: &JobContext<'_>) -> Commit {
        match self.develop(job) {
            Ok(report) => Box::new(move |_| value(report)),
            Err(error) => Box::new(move |_| Err(error)),
        }
    }

    /// Read each file and commit them in batches — the first as soon as one file is read, then
    /// up to [`BATCH_FILES`] files or [`BATCH_TIME`], never across an event — reporting progress
    /// after each file. A file that fails is reported and stays picked; a batch the owner refuses
    /// reports each of its files. A cancel stops before the next file, or before a batch commits,
    /// and ends the job cancelled, keeping every batch committed so far.
    fn develop(self, job: &JobContext<'_>) -> Result<DevelopReport, Error> {
        let total = self.files.len();
        // A Develop of one file is what opening a file is: what it reads is kept for the
        // preparation that follows. A larger one keeps nothing, holding one file at a time.
        let keep = total == 1;
        // The picks to copy into the originals folder, and whether it has room for them, before
        // anything is read: a pick a copy in an indexed folder may cover counts too.
        let copying: Vec<&PlannedFile> = match &self.copy_to {
            Some(_) => self
                .files
                .iter()
                .filter(|file| file.removable.is_some() && file.offline.is_none())
                .collect(),
            None => Vec::new(),
        };
        if let (Some(originals), false) = (&self.copy_to, copying.is_empty()) {
            let bytes = copying.iter().map(|file| file.copied_bytes()).sum();
            develop::copy::preflight(originals, bytes, self.room)?;
        }
        let copy_total = copying.len();
        let copied = std::cell::Cell::new(0_usize);
        let removable = OnRemovable {
            use_copies: self.use_copies,
            copy_to: self.copy_to.as_deref(),
            confirm_removable: self.confirm_removable,
            devices: &self.devices,
        };
        let mut report = DevelopReport::default();
        let mut batch: Vec<Developed> = Vec::new();
        let mut gathering = Instant::now();
        let mut first = true;
        for (at, file) in self.files.iter().enumerate() {
            job.control.checkpoint()?;
            if batch.is_empty() {
                gathering = Instant::now();
            }
            let copying = || {
                copied.set(copied.get() + 1);
                job.control.set_phase(COPYING);
                job.control.set_progress(
                    Some(at as f64 / total.max(1) as f64),
                    &format!("Copying {} of {copy_total}", copied.get()),
                );
            };
            match develop::develop_file(
                file,
                removable,
                keep,
                job.control,
                &|phase| job.pause(phase),
                &copying,
            ) {
                Ok(developed) => batch.push(developed),
                Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
                Err(error) => report
                    .failed
                    .push(develop::failure(&file.place, None, &error)),
            }
            let done = at + 1;
            if copy_total > 0 {
                job.control.set_phase(DEVELOPING);
            }
            job.control.set_progress(
                Some(done as f64 / total.max(1) as f64),
                &format!("{done} of {total}"),
            );
            let event_ends = self
                .files
                .get(done)
                .is_none_or(|next| next.event != file.event);
            let full = first || batch.len() >= BATCH_FILES || gathering.elapsed() >= BATCH_TIME;
            if batch.is_empty() || !(full || event_ends) {
                continue;
            }
            first = false;
            let files = std::mem::take(&mut batch);
            let picks: Vec<FilePlace> = files.iter().map(|file| file.pick.clone()).collect();
            let destination = self.destinations[self.of_event[file.event]].clone();
            let (method, mutation, origin, job_id) = (
                self.method.clone(),
                self.mutation.clone(),
                self.origin.clone(),
                job.job_id().clone(),
            );
            let committed = job.commit(Box::new(move |owner: &mut Owner| {
                commit(
                    owner,
                    &job_id,
                    &origin,
                    Request::new(&method, &mutation),
                    &destination,
                    files,
                )
            }));
            match committed {
                Ok(answer) => {
                    let part: DevelopReport = serde_json::from_value(answer).map_err(|error| {
                        Error::internal(format!("cannot read a batch's report: {error}"))
                    })?;
                    report.developed.extend(part.developed);
                    report.failed.extend(part.failed);
                    report.changes.extend(part.changes);
                }
                Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
                Err(error) => report.failed.extend(
                    picks
                        .iter()
                        .map(|pick| develop::failure(pick, None, &error)),
                ),
            }
        }
        Ok(report)
    }
}

/// The develop job's phase while it copies a pick into the originals folder.
const COPYING: &str = "copying";
/// The develop job's phase between copies, once a Develop copies anything.
const DEVELOPING: &str = "developing";

/// Commit one batch on the owner, as one library change of the Develop's request: decide what each
/// file becomes, then write them. A change the catalog refuses reports every file of the batch
/// with its refusal and changes nothing. What a one-file Develop kept of its committed file is
/// kept by the service for the preparation that follows ([`EditorService::keep_read`]). The
/// photographs a committed batch newly created count toward the job's `images.added` at once
/// ([`Jobs::usage_added`]), so a Develop cancelled or failing later still counts them. Answers the
/// batch's report.
///
/// [`EditorService::keep_read`]: crate::EditorService::keep_read
/// [`Jobs::usage_added`]: crate::jobs::Jobs::usage_added
fn commit(
    owner: &mut Owner,
    job_id: &JobId,
    origin: &Origin,
    request: Request<'_>,
    destination: &Destination,
    files: Vec<Developed>,
) -> Result<Value, Error> {
    let now = now_ms();
    let (mut decided, refused) = develop::decide(&owner.service, files, now)?;
    let mut report = DevelopReport {
        failed: refused.iter().map(develop::Refused::failure).collect(),
        ..DevelopReport::default()
    };
    if decided.is_empty() {
        return value(report);
    }
    let artifact_root = owner.service.artifact_root().to_path_buf();
    match change(owner, origin, |tx| {
        develop::write(tx, request, &artifact_root, destination, &decided, now)
    }) {
        Ok(answer) => {
            let catalog = &owner.service.connection;
            report.developed = decided
                .iter()
                .map(|decided| {
                    let folder = develop::folder_of(catalog, decided.asset_id())?;
                    let chosen = decided.chosen(catalog, destination, &folder)?;
                    Ok(decided.reported(folder, chosen))
                })
                .collect::<Result<_, Error>>()?;
            report.changes.extend(answer.change);
            let created = report
                .developed
                .iter()
                .filter(|pick| pick.outcome == DevelopOutcome::Created)
                .count();
            owner.jobs.usage_added(job_id, created as u64);
            if let Some(read) = decided.iter_mut().find_map(Decided::take_read) {
                owner.service.keep_read(read);
            }
        }
        Err(error) => report.failed.extend(
            decided
                .iter()
                .map(|decided| develop::failure(&decided.developed.pick, None, &error)),
        ),
    }
    value(report)
}

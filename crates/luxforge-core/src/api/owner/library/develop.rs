//! `pick.plan`, `pick.develop` and `asset.send-back` on the owner. A plan and the start of a
//! Develop are made here; the Develop's files are read on the lane's worker
//! ([`LibraryLane`](super::LibraryLane)), one at a time, and committed back here in batches
//! ([`JobContext::commit`]), each one library change announced as one event. The library side is
//! `crate::library::develop`.
use super::{Call, ClientId, Commit, JobContext, Owner, Task, change, retried, selected};
use crate::{
    Error, ErrorKind, JobId, MutationRequest,
    api::{Origin, methods::value},
    capabilities::host::FreeSpace,
    catalog_types::{
        DevelopOutcome, DevelopReport, FileId, FileLocation, RemovableKind, Targets, ViewItem,
        Volume, VolumeId,
        api::{AssetTargets, PickDevelop, PickPlan},
        jobs::DEVELOP_PICKS,
    },
    editor::{library_rows, now_ms, upsert_volume},
    library::{
        develop::{
            self, BATCH_FILES, BATCH_TIME, Decided, Destination, Developed, Devices, Plan,
            PlannedFile, Removable, copy, send_back,
        },
        folders::counted,
        journal::{self, Request},
        targets::{self, NamedFile},
    },
};
use luxforge_devices::{DeviceId, DevicePort};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Instant};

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
    let (plan, _) = planned(owner, files, &mut volumes)?;
    // The folder a copying Develop would copy into, when the host has one.
    let originals = owner.host.originals_folder().ok();
    value(plan.answer(&volumes, originals.as_deref()))
}

/// `pick.develop`: plan as `pick.plan` does, take each event's folder from `into`, refuse picks on
/// removable media and connected devices that nothing covers ([`uncovered`]), and start a
/// `develop-picks` job that reads the files on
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
    let (plan, connected) = planned(owner, files, &mut volumes)?;
    let (destinations, of_event) =
        develop::destinations(&owner.service.connection, &plan, &params.into, now_ms())?;
    let use_copies = params.use_copies.unwrap_or(false);
    let confirm_removable = params.confirm_removable.unwrap_or(false);
    let copy_to_originals = params.copy_to_originals.unwrap_or(false);
    let covering = Covering {
        use_copies,
        confirm_removable,
        copy_to_originals,
    };
    uncovered(&plan, &volumes, covering)?;
    // The originals folder is read only when some pick is copied into it, so a Develop of files
    // on a fixed disk needs none.
    let mut removable = Removable {
        use_copies,
        confirm_removable,
        copy_to: None,
    };
    let copied =
        |file: &PlannedFile| on_removable(file) && (file.on_device() || !confirm_removable);
    if copy_to_originals && plan.files.iter().any(copied) {
        removable.copy_to = Some(owner.host.originals_folder()?);
    }
    // The connected devices the picks are on, which the worker reads them through. The port is
    // asked for only then: a device is connected only while the flag is on.
    let devices: Vec<(VolumeId, DeviceId)> = connected
        .into_iter()
        .filter(|(volume, _)| {
            let on = |file: &PlannedFile| file.removable.as_ref() == Some(&volume.id);
            plan.files.iter().any(on)
        })
        .map(|(volume, id)| (volume.id, id))
        .collect();
    let port = (!devices.is_empty()).then(|| owner.host.device_port());
    let count = plan.files.len();
    let origin = call.origin.clone();
    let resolved = json!({"files":plan.files,"destinations":destinations,"of_event":of_event,"use_copies":use_copies,"confirm_removable":confirm_removable,"copy_to":removable.copy_to});
    let job = DevelopJob {
        files: plan.files,
        of_event,
        destinations,
        removable,
        port,
        devices,
        free_space: owner.host.free_space(),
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

/// The files a plan or a Develop covers: those `targets` names, picked or not, or with none, the
/// picked files among the items of the caller's view.
fn files(
    owner: &Owner,
    client: ClientId,
    targets: Option<&Targets>,
    in_view: Vec<ViewItem>,
) -> Result<Vec<NamedFile>, Error> {
    if let Some(targets) = targets {
        return targets::files(&owner.service, targets, || selected(owner, client));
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
    for file in targets::files(&owner.service, &Targets::Files { file_ids }, || {
        selected(owner, client)
    })? {
        if library_rows::pick_at(&owner.service.connection, &file.path)?.is_some() {
            picked.push(file);
        }
    }
    Ok(picked)
}

/// The plan of `files`, reading the catalog and the index, with the devices connected and
/// unlocked now, as the index lane last reported them: a pick on any other device is offline.
fn planned(
    owner: &Owner,
    files: Vec<NamedFile>,
    volumes: &mut HashMap<VolumeId, Volume>,
) -> Result<(Plan, Vec<(Volume, DeviceId)>), Error> {
    let index = owner.service.index()?;
    let connected = owner.catalog.files.ready_devices();
    let devices: Vec<Volume> = connected.iter().map(|(volume, _)| volume.clone()).collect();
    let plan = develop::plan(
        &owner.service.connection,
        index.connection(),
        files,
        volumes,
        &devices,
    )?;
    Ok((plan, connected))
}

/// Whether a planned file is on removable media, or a device, that is connected.
fn on_removable(file: &PlannedFile) -> bool {
    file.removable.is_some() && file.offline.is_none()
}

/// What a `pick.develop` request said of its picks on removable media and connected devices.
#[derive(Clone, Copy)]
struct Covering {
    use_copies: bool,
    confirm_removable: bool,
    copy_to_originals: bool,
}

impl Covering {
    /// Whether something develops `file`, a pick on a connected card or device: a copy to verify
    /// in an indexed folder with `use_copies`, a copy made in the originals folder with
    /// `copy_to_originals`, or, for a card's pick only, the card itself with `confirm_removable`.
    fn covers(self, file: &PlannedFile) -> bool {
        (self.use_copies && !file.copies.is_empty())
            || self.copy_to_originals
            || (self.confirm_removable && !file.on_device())
    }
}

/// Refuse a Develop with picks on a removable volume or a connected device that nothing covers
/// ([`Covering::covers`]); offline picks are not among them. `conflict`, naming the first such
/// volume, how many of its picks are uncovered and their bytes, how many of those have a copy in
/// an indexed folder and theirs, and what would develop them. A device's picks are never
/// developed where they are, so `confirm_removable` alone leaves them uncovered.
fn uncovered(
    plan: &Plan,
    volumes: &HashMap<VolumeId, Volume>,
    covering: Covering,
) -> Result<(), Error> {
    struct On<'a> {
        volume: &'a VolumeId,
        count: u32,
        with_copy: u32,
        bytes: u64,
        with_copy_bytes: u64,
    }
    let mut on: Vec<On<'_>> = Vec::new();
    for file in &plan.files {
        let Some(volume) = &file.removable else {
            continue;
        };
        if covering.covers(file) {
            continue;
        }
        let at = match on.iter().position(|known| known.volume == volume) {
            Some(at) => at,
            None => {
                on.push(On {
                    volume,
                    count: 0,
                    with_copy: 0,
                    bytes: 0,
                    with_copy_bytes: 0,
                });
                on.len() - 1
            }
        };
        let group = &mut on[at];
        group.count += 1;
        group.bytes += file.copy_bytes();
        if !file.copies.is_empty() {
            group.with_copy += 1;
            group.with_copy_bytes += file.copy_bytes();
        }
    }
    let Some(first) = on.first() else {
        return Ok(());
    };
    let label = volumes
        .get(first.volume)
        .map_or_else(|| first.volume.to_string(), |known| known.label.clone());
    let picks = counted(first.count as usize, "pick is", "picks are");
    let device = first.volume.is_device();
    let (kind, place) = if device {
        (RemovableKind::Device, "connected device")
    } else {
        (RemovableKind::Card, "removable volume")
    };
    let remedy = match (device, first.with_copy > 0) {
        (true, true) => {
            "use_copies develops them from their copies in indexed folders, copy_to_originals \
             from copies it makes in the originals folder; confirm_removable does not apply to a \
             device, whose files have no path"
        }
        (true, false) => {
            "they have no copy in an indexed folder; copy_to_originals copies them to the \
             originals folder; confirm_removable does not apply to a device, whose files have no \
             path"
        }
        (false, true) => {
            "use_copies develops them from their copies in indexed folders, copy_to_originals \
             from copies it makes in the originals folder, confirm_removable from the volume \
             itself"
        }
        (false, false) => {
            "they have no copy in an indexed folder; copy_to_originals copies them to the \
             originals folder, confirm_removable develops them from the volume itself"
        }
    };
    Err(
        Error::conflict(format!("{picks} on the {place} {label}: {remedy}")).with_data(json!({
            "volume_id": first.volume,
            "label": label,
            "kind": kind,
            "count": first.count,
            "with_copy": first.with_copy,
            "bytes": first.bytes,
            "with_copy_bytes": first.with_copy_bytes,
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
    removable: Removable,
    /// The host's device port and the connected devices the picks are on, when any is on one.
    port: Option<Arc<dyn DevicePort>>,
    devices: Vec<(VolumeId, DeviceId)>,
    /// How much room the originals folder's volume has, asked before the first copy.
    free_space: FreeSpace,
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
        // The picks copied into the originals folder, unless a copy in an indexed folder stands
        // for one: their folder and its room are checked before anything is copied.
        let copied: Vec<&PlannedFile> = self
            .files
            .iter()
            .filter(|file| self.removable.copies(file))
            .collect();
        if let Some(originals) = self
            .removable
            .copy_to
            .as_deref()
            .filter(|_| !copied.is_empty())
        {
            let mut names = Vec::new();
            for file in copied
                .iter()
                .filter(|file| !self.removable.may_use_copy(file))
            {
                let dir = copy::folder(originals, file.day);
                for (path, len) in std::iter::once((&file.path, file.bytes))
                    .chain(file.pair.iter().map(|pair| (&pair.path, pair.bytes)))
                {
                    if let Some(name) = path.file_name() {
                        names.push((dir.clone(), name.into_owned(), len));
                    }
                }
            }
            let wanted: Vec<copy::Wanted<'_>> = names
                .iter()
                .map(|(dir, name, len)| copy::Wanted {
                    dir: dir.clone(),
                    name: name.as_ref(),
                    len: *len,
                })
                .collect();
            copy::preflight(originals, &wanted, &self.free_space)?;
        }
        // Each device's request queue, for as long as the job reads from it.
        let devices = match &self.port {
            Some(port) => Devices::open(port.as_ref(), &self.devices, job.shared_control()),
            None => Devices::default(),
        };
        let copies = copied.len();
        drop(copied);
        let mut copying = 0;
        // A Develop of one file is what opening a file is: what it reads is kept for the
        // preparation that follows. A larger one keeps nothing, holding one file at a time.
        let keep = total == 1;
        let mut report = DevelopReport::default();
        let mut batch: Vec<Developed> = Vec::new();
        let mut gathering = Instant::now();
        let mut first = true;
        for (at, file) in self.files.iter().enumerate() {
            job.control.checkpoint()?;
            if batch.is_empty() {
                gathering = Instant::now();
            }
            if self.removable.copies(file) {
                copying += 1;
                job.control.set_progress(
                    Some(at as f64 / total.max(1) as f64),
                    &format!("Copying {copying} of {copies}"),
                );
            }
            let pause = |phase| job.pause(phase);
            match develop::develop_file(file, &self.removable, &devices, keep, job.control, &pause)
            {
                Ok(developed) => batch.push(developed),
                Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
                Err(error) => report
                    .failed
                    .push(develop::failure(&file.path, None, &error)),
            }
            let done = at + 1;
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
            let paths: Vec<FileLocation> = files.iter().map(|file| file.pick.clone()).collect();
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
                    paths
                        .iter()
                        .map(|path| develop::failure(path, None, &error)),
                ),
            }
        }
        Ok(report)
    }
}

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

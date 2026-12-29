//! The preview lane on the owner: its queue and workers (`crate::previews`), who wants each task,
//! the jobs clients read, each client's view job and its progress, the failures and deferrals the
//! lane remembers, waking clients whose previews were written, the handler of `preview.read`
//! (`crate::catalog_types::api`), in `previews/regions.rs` the region jobs of `preview.region` on
//! their own worker, and in `previews/renders.rs` developed photographs' previews: their render
//! jobs on the render worker, the camera preview each shows until its first render, and following
//! every commit.
//!
//! Everything here is SQL and bookkeeping on the owner thread: a request reads the file's index
//! row and its preview rows in one query, stats the one cached file it answers with, and queues a
//! task; the workers read, decode, encode and write (performance rule 5).
//!
//! - **Tasks and jobs.** A task is one file's tier, or the camera preview of a developed
//!   photograph's tier (`crate::previews::CameraSource`). A client's `preview.read` that finds no
//!   valid tier of a file queues the task, or joins it, and answers its job: one catalog job per
//!   task, whose result is the [`PreviewInfo`](crate::catalog_types::PreviewInfo), shared by
//!   interest (`Jobs::open_catalog_shared`) as a source job is — every client that asks joins it,
//!   keeps the same job id and reads it. A client's `job.cancel` of it, or its disconnect, releases
//!   that client's interest: it is woken for the task no more ([`PreviewsLane::released`]), and
//!   only when the last interested client leaves does the job end `cancelled` and the task leave
//!   the queue, or stop while it runs, unless a view still wants it. A client that never asked for
//!   it is refused `conflict` while one waits for it ([`waiting`]). These jobs are too short for
//!   rows of their own on the activity board.
//! - **View jobs.** [`want_view_items`] queues, in the background, the grid tiers a client's view
//!   lacks, as one catalog job per client ("Reading previews", `n of N`), which replaces the
//!   client's previous one and whose cancel drops the tasks it alone wanted. For a developed
//!   photograph with no grid row at all that is its camera preview only, never a render: renders
//!   run for what is visible or looked ahead to.
//! - **Waking.** A client that asked ([`OwnerHandle::watch_previews`]) is woken, on the owner
//!   thread, when something its own request waits on is written or ends — a task its
//!   `preview.read` was answered `queued` for (each stage of a file's grid tier; a photograph's
//!   camera preview and its render), or its `preview.region` — and reads `preview.read` again
//!   for the cells it waits on: nothing polls. A view job's progress wakes nobody: a client reads
//!   it from the activity board, as any job's.
//! - **Failures.** A file that cannot give a tier — no usable preview Luxforge can develop, a
//!   corrupt file, one past a limit — is remembered, per tier and signature, in memory only: its
//!   grid reports `unavailable` and `preview.read` answers the failure until the file changes or
//!   Luxforge restarts.
//! - **The development fallback.** A RAW with no usable preview (the Canon EOS R5 Mark II's and
//!   R8's H.265-only files) is developed neutrally for a visible or look-ahead task, one RAW at a
//!   time in the process, and its tier labelled `developed`. A background task — a view job's —
//!   never develops: it ends deferred, counted done in its view job's progress and not failed, is
//!   remembered per tier and signature so views do not read it again, and its grid stays
//!   `pending` until a visible request develops it. A background `preview.read` of it answers
//!   `not-ready`.
//! - **The kept development.** The one development the process keeps (`previews::region`) is
//!   released when a client's view is replaced, when the last client that asked for a region or
//!   was served a developed tier disconnects, and when the lane stops; every cancel of running
//!   work wakes the callers waiting for the development, so a cancelled one returns at once.
//! - **Leaving the catalog.** [`forget_photographs`], for `asset.send-back` and
//!   `catalog.empty-removed` once they commit: the photographs' waiting and running renders and
//!   camera previews are cancelled, what the lane remembers of them forgotten, their rows deleted
//!   on the owner and their files removed on a short-lived thread.
use super::{
    Call, ClientId, EventWake, Owner, OwnerHandle, OwnerMessage,
    catalog::{CatalogMessage, Poster},
};
use crate::api::{Origin, announce_once};
use crate::{
    EditorService, Error, ErrorKind, JobId,
    activity::{ActivityBoard, ActivitySpec},
    catalog_types::{
        AssetRowId, DeviceKey, FileId, PreviewAnswer, PreviewItem, PreviewOrigin, PreviewPriority,
        PreviewState, PreviewTier, SHARED_PREVIEW_BUDGET_BYTES, ViewItem, api::PreviewRead,
        jobs::PREVIEW_EXTRACT,
    },
    jobs::{CatalogOpened, JobControl, JobKind, Jobs, Output},
    previews::{
        self, CameraSource, DeviceAccess, Failures, Outcome, Post, Queue, RegionDone, RenderDone,
        Spool, Store, Task, TaskKey, WorkerEvent, Workers, region,
    },
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// The reason a view job ends when a newer view replaces it.
const REPLACED: &str = "replaced by a newer view";
/// The reason a view job ends when its client disconnects.
const DISCONNECTED: &str = "the client disconnected";
/// The reason a task stops when nobody wants it any more.
const UNWANTED: &str = "no request or view wants this preview any more";
/// The reason a photograph's preview work ends when the photograph leaves the catalog.
const LEFT_THE_CATALOG: &str = "the photo left the catalog";
/// Why `job.cancel` of a preview's job is refused to a client that never asked for it while
/// another client waits for it.
const WAITING: &str = "another client is waiting for this preview";

/// The refusal of `job.cancel` of `job_id`, a preview's job another client waits for, to a client
/// that never asked for it: `conflict`, naming the job.
pub(super) fn waiting(job_id: &JobId) -> Error {
    Error::conflict(WAITING).with_data(json!({ "job_id": job_id }))
}

mod regions;
mod renders;
pub(in crate::api) use regions::preview_region;
pub(in crate::api::owner) use renders::follow_changes;

/// The preview lane's state on the owner.
pub(super) struct PreviewsLane {
    poster: Poster,
    board: Arc<ActivityBoard>,
    /// The bytes the loupe and large tiers may take together.
    budget: u64,
    queue: Queue,
    /// The tasks of connected devices' files, in the same order, for the device worker.
    device_queue: Queue,
    /// Every queued or running task and who wants it.
    tasks: HashMap<TaskKey, Wanted>,
    /// Which task each client-requested job is.
    jobs: HashMap<JobId, TaskKey>,
    /// Started with the first task.
    workers: Option<Workers>,
    /// The one worker of connected devices' files, started with the first such task.
    device_workers: Option<Workers>,
    /// The device spool, made on first use (`previews::Spool`).
    spool: Option<Arc<Spool>>,
    views: HashMap<ClientId, View>,
    wakers: HashMap<ClientId, EventWake>,
    failures: Failures,
    /// The RAWs a background task found with no usable preview and did not develop, per tier and
    /// signature, each with the `not-ready` error a background request answers.
    deferred: Failures,
    /// The clients that asked for a region or were served a developed tier: when the last of them
    /// disconnects, the kept development is released.
    developing: BTreeSet<ClientId>,
    /// The photographs a view's want has found with a grid row of any kind, which a later view need
    /// not read again: 100,000 of them take the owner longer to read than the view itself. Emptied
    /// when photographs leave the catalog, whose rows may be given to later ones. A row collected
    /// since costs only its background camera preview: a cell on screen asks for its own.
    gridded: HashSet<AssetRowId>,
    regions: regions::Regions,
    renders: renders::Renders,
    #[cfg(test)]
    develop: Option<previews::DevelopHook>,
    #[cfg(test)]
    hold: Option<Arc<luxforge_testbase::Gate>>,
    #[cfg(test)]
    stage_hold: Option<Arc<luxforge_testbase::Gate>>,
    /// Every task handed to a worker, in order, for the tests of the lane's order.
    #[cfg(test)]
    dispatched: Vec<TaskKey>,
}

/// One queued or running task and who wants it.
struct Wanted {
    /// The run's own cancel flag and render token, cancelled only when nobody wants the task.
    control: Arc<JobControl>,
    /// The highest priority it was asked for.
    priority: PreviewPriority,
    /// The job clients' requests share, while a client that asked for this tier itself still
    /// wants it: the job table holds who.
    job: Option<JobId>,
    /// The clients whose view jobs want it.
    views: BTreeSet<ClientId>,
    /// The clients that asked for it and have not left it, woken when it writes a preview or ends.
    waiters: BTreeSet<ClientId>,
    /// A photograph's render waits on it: its camera preview is the fallback until the render.
    for_render: bool,
    /// For a photograph's camera preview, its original as the catalog records it.
    camera: Option<Arc<CameraSource>>,
    /// The connected device its file is on, whose worker makes it; none for a file on disk.
    device: Option<DeviceKey>,
    running: bool,
    /// Its photograph left the catalog while it ran ([`forget_photographs`]): whatever it answers
    /// is nobody's. It runs again only for a request that joined it since — a later photograph
    /// given the same row — whose original is then its `camera`.
    forgotten: bool,
}

impl Wanted {
    fn new(priority: PreviewPriority) -> Self {
        Self {
            control: JobControl::new(),
            priority,
            job: None,
            views: BTreeSet::new(),
            waiters: BTreeSet::new(),
            for_render: false,
            camera: None,
            device: None,
            running: false,
            forgotten: false,
        }
    }

    fn wanted(&self) -> bool {
        self.job.is_some() || !self.views.is_empty() || self.for_render
    }

    /// Every client to wake when it writes a preview or ends: those whose own requests wait on
    /// it, never a view's.
    fn clients(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.waiters.iter().copied()
    }
}

/// One client's view job: the grid tiers its view lacked when it was evaluated.
struct View {
    job_id: JobId,
    control: Arc<JobControl>,
    /// The items' tiers it reads: files' and photographs' camera previews alike, less those of
    /// photographs that left the catalog while it ran.
    total: usize,
    failed: usize,
    /// Tiers of RAWs with no usable preview, left for a visible request to develop: done, not
    /// failed.
    deferred: usize,
    /// The tasks it still waits on.
    pending: HashSet<TaskKey>,
    /// Whether one of its tasks wrote a file's complete grid tier, and with it the tier's
    /// brightness fingerprint: a view grouped before then may hold a metadata-less bracket it
    /// called a burst, so the view's end advances the index's revision ([`fingerprints_written`]).
    fingerprinted: bool,
    /// The digest of the items it was made for: a view evaluated again into the same items keeps
    /// this job rather than reading and queuing the same previews again.
    items: u64,
}

impl View {
    fn progress(&self) {
        let done = self.total - self.pending.len();
        self.control.set_progress(
            Some(done as f64 / self.total as f64),
            &format!("{done} of {}", self.total),
        );
    }

    /// The job's result once nothing is pending: `{items, read, deferred, failed}`, `items`
    /// counting every tier it read, a file's or a photograph's.
    fn result(&self) -> Output {
        Output::Value(json!({
            "items": self.total,
            "read": self.total - self.failed - self.deferred,
            "deferred": self.deferred,
            "failed": self.failed,
        }))
    }
}

/// What the preview lane's workers post back, and what the lane's own handle sends it.
pub(super) enum PreviewsMessage {
    /// Wake this client when a preview it waits on is written ([`OwnerHandle::watch_previews`]).
    Watch {
        client: ClientId,
        wake: EventWake,
    },
    Worker(WorkerEvent),
    /// The region worker finished a job.
    Region(RegionDone),
    /// The render worker finished a render.
    Render(RenderDone),
    /// Hold every task handed out from now on at this gate, or stop holding them.
    #[cfg(test)]
    Hold(Option<Arc<luxforge_testbase::Gate>>),
    /// Hold every region job handed out from now on at this gate, or stop holding them.
    #[cfg(test)]
    HoldRegions(Option<Arc<luxforge_testbase::Gate>>),
    /// Hold every render handed out from now on at this gate, or stop holding them.
    #[cfg(test)]
    HoldRenders(Option<Arc<luxforge_testbase::Gate>>),
    /// Answer the renders handed out so far, in order.
    #[cfg(test)]
    RendersDispatched(
        std::sync::mpsc::SyncSender<Vec<(crate::AssetId, crate::EntryId, Vec<PreviewTier>)>>,
    ),
    /// Bound the render queue at this many renders.
    #[cfg(test)]
    RenderCapacity(usize),
    /// Develop a RAW with no usable preview through this hook from now on, or through the
    /// production development again.
    #[cfg(test)]
    Develop(Option<previews::DevelopHook>),
    /// Hold every grid task handed out from now on after its thumbnail stage, or stop.
    #[cfg(test)]
    HoldStages(Option<Arc<luxforge_testbase::Gate>>),
    /// Set the loupe and large tiers' budget.
    #[cfg(test)]
    Budget(u64),
    /// Answer the tasks handed out so far, in order.
    #[cfg(test)]
    Dispatched(std::sync::mpsc::SyncSender<Vec<TaskKey>>),
    /// Call [`want_view_items`] for this client, as `browse.view` does.
    #[cfg(test)]
    WantView {
        client: ClientId,
        items: Vec<ViewItem>,
        reply: std::sync::mpsc::SyncSender<Result<Option<JobId>, Error>>,
    },
    /// Answer [`PreviewsLane::grid_states`] for these files.
    #[cfg(test)]
    GridStates {
        files: Vec<FileId>,
        reply: std::sync::mpsc::SyncSender<Result<Vec<PreviewState>, Error>>,
    },
    /// Answer [`PreviewsLane::view_grid_states`] for these items.
    #[cfg(test)]
    ViewGridStates {
        items: Vec<ViewItem>,
        reply: std::sync::mpsc::SyncSender<Result<Vec<PreviewState>, Error>>,
    },
    /// Call [`forget_photographs`] for these photographs, as the library's handlers do after they
    /// commit.
    #[cfg(test)]
    Forget {
        assets: Vec<crate::AssetId>,
        reply: std::sync::mpsc::SyncSender<()>,
    },
}

impl OwnerHandle {
    /// Wake `client` whenever something its own request waits on is written or ends: a tier its
    /// `preview.read` was answered `queued` for, once per stage it waits on (a file's grid tier's
    /// thumbnail and its embedded preview; a photograph's camera preview and its render), or its
    /// `preview.region`. A view job's progress wakes nobody; the activity board carries it. `wake`
    /// runs on the owner thread and must only post a signal; the client then reads `preview.read`
    /// again for the cells it waits on. A later call replaces the waker, and disconnecting the
    /// client drops it.
    pub fn watch_previews(&self, client: ClientId, wake: EventWake) {
        let _ = self
            .sender
            .send(OwnerMessage::Catalog(CatalogMessage::Previews(
                PreviewsMessage::Watch { client, wake },
            )));
    }
}

impl PreviewsLane {
    pub(super) fn new(poster: Poster, board: Arc<ActivityBoard>) -> Self {
        Self {
            poster,
            board,
            budget: SHARED_PREVIEW_BUDGET_BYTES,
            queue: Queue::default(),
            device_queue: Queue::default(),
            tasks: HashMap::new(),
            jobs: HashMap::new(),
            workers: None,
            device_workers: None,
            spool: None,
            views: HashMap::new(),
            wakers: HashMap::new(),
            failures: Failures::default(),
            deferred: Failures::default(),
            developing: BTreeSet::new(),
            gridded: HashSet::new(),
            regions: regions::Regions::default(),
            renders: renders::Renders::default(),
            #[cfg(test)]
            develop: None,
            #[cfg(test)]
            hold: None,
            #[cfg(test)]
            stage_hold: None,
            #[cfg(test)]
            dispatched: Vec::new(),
        }
    }

    /// A client has gone: its waker goes, it is woken for no task, its view job ends, dropping the
    /// tasks only it wanted, its region job is cancelled and its region answer removed, and the
    /// kept development is released when it was the last client that used it. Its interest in the
    /// jobs its preview requests share has left them already (`Jobs::disconnect`), and a job it was
    /// the last to want has ended through [`Self::cancelled`].
    pub(super) fn disconnect(&mut self, client: ClientId, jobs: &mut Jobs) {
        self.wakers.remove(&client);
        for wanted in self.tasks.values_mut() {
            wanted.waiters.remove(&client);
        }
        if let Some(view) = self.views.get(&client) {
            let job_id = view.job_id.clone();
            jobs.cancel(&job_id, DISCONNECTED);
            self.end_view(client, jobs);
        }
        self.regions.disconnect(client, jobs);
        self.renders.disconnect(client);
        if self.developing.remove(&client) && self.developing.is_empty() {
            region::release_development();
        }
    }

    /// The job table stopped one of this lane's jobs — `job.cancel` of a view job, a region or a
    /// commit's re-render, or the last interested client leaving a request's job by a cancel or a
    /// disconnect: a view job drops the tasks only it wanted; a request's job ends `cancelled` and
    /// leaves its task, which is removed from the queue, or stopped while it runs, when no view
    /// still wants it; a render's tier is rendered still while another of its jobs wants it.
    pub(super) fn cancelled(&mut self, job_id: &JobId, jobs: &mut Jobs) {
        if self.regions.cancelled(job_id, jobs) || self.renders.cancelled(job_id, jobs) {
            return;
        }
        if let Some(client) = self
            .views
            .iter()
            .find_map(|(client, view)| (view.job_id == *job_id).then_some(*client))
        {
            self.end_view(client, jobs);
            return;
        }
        let Some(key) = self.jobs.remove(job_id) else {
            return;
        };
        // The table asked a running job to stop; it ends now, whatever becomes of the task.
        finish_cancelled(jobs, job_id);
        if let Some(wanted) = self.tasks.get_mut(&key) {
            wanted.job = None;
            wanted.waiters.clear();
        }
        self.drop_unwanted(key);
    }

    /// `client` left `job_id`, one of this lane's jobs shared by interest (`job.cancel`): it is
    /// woken for its task no more, and for a render's tier no more once it wants no tier of that
    /// render, nor for the camera preview asked for in the tier's place once it wants no render of
    /// that tier of the photograph. The work runs on for the clients still interested; the owner
    /// stops it through [`Self::cancelled`] when this was the last.
    pub(super) fn released(&mut self, job_id: &JobId, client: ClientId, jobs: &Jobs) {
        let key = match self.jobs.get(job_id) {
            Some(key) => Some(*key),
            None => self
                .renders
                .released(job_id, client, jobs)
                .map(|(row, tier)| (ViewItem::Photo(row), tier)),
        };
        if let Some(wanted) = key.and_then(|key| self.tasks.get_mut(&key)) {
            wanted.waiters.remove(&client);
        }
    }

    /// Stop every task and region as the owner stops: each running one at its next checkpoint,
    /// a waiter for the development at once, and each worker as soon as it is idle, when its
    /// channel closes. The kept development and the region answers go. The workers are not
    /// joined: one may be posting into the owner's channel, which the owner no longer reads.
    pub(super) fn shutdown(self) {
        for wanted in self.tasks.values() {
            wanted.control.cancel("the catalog owner stopped");
        }
        self.regions.shutdown();
        self.renders.shutdown();
        region::wake_development_waiters();
        region::release_development();
        drop(self.workers);
        drop(self.device_workers);
    }

    /// The device spool of the index at `index_dir`, made on first use: emptied of what an
    /// earlier run left the first time a worker uses it. A connected device's previews and regions
    /// fetch whole files into it.
    pub(super) fn spool(&mut self, index_dir: &std::path::Path) -> Arc<Spool> {
        Arc::clone(self.spool.get_or_insert_with(|| Spool::new(index_dir)))
    }

    /// Each file's grid state, in the order given, in one query, reporting `unavailable` for a
    /// file the lane found no usable preview in and holds no thumbnail stage of.
    pub(super) fn grid_states(
        &self,
        connection: &Connection,
        files: &[FileId],
    ) -> Result<Vec<PreviewState>, Error> {
        let rows = previews::grid_rows(connection, files)?;
        Ok(files
            .iter()
            .zip(rows)
            .map(|(file, row)| match (row.state, row.signature) {
                (PreviewState::Pending, Some(signature))
                    if self
                        .failures
                        .get(&(ViewItem::File(*file), PreviewTier::Grid), &signature)
                        .is_some() =>
                {
                    PreviewState::Unavailable
                }
                (state, _) => state,
            })
            .collect())
    }

    /// Each item's grid state, in the order given, for `browse.rows`: a file's as
    /// [`Self::grid_states`] answers it, and a developed photograph's against its current entry —
    /// `ready` for its rendered grid tier at this generation, `thumbnail` for a camera preview only
    /// or a render of another entry or generation, `pending` for nothing. Three queries at most:
    /// the files', the photographs' current entries in the catalog, and their grid rows.
    pub(super) fn view_grid_states(
        &self,
        service: &EditorService,
        items: &[ViewItem],
    ) -> Result<Vec<PreviewState>, Error> {
        let files: Vec<FileId> = items
            .iter()
            .filter_map(|item| match item {
                ViewItem::File(file) => Some(*file),
                ViewItem::Photo(_) | ViewItem::Input(_) => None,
            })
            .collect();
        let rows: Vec<AssetRowId> = items
            .iter()
            .filter_map(|item| match item {
                ViewItem::Photo(row) => Some(*row),
                ViewItem::File(_) | ViewItem::Input(_) => None,
            })
            .collect();
        let photos = renders::photos_at(service, &rows)?;
        let current: Vec<_> = photos
            .iter()
            .flatten()
            .map(|photo| (photo.asset_id.clone(), photo.entry_id.clone()))
            .collect();
        let index = service.index()?;
        let mut files = self.grid_states(index.connection(), &files)?.into_iter();
        let mut grids = previews::photo_grid_rows(index.connection(), &current)?.into_iter();
        let mut photos = photos.into_iter();
        Ok(items
            .iter()
            .map(|item| match item {
                ViewItem::File(_) => files.next().unwrap_or(PreviewState::Pending),
                // A provenance row's preview is its file's, which `browse.rows` asks for.
                ViewItem::Input(_) => PreviewState::Unavailable,
                ViewItem::Photo(_) => match photos.next().flatten() {
                    Some(_) => grids
                        .next()
                        .map_or(PreviewState::Pending, |grid| grid.state()),
                    None => PreviewState::Pending,
                },
            })
            .collect())
    }

    /// A photograph's render wrote `key`'s tier: its camera preview is no longer wanted in its
    /// place, and is dropped unless a view still wants it.
    fn release_camera(&mut self, key: TaskKey) {
        if let Some(wanted) = self.tasks.get_mut(&key) {
            wanted.for_render = false;
        }
        self.drop_unwanted(key);
    }

    /// Wake `clients`, each once.
    fn wake(&self, clients: impl Iterator<Item = ClientId>) {
        let mut woken = BTreeSet::new();
        for client in clients {
            if woken.insert(client)
                && let Some(wake) = self.wakers.get(&client)
            {
                wake();
            }
        }
    }

    /// Queue `key` at `priority`, or join it where it waits or runs: on the device worker's queue
    /// when its file is on the connected `device`.
    fn want(
        &mut self,
        key: TaskKey,
        priority: PreviewPriority,
        device: Option<DeviceKey>,
    ) -> Result<&mut Wanted, Error> {
        let running = self.tasks.get(&key).is_some_and(|wanted| wanted.running);
        if !running {
            match device {
                Some(_) => self.device_queue.push(key, priority)?,
                None => self.queue.push(key, priority)?,
            };
        }
        let wanted = self
            .tasks
            .entry(key)
            .or_insert_with(|| Wanted::new(priority));
        wanted.priority = wanted.priority.max(priority);
        wanted.device = device;
        Ok(wanted)
    }

    /// Queue `wanted`'s task `key` again at its priority, on its own queue.
    fn requeue(&mut self, key: TaskKey, priority: PreviewPriority, device: bool) -> bool {
        let queue = if device {
            &mut self.device_queue
        } else {
            &mut self.queue
        };
        queue.push(key, priority).is_ok()
    }

    /// Take `key` out of whichever queue it waits in.
    fn unqueue(&mut self, key: &TaskKey) {
        if !self.queue.remove(key) {
            self.device_queue.remove(key);
        }
    }

    /// Forget `key` when nothing wants it any more: out of the queue while it waits, stopped at its
    /// next checkpoint while it runs.
    fn drop_unwanted(&mut self, key: TaskKey) {
        let Some(wanted) = self.tasks.get(&key) else {
            return;
        };
        if wanted.wanted() {
            return;
        }
        if wanted.running {
            wanted.control.cancel(UNWANTED);
            region::wake_development_waiters();
        } else {
            self.unqueue(&key);
            self.tasks.remove(&key);
        }
    }

    /// End `client`'s view job: its record, when the table still holds it live, and its interest
    /// in every task it still waits on. Its running tasks run on and are cached; its waiting ones
    /// are dropped unless something else wants them.
    fn end_view(&mut self, client: ClientId, jobs: &mut Jobs) {
        let Some(view) = self.views.remove(&client) else {
            return;
        };
        finish_cancelled(jobs, &view.job_id);
        for key in view.pending {
            let Some(wanted) = self.tasks.get_mut(&key) else {
                continue;
            };
            wanted.views.remove(&client);
            if !wanted.running {
                self.drop_unwanted(key);
            }
        }
    }
}

/// End a job the table still holds live as cancelled with the reason its cancel gave, or the
/// lane's own. A job already finished is left as it is.
fn finish_cancelled(jobs: &mut Jobs, job_id: &JobId) {
    jobs.finish(job_id, Err(Error::cancelled(crate::jobs::CANCELLED)));
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis().min(i64::MAX as u128) as i64)
}

fn answer(answer: &PreviewAnswer) -> Result<Value, Error> {
    serde_json::to_value(answer)
        .map_err(|error| Error::internal(format!("preview answer: {error}")))
}

/// `preview.read`: a file's cached tier, or the job making it with the best preview cached
/// meanwhile; a developed photograph's rendered tier, or the render making it
/// ([`renders::read_photo`]).
pub(in crate::api) fn preview_read(
    owner: &mut Owner,
    call: &Call<'_>,
    params: PreviewRead,
) -> Result<Value, Error> {
    let priority = params.priority.unwrap_or_default();
    let file = match params.item {
        PreviewItem::File { file_id } => file_id,
        PreviewItem::Photo { asset_id, entry_id } => {
            return renders::read_photo(owner, call, &asset_id, entry_id, params.tier, priority);
        }
    };
    let tier = match params.tier {
        PreviewTier::Large => {
            return Err(Error::validation(
                "a file has grid and loupe tiers; the large tier is a developed photo's",
            ));
        }
        tier => tier,
    };
    let key = (ViewItem::File(file), tier);
    let (fallback, device) = {
        let index = owner.service.index()?;
        let tiers = previews::file_tiers(index.connection(), file)?
            .ok_or_else(|| Error::validation(format!("the index holds no file {}", file.0)))?;
        if let Some(ready) = tiers
            .tier(tier)
            .filter(|preview| preview.complete() && previews::intact(&preview.path))
        {
            if tier == PreviewTier::Loupe {
                previews::touch(index.connection(), file, now_ms())?;
            }
            return answer(&PreviewAnswer::Ready {
                preview: ready.info(),
            });
        }
        // The grid tier, whole or its thumbnail stage, while the loupe tier is read; the
        // thumbnail stage while the grid's embedded stage is.
        let fallback = tiers
            .grid
            .as_ref()
            .filter(|grid| previews::intact(&grid.path))
            .map(|grid| grid.info());
        let lane = &owner.catalog.previews;
        let remembered = lane.failures.get(&key, &tiers.signature).or_else(|| {
            // A background request never develops; a visible or look-ahead one does.
            (priority == PreviewPriority::Background)
                .then(|| lane.deferred.get(&key, &tiers.signature))
                .flatten()
        });
        if let Some(error) = remembered {
            return match fallback {
                // The thumbnail stage is the grid tier this file has.
                Some(preview) if tier == PreviewTier::Grid => {
                    answer(&PreviewAnswer::Ready { preview })
                }
                _ => Err(error.clone()),
            };
        }
        (fallback, tiers.device)
    };
    ensure_workers(owner)?;
    let lane = &mut owner.catalog.previews;
    let wanted = lane.want(key, priority, device)?;
    wanted.waiters.insert(call.client);
    let running = wanted.running;
    let (job_id, opened) = match &wanted.job {
        Some(job_id) => (job_id.clone(), false),
        None => {
            let job_id = JobId::new();
            wanted.job = Some(job_id.clone());
            (job_id, true)
        }
    };
    if opened {
        owner.jobs.open_catalog_shared(
            CatalogOpened {
                job_id: job_id.clone(),
                kind: JobKind::PreviewExtract,
                asset_id: None,
                origin: Some(call.origin.clone()),
                control: JobControl::new(),
            },
            Some(call.client),
        );
        if running {
            owner.jobs.start(&job_id);
        }
        lane.jobs.insert(job_id.clone(), key);
    } else {
        let joined = owner.jobs.join_catalog(&job_id, call.client);
        debug_assert!(joined, "a task's job is live and shared");
    }
    dispatch(owner);
    // A file's other stage is of the same file at the same signature.
    let fallback_current = fallback.is_some();
    answer(&PreviewAnswer::Queued {
        job_id,
        fallback,
        fallback_current,
    })
}

/// [`want_view_items`] for a view over files.
#[allow(
    dead_code,
    reason = "called by the tests; `browse.view` calls `want_view_items`"
)]
pub(super) fn want_view(
    owner: &mut Owner,
    client: ClientId,
    files: &[FileId],
) -> Result<Option<JobId>, Error> {
    let items: Vec<ViewItem> = files.iter().copied().map(ViewItem::File).collect();
    want_view_items(owner, client, &items)
}

/// Queue in the background what `client`'s view lacks among `items`, as one view job that
/// replaces the client's previous one, and release the kept development, whose frame belonged to
/// the view replaced:
///
/// - for a file, its grid tier when it has no valid complete one (one query), less the files the
///   lane knows it cannot read or deferred for a development;
/// - for a developed photograph with no grid row at all — no render of any entry and no camera
///   preview (two queries: the catalog's record, the index's rows) — its camera preview only,
///   which is cheap, and never a render: renders run for visible and look-ahead requests, never
///   for thousands of photographs in the background.
///
/// Answers the job, or none when nothing is lacking. `resource-limit` when the queue cannot take
/// the files' tiers, and then nothing is queued; photographs' camera previews take the room left,
/// in the view's order, since a visible read of any other asks for its own. `browse.view` calls it
/// when it evaluates a view.
///
/// A view evaluated again into exactly the items of the client's running view job keeps that job,
/// reading nothing. Photographs are read in batches of [`PHOTO_BATCH`], in the view's order, and
/// once the queue has no room left only those whose task is already queued are read, so wanting a
/// view of 100,000 photographs reads as many as can be queued, not all of them.
pub(super) fn want_view_items(
    owner: &mut Owner,
    client: ClientId,
    items: &[ViewItem],
) -> Result<Option<JobId>, Error> {
    let digest = items_digest(items);
    if let Some(view) = owner.catalog.previews.views.get(&client) {
        if view.items == digest {
            return Ok(Some(view.job_id.clone()));
        }
        let job_id = view.job_id.clone();
        owner.jobs.cancel(&job_id, REPLACED);
        owner.catalog.previews.end_view(client, &mut owner.jobs);
    }
    region::release_development();
    // Each list at its size, allocated once (a view of 100,000 photographs would otherwise free
    // every smaller one on the way).
    let photos = items
        .iter()
        .filter(|item| matches!(item, ViewItem::Photo(_)))
        .count();
    let mut files = Vec::with_capacity(items.len() - photos);
    let mut rows = Vec::with_capacity(photos);
    for item in items {
        match item {
            ViewItem::File(file) => files.push(*file),
            ViewItem::Photo(row) => rows.push(*row),
            ViewItem::Input(_) => {}
        }
    }
    let wanted = {
        let index = owner.service.index()?;
        previews::grids_wanted(index.connection(), &files)?
    };
    let lane = &owner.catalog.previews;
    let keys: Vec<(TaskKey, Option<DeviceKey>)> = wanted
        .into_iter()
        .map(|(file, signature, device)| {
            ((ViewItem::File(file), PreviewTier::Grid), signature, device)
        })
        .filter(|(key, signature, _)| {
            lane.failures.get(key, signature).is_none()
                && lane.deferred.get(key, signature).is_none()
        })
        .map(|(key, _, device)| (key, device))
        .collect();
    let (new, new_device) = keys
        .iter()
        .filter(|(key, _)| !lane.tasks.contains_key(key))
        .fold((0, 0), |(disk, device), (_, on)| match on {
            Some(_) => (disk, device + 1),
            None => (disk + 1, device),
        });
    if !lane.queue.fits(new) || !lane.device_queue.fits(new_device) {
        return Err(Error::resource_limit(format!(
            "the preview queue cannot take the {} grid previews this view lacks",
            new + new_device
        )));
    }
    let room = lane.queue.room() - new;
    let cameras = if rows.is_empty() {
        Vec::new()
    } else {
        owner.catalog.previews.renders.used();
        wanted_photos(owner, &rows, room)?
    };
    if keys.is_empty() && cameras.is_empty() {
        return Ok(None);
    }
    ensure_workers(owner)?;
    let lane = &mut owner.catalog.previews;
    let job_id = JobId::new();
    let control = JobControl::new();
    owner.jobs.open_catalog(CatalogOpened {
        job_id: job_id.clone(),
        kind: JobKind::PreviewExtract,
        asset_id: None,
        origin: None,
        control: control.clone(),
    });
    control.begin_activity(lane.board.begin(ActivitySpec {
        kind: PREVIEW_EXTRACT.activity,
        label: PREVIEW_EXTRACT.label,
        detail: None,
        asset_id: None,
        job_id: Some(job_id.to_string()),
    }));
    let mut running = false;
    let mut pending = HashSet::with_capacity(keys.len() + cameras.len());
    let photos = cameras
        .into_iter()
        .map(|(key, photo)| (key, None, Some(photo)));
    let files = keys.into_iter().map(|(key, device)| (key, device, None));
    for (key, device, camera) in files.chain(photos) {
        let wanted = lane
            .want(key, PreviewPriority::Background, device)
            .expect("the queue was checked to fit them");
        wanted.views.insert(client);
        if let Some(camera) = camera {
            wanted.camera.get_or_insert_with(|| Arc::new(camera));
        }
        running |= wanted.running;
        pending.insert(key);
    }
    if running {
        owner.jobs.start(&job_id);
    }
    let view = View {
        job_id: job_id.clone(),
        control,
        total: pending.len(),
        failed: 0,
        deferred: 0,
        pending,
        fingerprinted: false,
        items: digest,
    };
    view.progress();
    lane.views.insert(client, view);
    dispatch(owner);
    Ok(Some(job_id))
}

/// How many photographs a view's want reads at once: one query of the catalog and one of the
/// index each.
const PHOTO_BATCH: usize = 1024;

/// A digest of a view's items, in order.
fn items_digest(items: &[ViewItem]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut hasher);
    hasher.finish()
}

/// The photographs at `rows`, in the view's order, whose camera preview a view wants: those with
/// no grid row at all, less those the lane cannot read or deferred, each already queued or within
/// the `room` the queue has left. Read in batches of [`PHOTO_BATCH`]; once the room is spent only
/// the photographs whose task is already queued are read.
fn wanted_photos(
    owner: &mut Owner,
    rows: &[AssetRowId],
    mut room: usize,
) -> Result<Vec<(TaskKey, CameraSource)>, Error> {
    let lane = &owner.catalog.previews;
    let key = |row: AssetRowId| (ViewItem::Photo(row), PreviewTier::Grid);
    let mut cameras = Vec::new();
    let mut gridded = Vec::new();
    let mut seen = HashSet::new();
    for batch in rows.chunks(PHOTO_BATCH) {
        let read: Vec<AssetRowId> = batch
            .iter()
            .copied()
            .filter(|row| !lane.gridded.contains(row))
            .filter(|row| room > 0 || lane.tasks.contains_key(&key(*row)))
            .collect();
        if read.is_empty() {
            continue;
        }
        let photos: Vec<CameraSource> = renders::photos_at(&owner.service, &read)?
            .into_iter()
            .flatten()
            .collect();
        let current: Vec<_> = photos
            .iter()
            .map(|photo| (photo.asset_id.clone(), photo.entry_id.clone()))
            .collect();
        let grids = {
            let index = owner.service.index()?;
            previews::photo_grid_rows(index.connection(), &current)?
        };
        for (photo, grid) in photos.into_iter().zip(grids) {
            let key = key(photo.row);
            if grid.any {
                gridded.push(photo.row);
                continue;
            }
            let signature = previews::recorded_signature(&photo);
            if !seen.insert(key)
                || lane.failures.get(&key, &signature).is_some()
                || lane.deferred.get(&key, &signature).is_some()
            {
                continue;
            }
            if lane.tasks.contains_key(&key) {
                cameras.push((key, photo));
            } else if room > 0 {
                room -= 1;
                cameras.push((key, photo));
            }
        }
    }
    owner.catalog.previews.gridded.extend(gridded);
    Ok(cameras)
}

/// Start the workers with their own connections to the index, on the first task.
fn ensure_workers(owner: &mut Owner) -> Result<(), Error> {
    if owner.catalog.previews.workers.is_some() {
        return Ok(());
    }
    let stores = {
        let index = owner.service.index()?;
        let dir = index.previews_dir();
        (0..previews::preview_workers())
            .map(|_| Ok(Store::new(index.connect()?, dir.clone())))
            .collect::<Result<Vec<_>, Error>>()?
    };
    let poster = owner.catalog.previews.poster.clone();
    let post: Post = Arc::new(move |event| {
        poster.post(CatalogMessage::Previews(PreviewsMessage::Worker(event)));
    });
    owner.catalog.previews.workers = Some(Workers::start(stores, post)?);
    Ok(())
}

/// Ask the extraction workers for `photo`'s camera preview of `tier` at `priority`, the fallback
/// `client`'s read waits on until the photograph's render: not when the lane remembers it has none
/// or cannot read it, and not when the queue is full — the render still comes.
fn want_camera(
    owner: &mut Owner,
    photo: CameraSource,
    tier: PreviewTier,
    priority: PreviewPriority,
    client: ClientId,
) {
    let key = (ViewItem::Photo(photo.row), tier);
    let signature = previews::recorded_signature(&photo);
    let lane = &owner.catalog.previews;
    if lane.failures.get(&key, &signature).is_some()
        || lane.deferred.get(&key, &signature).is_some()
    {
        return;
    }
    if ensure_workers(owner).is_err() {
        return;
    }
    let Ok(wanted) = owner.catalog.previews.want(key, priority, None) else {
        return;
    };
    wanted.for_render = true;
    wanted.waiters.insert(client);
    wanted.camera.get_or_insert_with(|| Arc::new(photo));
    dispatch(owner);
}

/// Hand the highest-priority tasks to the idle workers: files on disk to the extraction workers,
/// connected devices' files to the device worker.
fn dispatch(owner: &mut Owner) {
    dispatch_disk(owner);
    dispatch_devices(owner);
}

fn dispatch_disk(owner: &mut Owner) {
    let lane = &mut owner.catalog.previews;
    let Some(mut workers) = lane.workers.take() else {
        return;
    };
    while workers.has_idle() {
        let Some((key, _)) = lane.queue.pop() else {
            break;
        };
        let Some(task) = start_task(lane, &mut owner.jobs, key, None) else {
            continue;
        };
        if workers.dispatch(task).is_err() {
            // That worker has gone; the task waits for another.
            if let Some(wanted) = lane.tasks.get_mut(&key) {
                wanted.running = false;
                let _ = lane.queue.push(key, wanted.priority);
            }
        }
    }
    lane.workers = Some(workers);
}

/// Hand the device worker the highest-priority device task while it is idle, with the port's
/// handle on its device as the device table holds it now (none when it is not connected and
/// ready, and the task is `source-unavailable`), whether the device answers part reads, the
/// device priority its order maps to, and the spool. The worker starts with the first such task.
fn dispatch_devices(owner: &mut Owner) {
    if owner.catalog.previews.device_queue.len() == 0 {
        return;
    }
    if owner.catalog.previews.device_workers.is_none() && ensure_device_worker(owner).is_err() {
        return;
    }
    let Ok(index_dir) = owner.service.index().map(|index| index.dir().to_path_buf()) else {
        return;
    };
    let spool = owner.catalog.previews.spool(&index_dir);
    let lane = &mut owner.catalog.previews;
    let Some(mut workers) = lane.device_workers.take() else {
        return;
    };
    while workers.has_idle() {
        let Some((key, _)) = lane.device_queue.pop() else {
            break;
        };
        let Some(wanted) = lane.tasks.get(&key) else {
            continue;
        };
        let readable = wanted
            .device
            .and_then(|device| owner.catalog.files.devices.readable(device));
        let access = DeviceAccess {
            part_reads: readable
                .as_ref()
                .is_none_or(|(_, _, part)| *part != Some(false)),
            device: readable.map(|(device, ..)| device),
            priority: previews::device_priority(wanted.priority),
            spool: Arc::clone(&spool),
        };
        let Some(task) = start_task(lane, &mut owner.jobs, key, Some(access)) else {
            continue;
        };
        if workers.dispatch(task).is_err()
            && let Some(wanted) = lane.tasks.get_mut(&key)
        {
            wanted.running = false;
            let _ = lane.device_queue.push(key, wanted.priority);
        }
    }
    lane.device_workers = Some(workers);
}

/// Mark `key`'s task running, start its jobs and make the task a worker runs.
fn start_task(
    lane: &mut PreviewsLane,
    jobs: &mut Jobs,
    key: TaskKey,
    device: Option<DeviceAccess>,
) -> Option<Task> {
    let wanted = lane.tasks.get_mut(&key)?;
    wanted.running = true;
    if let Some(job_id) = &wanted.job {
        jobs.start(job_id);
    }
    for client in &wanted.views {
        if let Some(view) = lane.views.get(client) {
            jobs.start(&view.job_id);
        }
    }
    #[cfg(test)]
    lane.dispatched.push(key);
    Some(Task {
        key,
        control: wanted.control.clone(),
        budget: lane.budget,
        develops: wanted.priority >= PreviewPriority::Visible,
        camera: wanted.camera.clone(),
        device: device.map(Box::new),
        #[cfg(test)]
        develop: lane.develop.clone(),
        #[cfg(test)]
        hold: lane.hold.clone(),
        #[cfg(test)]
        stage_hold: lane.stage_hold.clone(),
    })
}

/// Start the device worker with its own connection to the index.
fn ensure_device_worker(owner: &mut Owner) -> Result<(), Error> {
    let store = {
        let index = owner.service.index()?;
        Store::new(index.connect()?, index.previews_dir())
    };
    let poster = owner.catalog.previews.poster.clone();
    let post: Post = Arc::new(move |event| {
        poster.post(CatalogMessage::Previews(PreviewsMessage::Worker(event)));
    });
    owner.catalog.previews.device_workers = Some(Workers::start_device(store, post)?);
    Ok(())
}

pub(super) fn handle(owner: &mut Owner, message: PreviewsMessage) {
    match message {
        PreviewsMessage::Watch { client, wake } => {
            owner.catalog.previews.wakers.insert(client, wake);
        }
        PreviewsMessage::Worker(WorkerEvent::Stage { key }) => {
            let lane = &owner.catalog.previews;
            if let Some(wanted) = lane.tasks.get(&key) {
                lane.wake(wanted.clients());
            }
        }
        PreviewsMessage::Worker(WorkerEvent::Finished {
            worker,
            key,
            outcome,
        }) => finished(owner, worker, key, *outcome),
        PreviewsMessage::Region(done) => regions::finished(owner, done),
        PreviewsMessage::Render(done) => renders::finished(owner, done),
        #[cfg(test)]
        PreviewsMessage::Hold(hold) => owner.catalog.previews.hold = hold,
        #[cfg(test)]
        PreviewsMessage::HoldRegions(hold) => owner.catalog.previews.regions.hold(hold),
        #[cfg(test)]
        PreviewsMessage::HoldRenders(hold) => owner.catalog.previews.renders.hold(hold),
        #[cfg(test)]
        PreviewsMessage::RendersDispatched(reply) => {
            let _ = reply.send(owner.catalog.previews.renders.dispatched());
        }
        #[cfg(test)]
        PreviewsMessage::RenderCapacity(capacity) => {
            owner.catalog.previews.renders.set_capacity(capacity);
        }
        #[cfg(test)]
        PreviewsMessage::Develop(develop) => owner.catalog.previews.develop = develop,
        #[cfg(test)]
        PreviewsMessage::HoldStages(hold) => owner.catalog.previews.stage_hold = hold,
        #[cfg(test)]
        PreviewsMessage::Budget(budget) => owner.catalog.previews.budget = budget,
        #[cfg(test)]
        PreviewsMessage::Dispatched(reply) => {
            let _ = reply.send(owner.catalog.previews.dispatched.clone());
        }
        #[cfg(test)]
        PreviewsMessage::WantView {
            client,
            items,
            reply,
        } => {
            let _ = reply.send(want_view_items(owner, client, &items));
        }
        #[cfg(test)]
        PreviewsMessage::ViewGridStates { items, reply } => {
            let states = owner
                .catalog
                .previews
                .view_grid_states(&owner.service, &items);
            let _ = reply.send(states);
        }
        #[cfg(test)]
        PreviewsMessage::Forget { assets, reply } => {
            forget_photographs(owner, &assets);
            let _ = reply.send(());
        }
        #[cfg(test)]
        PreviewsMessage::GridStates { files, reply } => {
            let states = owner.service.index().and_then(|index| {
                owner
                    .catalog
                    .previews
                    .grid_states(index.connection(), &files)
            });
            let _ = reply.send(states);
        }
    }
}

/// A worker finished a task: record its outcome for the job and the views that wait on it,
/// remember a file that cannot give the tier or a deferred development, wake whoever waits, and
/// hand out the next task.
fn finished(owner: &mut Owner, worker: usize, key: TaskKey, outcome: Outcome) {
    let lane = &mut owner.catalog.previews;
    if let Some(workers) = lane.workers.as_mut() {
        workers.finished(worker);
    }
    if let Some(workers) = lane.device_workers.as_mut() {
        workers.finished(worker);
    }
    let Outcome {
        mut result,
        signature,
        mut permanent,
        mut deferred,
        header_written,
    } = outcome;
    if lane.tasks.get(&key).is_some_and(|wanted| wanted.forgotten) {
        // Its photograph left the catalog while it ran: it answers nobody and is remembered for
        // nothing, as a task stopped.
        result = Err(Error::cancelled(LEFT_THE_CATALOG));
        (permanent, deferred) = (false, false);
    }
    match (&result, signature) {
        (Ok(_), _) => {
            lane.failures.forget(&key);
            lane.deferred.forget(&key);
        }
        (Err(error), Some(signature)) if permanent => {
            let photo = photo_of(&lane.tasks, &key);
            lane.failures.remember(key, signature, error.clone(), photo);
        }
        (Err(error), Some(signature)) if deferred => {
            let photo = photo_of(&lane.tasks, &key);
            lane.deferred.remember(key, signature, error.clone(), photo);
        }
        _ => {}
    }
    let Some(mut wanted) = lane.tasks.remove(&key) else {
        dispatch(owner);
        return;
    };
    let stopped = matches!(&result, Err(error) if error.kind == ErrorKind::Cancelled);
    // Stopped while something still wanted it (a cancel that raced a new request, or a request
    // that joined a forgotten photograph's task), or deferred while a visible or look-ahead
    // request joined it: it runs again, with a fresh flag when it was stopped, and develops if it
    // needs to.
    let raised = deferred && wanted.job.is_some() && wanted.priority >= PreviewPriority::Visible;
    if (stopped && wanted.wanted()) || raised {
        if stopped {
            wanted.control = JobControl::new();
            wanted.forgotten = false;
        }
        wanted.running = false;
        if lane.requeue(key, wanted.priority, wanted.device.is_some()) {
            lane.tasks.insert(key, wanted);
            dispatch(owner);
            return;
        }
    }
    if matches!(&result, Ok(info) if info.origin == PreviewOrigin::Developed) {
        lane.developing.extend(wanted.waiters.iter().copied());
    }
    lane.wake(wanted.clients());
    if let Some(job_id) = &wanted.job {
        lane.jobs.remove(job_id);
        owner.jobs.finish(
            job_id,
            result.clone().and_then(|info| {
                serde_json::to_value(&info)
                    .map(Output::Value)
                    .map_err(|error| Error::internal(format!("preview result: {error}")))
            }),
        );
    }
    // A file's complete grid tier writes its fingerprint beside it.
    let fingerprint = matches!(
        (&key, &result),
        ((ViewItem::File(_), PreviewTier::Grid), Ok(info))
            if matches!(info.origin, PreviewOrigin::Embedded | PreviewOrigin::Developed)
    );
    let mut written = Vec::new();
    for client in &wanted.views {
        let Some(view) = lane.views.get_mut(client) else {
            continue;
        };
        if !view.pending.remove(&key) {
            continue;
        }
        // A header a device's listing left pending, written from its spooled copy, is announced
        // with the fingerprints.
        view.fingerprinted |= fingerprint || header_written;
        if deferred {
            view.deferred += 1;
        } else if result.is_err() {
            view.failed += 1;
        }
        view.progress();
        if view.pending.is_empty() {
            let view = lane.views.remove(client).expect("the view is held");
            if view.fingerprinted {
                written.push(view.job_id.clone());
            }
            owner.jobs.finish(&view.job_id, Ok(view.result()));
        }
    }
    fingerprints_written(owner, &written);
    dispatch(owner);
}

/// The view jobs `jobs` ended having written grid fingerprints: advance the index's revision once
/// and record one index event naming each job and that revision, as a batch of the index lane does,
/// so a browse view grouped before the fingerprints existed is stale and groups its metadata-less
/// runs again with them. Several view jobs that end in one pass — clients whose views waited on the
/// same last tier — share the one revision, each named by its own event, so every client learns
/// its job's end from the log. Only a view job's end does this, never each tier or a replaced
/// view, so a view that regroups on the event and asks for its missing tiers again cannot keep
/// itself busy: the view job it starts holds only the tiers still missing, and ends with one more
/// revision only when it wrote some. None ended so: nothing is written.
fn fingerprints_written(owner: &mut Owner, jobs: &[JobId]) {
    if jobs.is_empty() {
        return;
    }
    let revision = owner.service.index().and_then(|mut index| {
        let tx = index.connection_mut().transaction()?;
        let revision = crate::index::database::advance_revision(&tx)?;
        tx.commit()?;
        Ok(revision)
    });
    // The index is a cache: a revision that could not be written leaves views as they are until
    // the next change, never an error for a finished job.
    if let Ok(revision) = revision {
        for job in jobs {
            announce_once(
                &mut owner.announced,
                &Origin::new(PREVIEW_EXTRACT.job_kind, "")
                    .job(job.clone())
                    .index(revision),
            );
        }
        owner.record_announced();
    }
}

/// The photograph a task's camera preview is of, which its remembered failure or deferral names.
fn photo_of(tasks: &HashMap<TaskKey, Wanted>, key: &TaskKey) -> Option<crate::AssetId> {
    tasks
        .get(key)
        .and_then(|wanted| wanted.camera.as_ref())
        .map(|camera| camera.asset_id.clone())
}

/// Forget `assets`, photographs that have left the catalog, in the preview lane: called from
/// `asset.send-back` and `catalog.empty-removed` once their change has committed, with the
/// photographs of that one library change (at most
/// [`MAX_LIBRARY_BATCH`](crate::catalog_types::MAX_LIBRARY_BATCH), 50,000).
///
/// - **Work first.** Every queued render of them (a commit's background re-render among them)
///   leaves the queue and the running one stops at its next checkpoint, and every queued camera
///   preview of them leaves the extraction queue and a running one stops, each cancelled with the
///   reason "the photograph left the catalog"; each render tier's job ends `cancelled` naming it,
///   whoever waited is woken, and a view job counts their camera previews no more (ending when
///   nothing else is pending). The lane forgets what it remembered of them: failures, deferrals
///   and wanted tasks.
/// - **Then rows, on the owner.** Every `photo_previews` row of them — every entry, tier,
///   renderer generation and origin — is deleted, 1,000 photographs to a short transaction, each
///   found by the table's key ([`previews::forget_photos`]). A worker's write checks its cancel
///   while it holds the write lock, so a render or camera preview that was running writes no row
///   after this.
/// - **Then files, off the owner.** The files those rows named — a photograph's two tiers, its
///   camera previews and any earlier entry's not yet collected, so a batch may name tens of
///   thousands — are removed on a short-lived thread ([`previews::remove_files`]); the owner
///   removes none.
///
/// It answers nothing: the change it follows has committed, and the index is a cache. Rows that
/// could not be deleted (the index cannot be opened, or a worker held its write lock past the
/// wait) are never served, since their photographs are gone, and cost only their bytes. A second
/// call for the same photographs does nothing.
pub(super) fn forget_photographs(owner: &mut Owner, assets: &[crate::AssetId]) {
    if assets.is_empty() {
        return;
    }
    let forgotten: HashSet<crate::AssetId> = assets.iter().cloned().collect();
    let lane = &mut owner.catalog.previews;
    lane.gridded.clear();
    let (mut woken, written) = lane.forget_tasks(&forgotten, &mut owner.jobs);
    woken.extend(lane.renders.forget(&forgotten, &mut owner.jobs));
    lane.wake(woken.into_iter());
    let files = owner
        .service
        .index()
        .and_then(|mut index| previews::forget_photos(index.connection_mut(), assets));
    if let Ok(files) = files {
        previews::remove_files(files);
    }
    fingerprints_written(owner, &written);
    dispatch(owner);
    renders::dispatch(owner);
}

impl PreviewsLane {
    /// Forget the camera-preview tasks of `assets` on the extraction lane, and what the lane
    /// remembers of them: a waiting task leaves the queue; a running one is cancelled and kept,
    /// forgotten, until its worker answers, so the worker is not handed a second task of its key.
    /// Answers the clients to wake, and the view jobs that ended having written fingerprints.
    fn forget_tasks(
        &mut self,
        assets: &HashSet<crate::AssetId>,
        jobs: &mut Jobs,
    ) -> (Vec<ClientId>, Vec<JobId>) {
        let keys: Vec<TaskKey> = self
            .tasks
            .iter()
            .filter(|(_, wanted)| {
                wanted
                    .camera
                    .as_ref()
                    .is_some_and(|camera| assets.contains(&camera.asset_id))
            })
            .map(|(key, _)| *key)
            .collect();
        let mut woken = Vec::new();
        let mut written = Vec::new();
        for key in keys {
            let wanted = self.tasks.get_mut(&key).expect("the task is held");
            wanted.control.cancel(LEFT_THE_CATALOG);
            if let Some(job_id) = wanted.job.take() {
                self.jobs.remove(&job_id);
                jobs.finish(&job_id, Err(Error::cancelled(LEFT_THE_CATALOG)));
            }
            woken.extend(std::mem::take(&mut wanted.waiters));
            let views = std::mem::take(&mut wanted.views);
            wanted.for_render = false;
            if wanted.running {
                wanted.forgotten = true;
                wanted.camera = None;
            } else {
                self.unqueue(&key);
                self.tasks.remove(&key);
            }
            for client in views {
                written.extend(self.unpend(client, key, jobs));
            }
        }
        self.failures.forget_photographs(assets);
        self.deferred.forget_photographs(assets);
        (woken, written)
    }

    /// `client`'s view job no longer reads `key`, whose photograph left the catalog: it counts it
    /// no more, and ends when nothing else is pending. The job, when it ended having written
    /// fingerprints.
    fn unpend(&mut self, client: ClientId, key: TaskKey, jobs: &mut Jobs) -> Option<JobId> {
        let view = self.views.get_mut(&client)?;
        if !view.pending.remove(&key) {
            return None;
        }
        view.total -= 1;
        if view.total > 0 {
            view.progress();
        }
        if !view.pending.is_empty() {
            return None;
        }
        let view = self.views.remove(&client).expect("the view is held");
        jobs.finish(&view.job_id, Ok(view.result()));
        view.fingerprinted.then_some(view.job_id)
    }
}

#[cfg(test)]
impl OwnerHandle {
    fn previews(&self, message: PreviewsMessage) {
        self.sender
            .send(OwnerMessage::Catalog(CatalogMessage::Previews(message)))
            .expect("the owner is running");
    }

    /// Hold every preview task handed out from now on at `gate`, or stop holding them.
    pub(crate) fn hold_previews(&self, gate: Option<Arc<luxforge_testbase::Gate>>) {
        self.previews(PreviewsMessage::Hold(gate));
    }

    /// Hold every grid task handed out from now on at `gate` after its thumbnail stage, or stop.
    pub(crate) fn hold_preview_stages(&self, gate: Option<Arc<luxforge_testbase::Gate>>) {
        self.previews(PreviewsMessage::HoldStages(gate));
    }

    /// Hold every region job handed out from now on at `gate`, or stop holding them.
    pub(crate) fn hold_regions(&self, gate: Option<Arc<luxforge_testbase::Gate>>) {
        self.previews(PreviewsMessage::HoldRegions(gate));
    }

    /// Develop a RAW with no usable preview through `develop` from now on, or through the
    /// production development again.
    pub(crate) fn develop_previews_with(&self, develop: Option<previews::DevelopHook>) {
        self.previews(PreviewsMessage::Develop(develop));
    }

    /// Set the loupe and large tiers' byte budget.
    pub(crate) fn preview_budget(&self, bytes: u64) {
        self.previews(PreviewsMessage::Budget(bytes));
    }

    /// Every preview task handed to the extraction workers so far, in order.
    fn preview_tasks_dispatched(&self) -> Vec<TaskKey> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::Dispatched(reply));
        answer.recv().expect("the owner answered")
    }

    /// The files' preview tasks handed to workers so far, in order.
    pub(crate) fn previews_dispatched(&self) -> Vec<(FileId, PreviewTier)> {
        self.preview_tasks_dispatched()
            .into_iter()
            .filter_map(|(item, tier)| match item {
                ViewItem::File(file) => Some((file, tier)),
                ViewItem::Photo(_) | ViewItem::Input(_) => None,
            })
            .collect()
    }

    /// The photographs' camera previews handed to the extraction workers so far, in order.
    pub(crate) fn cameras_dispatched(&self) -> Vec<(AssetRowId, PreviewTier)> {
        self.preview_tasks_dispatched()
            .into_iter()
            .filter_map(|(item, tier)| match item {
                ViewItem::Photo(row) => Some((row, tier)),
                ViewItem::File(_) | ViewItem::Input(_) => None,
            })
            .collect()
    }

    /// Hold every render handed out from now on at `gate`, or stop holding them.
    pub(crate) fn hold_renders(&self, gate: Option<Arc<luxforge_testbase::Gate>>) {
        self.previews(PreviewsMessage::HoldRenders(gate));
    }

    /// The renders handed to the render worker so far, in order: each photograph, entry and the
    /// tiers it made.
    pub(crate) fn renders_dispatched(
        &self,
    ) -> Vec<(crate::AssetId, crate::EntryId, Vec<PreviewTier>)> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::RendersDispatched(reply));
        answer.recv().expect("the owner answered")
    }

    /// Bound the render queue at `capacity` renders.
    pub(crate) fn render_capacity(&self, capacity: usize) {
        self.previews(PreviewsMessage::RenderCapacity(capacity));
    }

    /// [`want_view`] for `client`.
    pub(crate) fn want_view(
        &self,
        client: ClientId,
        files: Vec<FileId>,
    ) -> Result<Option<JobId>, Error> {
        self.want_view_items(client, files.into_iter().map(ViewItem::File).collect())
    }

    /// [`want_view_items`] for `client`, as `browse.view` calls it.
    pub(crate) fn want_view_items(
        &self,
        client: ClientId,
        items: Vec<ViewItem>,
    ) -> Result<Option<JobId>, Error> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::WantView {
            client,
            items,
            reply,
        });
        answer.recv().expect("the owner answered")
    }

    /// The owner's grid states for `items`.
    pub(crate) fn view_grid_states(&self, items: Vec<ViewItem>) -> Vec<PreviewState> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::ViewGridStates { items, reply });
        answer
            .recv()
            .expect("the owner answered")
            .expect("the grid states")
    }

    /// [`forget_photographs`] on the owner, as `asset.send-back` and
    /// `catalog.empty-removed` call it after they commit; answers once it has returned.
    pub(crate) fn forget_photographs(&self, assets: Vec<crate::AssetId>) {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::Forget { assets, reply });
        answer.recv().expect("the owner answered");
    }

    /// The owner's grid states for `files`.
    pub(crate) fn preview_grid_states(&self, files: Vec<FileId>) -> Vec<PreviewState> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.previews(PreviewsMessage::GridStates { files, reply });
        answer
            .recv()
            .expect("the owner answered")
            .expect("the grid states")
    }
}

#[cfg(test)]
#[path = "previews_tests.rs"]
mod preview_cache_owner;

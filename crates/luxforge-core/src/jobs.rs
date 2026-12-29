//! The one job table. Every job the catalog owner runs is one record here — source preparation,
//! analysis, capability work and export — with one identity, one status vocabulary, one progress
//! model, one bounded retention of finished records and one read shape, which `job.read` answers
//! and `job.cancel` acts on. See `docs/design/modules-and-api.md#jobs`.
//!
//! Each kind keeps its own admission and scheduling:
//!
//! - **Source** preparation (`prepare`, `develop`, `artifacts`, `collect`) runs on the owner's
//!   source worker. A request joins the queued or running job for the same flight key, and the job
//!   belongs to the clients interested in it: a cancel releases the caller's interest, and only the
//!   last release stops the work.
//! - **Analysis** runs on its latest-wins worker, one running and one replaceable pending job. A
//!   request joins the job for the same identity, including a finished report, and cancels release
//!   interest as for source work. A newer request supersedes the pending one.
//! - **Capability** jobs run on this table's `transfer` and `module` lanes and **export** on its
//!   `export` lane. A lane is one thread, spawned on its first job, that blocks on its channel
//!   while idle, runs one job at a time and posts the result into the catalog owner's own channel;
//!   nothing polls. The table keeps every lane's waiting jobs, at most `LANE_QUEUE` of them, so a
//!   queued job can be cancelled without touching the thread. A lane job belongs to no client: any
//!   client may read or cancel it, a cancel stops it for everyone, and a client's disconnect never
//!   touches it.
//! - **Catalog** jobs run on the own workers of the lane that schedules them (the index, preview or
//!   library lane), and the lane tells the table when one starts and ends. Most belong to no
//!   client, as a lane job does. A lane may instead share a job by interest
//!   ([`Jobs::open_catalog_shared`]), one job per task that every request for the task joins by its
//!   id ([`Jobs::join_catalog`]): a preview read's or render's. Such a job belongs to the clients
//!   interested in it, as source work does: a cancel or disconnect releases the caller's interest,
//!   and only the last release stops it, through its lane.
//!
//! Progress travels from a worker to the owner through a [`JobControl`] the worker writes and the
//! owner reads when a client asks.
use crate::{
    AssetId, Cancel, ClientId, EditorState, Error, ErrorKind, JobId,
    activity::{Activity, ActivityBoard, ActivitySpec, Outcome},
    analysis::{AnalysisIdentity, Report},
    api::{Origin, SourceFlightKey},
    capabilities::resources::{INSTALL, REMOVE},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    io,
    net::{Shutdown, TcpStream},
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

/// Jobs that may wait on one lane behind the running one.
pub(crate) const LANE_QUEUE: usize = 4;
/// Finished capability, export and analysis records the table keeps of each of those families, and
/// of each catalog kind; the oldest of a family (or catalog kind) is forgotten first.
pub(crate) const FINISHED_RECORDS: usize = 32;
/// Finished source records the table keeps.
pub(crate) const FINISHED_SOURCE_RECORDS: usize = 64;
/// Ready analysis reports the table keeps; the oldest is forgotten first. A report is about 6 KiB.
pub(crate) const MAX_READY_REPORTS: usize = 8;

/// The job methods, which serve every kind.
pub const JOB_READ: &str = "job.read";
pub const JOB_WAIT: &str = "job.wait";
pub const JOB_CANCEL: &str = "job.cancel";

/// The reason a job is cancelled when a grant it depends on is revoked.
pub(crate) const PERMISSION_REVOKED: &str = "permission revoked";
/// The reason `job.cancel` gives, and the reason a shared job ends when its last client leaves it.
pub(crate) const CANCELLED: &str = "the job was cancelled";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Lane {
    Transfer,
    Module,
    Export,
}

impl Lane {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Transfer => "transfer",
            Self::Module => "module",
            Self::Export => "export",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Transfer => 0,
            Self::Module => 1,
            Self::Export => 2,
        }
    }
}

/// What a job does, which says how it is scheduled and cancelled ([`Family`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobKind {
    /// Read, verify and decode an original, developing a RAW, for an import or a reopen.
    Prepare,
    /// Develop an already decoded RAW at other gains.
    Develop,
    /// Read and verify an asset's artifacts.
    Artifacts,
    /// Remove the files an artifact collection left unrecorded.
    Collect,
    /// The exact histogram and clipping counts of one evaluated stack.
    Analysis,
    Install,
    Remove,
    Task,
    /// Load the model a `local-runtime` capability holds, ahead of its first task.
    Load,
    /// A JPEG export.
    Export,
    // The catalog's long-running work (`crate::catalog_types::jobs`), each scheduled by the index,
    // preview or library lane that runs it.
    /// Listing a card or folder and reading its headers.
    IndexRefresh,
    /// Copying everything off a connected device into a folder, on a thread of its own.
    DeviceSync,
    /// Copying everything off a camera card into a folder, on a thread of its own.
    CardSync,
    /// Extracting a file's embedded previews into the grid and loupe tiers.
    PreviewExtract,
    /// A 100% region.
    PreviewRegion,
    /// Rendering a developed photograph's grid and large previews.
    PreviewRender,
    /// Bringing picks into the catalog.
    DevelopPicks,
    /// Checking originals' availability.
    SourceCheck,
    /// Searching a folder for missing originals.
    SourceFind,
    /// Verifying one chosen file before relinking it.
    SourceLocate,
    /// Applying a settings set, a preset's or pasted, to many photographs.
    BatchSettings,
    /// Exporting many photographs.
    BatchExport,
    /// Merging an exposure bracket into one HDR photograph.
    HdrMerge,
    /// Stitching overlapping frames into one panorama.
    PanoramaMerge,
    /// Preparing or updating a merge preview's picture.
    MergePreview,
}

/// How a kind is scheduled and cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    /// The source worker; shared by interest.
    Source,
    /// The analysis worker; shared by interest.
    Analysis,
    /// The capability lanes; a cancel stops the job for everyone.
    Capability,
    /// The export lane; a cancel stops the job for everyone.
    Export,
    /// The index, preview or library lane, which schedules the job itself; a cancel stops it for
    /// everyone, as an export's does, and the lane hears of it (`CatalogLanes::cancelled`). A job
    /// the lane shares by interest ([`Jobs::open_catalog_shared`]) is released as a source job is
    /// instead, and the lane hears when its last client leaves it.
    Catalog,
}

impl Family {
    /// How many finished records of this family the table keeps: of the catalog family, of each of
    /// its kinds, so the many short `preview-extract` records never push out an `index-refresh`
    /// or a `develop-picks` record its client has still to read.
    fn retained(self) -> usize {
        match self {
            Self::Source => FINISHED_SOURCE_RECORDS,
            Self::Analysis | Self::Capability | Self::Export | Self::Catalog => FINISHED_RECORDS,
        }
    }
}

impl JobKind {
    pub(crate) fn family(self) -> Family {
        match self {
            Self::Prepare | Self::Develop | Self::Artifacts | Self::Collect => Family::Source,
            Self::Analysis => Family::Analysis,
            Self::Install | Self::Remove | Self::Task | Self::Load => Family::Capability,
            Self::Export => Family::Export,
            Self::IndexRefresh
            | Self::DeviceSync
            | Self::CardSync
            | Self::PreviewExtract
            | Self::PreviewRegion
            | Self::PreviewRender
            | Self::DevelopPicks
            | Self::SourceCheck
            | Self::SourceFind
            | Self::SourceLocate
            | Self::BatchSettings
            | Self::BatchExport
            | Self::HdrMerge
            | Self::PanoramaMerge
            | Self::MergePreview => Family::Catalog,
        }
    }

    /// The lane that runs a job of this kind, for the kinds this table schedules itself.
    pub(crate) fn lane(self) -> Option<Lane> {
        match self {
            Self::Install | Self::Remove => Some(Lane::Transfer),
            Self::Task | Self::Load => Some(Lane::Module),
            Self::Export => Some(Lane::Export),
            Self::Prepare | Self::Develop | Self::Artifacts | Self::Collect | Self::Analysis => {
                None
            }
            // The index, preview, library and merge lanes run their own workers.
            Self::IndexRefresh
            | Self::DeviceSync
            | Self::CardSync
            | Self::PreviewExtract
            | Self::PreviewRegion
            | Self::PreviewRender
            | Self::DevelopPicks
            | Self::SourceCheck
            | Self::SourceFind
            | Self::SourceLocate
            | Self::BatchSettings
            | Self::BatchExport
            | Self::HdrMerge
            | Self::PanoramaMerge
            | Self::MergePreview => None,
        }
    }
}

/// The shared job lifecycle (`crate::JobStatus`): every kind reaches `queued`, `running`, `ready`,
/// `failed` and `cancelled`; `superseded` is a pending analysis a newer request replaced before it
/// ran.
pub use crate::model::JobStatus;

/// How far a job has come. The one progress model every activity publisher shares
/// (`crate::activity::ActivityProgress`): a lane job reports through the activity its lane begins
/// rather than keeping its own copy, and `job.read` answers with what the board carries.
pub(crate) use crate::activity::ActivityProgress as JobProgress;

/// Who a job belongs to, which says who may read it and what a client's leaving does to it.
/// `job.read` names it in every record, so a client can tell whether a job it started outlives
/// its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobOwnership {
    /// The clients that requested it (source work, an analysis, a shared preview job): only they
    /// read it, a cancel or disconnect releases the caller's interest, and the work stops when the
    /// last interested client leaves it, as when its last client's connection closes.
    Clients,
    /// The catalog owner (capability work, an export, the catalog's other long-running work): any
    /// client reads and cancels it, a cancel stops it for everyone, and no disconnect touches it.
    Catalog,
}

/// A failed or cancelled job's error, as a client reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl From<&Error> for JobError {
    fn from(error: &Error) -> Self {
        Self {
            code: error.kind.code().to_owned(),
            message: error.detail.clone(),
            data: error.data.as_deref().cloned(),
        }
    }
}

/// One job as `job.read` answers it, whatever its kind. The subject fields say what the job is
/// about: `asset_id` for work on one photo, `module_id` and `resource_id` for capability work, and
/// `identity` for an analysis. `result` is the kind's result once it is `ready`: a prepared
/// asset's state, a collection's counts, an analysis report, a capability job's value or an
/// export's written file. While a job that reports its answer as it goes runs, `result` is that
/// partial answer ([`JobControl::update_partial`]), such as a `source-find` job's rows so far.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub job_id: JobId,
    pub kind: JobKind,
    pub status: JobStatus,
    /// Who the job belongs to.
    pub ownership: JobOwnership,
    pub progress: JobProgress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<AssetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_id: Option<String>,
    /// The resource an install or removal is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    /// Which evaluated image an analysis describes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<AnalysisIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JobError>,
    /// What each module's first-open action came to, for the preparation that first opened its
    /// photograph ([`crate::FirstOpen`]). Empty for every other job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_open: Vec<crate::FirstOpen>,
    /// The request that started the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// A task job's candidates (`crate::CandidateRead`), in number order, every one it published
    /// with its state; present for every task job, and for no other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<crate::CandidateRead>>,
}

impl JobRecord {
    /// The module a capability job belongs to; empty for any other kind.
    pub(crate) fn module(&self) -> &str {
        self.module_id.as_deref().unwrap_or_default()
    }
}

/// The state a job's worker and the owner share: the cancel flag with its reason, set by the
/// owner, and the activity it publishes to once its lane picks it up, which carries its progress.
/// A job has no activity before that: nothing reports progress before it runs, and a queued job's
/// progress reads empty.
#[derive(Default)]
struct JobChanges {
    revision: AtomicU64,
    armed: AtomicBool,
    wake: Mutex<Option<crate::api::EventWake>>,
}
impl std::fmt::Debug for JobChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobChanges")
            .field("revision", &self.revision.load(Ordering::Acquire))
            .finish()
    }
}
impl JobChanges {
    fn changed(&self) {
        // A saturated token fails explicitly rather than silently dropping all subsequent changes.
        self.revision
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .expect("job change token exhausted");
        if self.armed.swap(false, Ordering::AcqRel) {
            let wake = self.wake.lock().expect("job wake").clone();
            if let Some(wake) = wake {
                wake();
            }
        }
    }
}
#[derive(Debug, Default)]
pub struct JobControl {
    changes: Arc<JobChanges>,
    cancelled: AtomicBool,
    published: AtomicBool,
    reason: Mutex<Option<String>>,
    waiters: Condvar,
    wait_generation: AtomicU64,
    activity: Mutex<Option<Activity>>,
    /// Cancelled with the job, so a render the job runs stops within one row or chunk without
    /// the job polling for it: the render's passes read this token themselves.
    render: Cancel,
    /// A clone of the socket of the network request the job is making, if any: its cancel shuts
    /// the socket down, so a read or write blocked on it returns at once.
    connection: Mutex<Option<TcpStream>>,
    /// The answer so far of a job that reports one while it runs, which `job.read` answers as its
    /// `result` until the job ends; none for every other job.
    partial: Mutex<Option<Value>>,
}

impl JobControl {
    /// The control of a job nothing has cancelled. The owner makes one per job; a transport's own
    /// tests make theirs.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// A worker crossed its visible publication point. Later cooperative cancellation cannot
    /// turn that completed publication into a claim that nothing changed.
    pub(crate) fn mark_published(&self) {
        self.published.store(true, Ordering::Release);
    }

    /// The cancel flag itself, for work that checks a plain flag between its steps, as a source
    /// preparation's decode, development and artifact reads do.
    pub(crate) fn flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// Ask the job to stop at its next checkpoint. The first reason given is the one reported.
    pub fn cancel(&self, reason: &str) {
        let mut held = self.reason.lock().expect("job cancel reason");
        if held.is_none() {
            *held = Some(reason.to_owned());
        }
        self.cancelled.store(true, Ordering::Release);
        self.bump_wait_generation();
        self.waiters.notify_all();
        self.render.cancel();
        if let Some(socket) = self.connection.lock().expect("job connection").as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Snapshot before checking an external result, then pass it to `wait_for_change` so a
    /// completion arriving between the result check and sleeping cannot be lost.
    pub fn wait_generation(&self) -> u64 {
        self.wait_generation.load(Ordering::Acquire)
    }

    /// Wait for cancellation, a new completion generation, or this active operation's timeout.
    /// Returns whether the job was cancelled. No thread or timer exists when no operation waits.
    pub fn wait_for_change(&self, observed: u64, timeout: std::time::Duration) -> bool {
        let held = self.reason.lock().expect("job cancel reason");
        if self.is_cancelled() || self.wait_generation() != observed {
            return self.is_cancelled();
        }
        let _held = self
            .waiters
            .wait_timeout(held, timeout)
            .expect("job cancellation wait");
        self.is_cancelled()
    }

    pub(crate) fn wait_cancelled(&self, timeout: std::time::Duration) -> bool {
        self.wait_for_change(self.wait_generation(), timeout)
    }

    fn bump_wait_generation(&self) {
        self.wait_generation
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .expect("job wait generation exhausted");
    }

    /// Wake a worker waiting for cancellation when its external result is now available.
    pub fn wake_waiters(&self) {
        let _held = self.reason.lock().expect("job cancel reason");
        self.bump_wait_generation();
        self.waiters.notify_all();
    }

    /// Keep a clone of `socket`, the connection of the job's network request, for `cancel` to shut
    /// down, as the host's transport does for each connection it opens; `false`, keeping nothing,
    /// if the job is already cancelled. The check and the registration share the lock `cancel`
    /// takes after setting its flag, so a cancel cannot fall between them.
    pub fn hold_connection(&self, socket: &TcpStream) -> io::Result<bool> {
        let mut held = self.connection.lock().expect("job connection");
        if self.is_cancelled() {
            return Ok(false);
        }
        *held = Some(socket.try_clone()?);
        Ok(true)
    }

    /// Drop the connection's clone once its request is over.
    pub fn release_connection(&self) {
        *self.connection.lock().expect("job connection") = None;
    }

    /// The render cancellation token this job's cancel also sets, for a job that renders.
    pub(crate) fn render_cancel(&self) -> &Cancel {
        &self.render
    }

    /// The `cancelled` error naming why the job was stopped.
    pub fn cancelled_error(&self) -> Error {
        let reason = self
            .reason
            .lock()
            .expect("job cancel reason")
            .clone()
            .unwrap_or_else(|| CANCELLED.to_owned());
        Error::cancelled(reason)
    }

    /// `Err(cancelled)` once the job has been asked to stop.
    pub fn checkpoint(&self) -> Result<(), Error> {
        if self.is_cancelled() {
            Err(self.cancelled_error())
        } else {
            Ok(())
        }
    }

    /// Attach the activity this job publishes to, once its lane picks it up. Owner-only: called
    /// exactly once, from `Jobs::dispatch`, before the job's work reaches its worker thread.
    pub(crate) fn begin_activity(&self, mut activity: Activity) {
        let changes = self.changes.clone();
        activity.on_progress(Arc::new(move || changes.changed()));
        *self.activity.lock().expect("job activity") = Some(activity);
    }

    /// Report progress: forwarded straight to the job's activity, the one progress model every
    /// publisher on the board shares. Called from the job's own worker thread.
    pub(crate) fn set_progress(&self, fraction: Option<f64>, message: &str) {
        if let Some(activity) = self.activity.lock().expect("job activity").as_ref() {
            activity.progress(fraction, message);
        }
    }

    /// Report the phase the job has reached, on its activity. Called from the job's own worker
    /// thread.
    pub(crate) fn set_phase(&self, phase: &'static str) {
        if let Some(activity) = self.activity.lock().expect("job activity").as_ref() {
            activity.phase(phase);
        }
    }

    /// Change the answer so far that `job.read` reports as the running job's `result`, starting
    /// from `null`: a job whose answer grows as it works, a row at a time, updates it in place.
    /// Called from the job's own worker thread; forgotten once the job ends, when its result, or
    /// its error, is what is read.
    pub(crate) fn update_partial(&self, update: impl FnOnce(&mut Value)) {
        {
            let mut partial = self.partial.lock().expect("job partial answer");
            update(partial.get_or_insert(Value::Null));
        }
        self.changes.changed();
    }

    /// Something `job.read` answers for this job beside its record changed, as a task job's
    /// candidates do when one is published, released or accepted: a held `job.wait` answers.
    pub(crate) fn changed(&self) {
        self.changes.changed();
    }

    /// The answer so far, for `job.read` while the job runs.
    fn partial(&self) -> Option<Value> {
        self.partial.lock().expect("job partial answer").clone()
    }

    /// The progress this job currently reports on the board, for `job.read` to answer with while it
    /// runs. A job with no activity yet reports nothing.
    fn progress(&self) -> JobProgress {
        self.activity
            .lock()
            .expect("job activity")
            .as_ref()
            .and_then(Activity::progress_snapshot)
            .unwrap_or_default()
    }

    /// End the job's activity with this outcome, once a job's result is in; a job that never
    /// started running has no activity to end. The index lane also ends its own listings' this way.
    pub(crate) fn finish_activity(&self, outcome: Outcome) {
        if let Some(activity) = self.activity.lock().expect("job activity").take() {
            activity.finish(outcome);
        }
    }
}

/// What a lane runs: everything the job needs, moved to the worker, returning the job's result.
pub(crate) type Work = Box<dyn FnOnce() -> Result<Value, Error> + Send>;
/// Posts one finished lane job back into the owner's channel. Called on the lane thread.
pub(crate) type Deliver = Arc<dyn Fn(JobId, Result<Value, Error>) + Send + Sync>;

/// What a finished job leaves for its clients to read. A prepared asset and a report stay typed,
/// so `job.adopt` takes the asset without a round trip through JSON and the table holds a report in
/// its own compact form; each is encoded only when a client reads it.
pub(crate) enum Output {
    Value(Value),
    /// A prepared asset's state, and a new asset's first-open reports, which the job's record
    /// lists beside its result.
    Asset(Box<EditorState>, Vec<crate::FirstOpen>),
    Report(Box<Report>),
}

impl Output {
    fn value(&self) -> Value {
        match self {
            Self::Value(value) => value.clone(),
            Self::Asset(state, _) => json!(state),
            Self::Report(report) => json!(report),
        }
    }
}

/// What makes two requests the same work, so the second joins the first: a source preparation's
/// flight, or an analysis identity. A source flight is joinable while its job is live; an analysis
/// identity also while its report or failure is kept, which is how a repeated request is a cache
/// hit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum JoinKey {
    Source(Box<SourceFlightKey>),
    Analysis(Box<AnalysisIdentity>),
}

impl JoinKey {
    /// Whether a job that ended in `status` still answers a request for its key.
    fn kept_after(&self, status: JobStatus) -> bool {
        match self {
            Self::Source(_) => false,
            Self::Analysis(_) => matches!(status, JobStatus::Ready | JobStatus::Failed),
        }
    }
}

/// The clients a shared job belongs to.
#[derive(Debug, Default)]
struct Interest {
    /// Every client that has requested the job. It decides who may read or cancel it, so a client
    /// that cancelled still reads the outcome.
    requesters: BTreeSet<ClientId>,
    /// The clients that still want the work. When the last leaves a live job, the work stops.
    interested: BTreeSet<ClientId>,
}

/// A source preparation or an analysis the owner is about to schedule on its own worker. Its
/// identity is chosen by the caller, so the worker's task can carry it before it is recorded.
pub(crate) struct Opened {
    pub job_id: JobId,
    pub kind: JobKind,
    /// The requesting client; `None` for a report the desktop's own preview worker produced.
    pub client: Option<ClientId>,
    pub key: Option<JoinKey>,
    pub asset_id: Option<AssetId>,
    pub control: Arc<JobControl>,
}

/// A job the index, preview or library lane is about to run on its own workers
/// ([`Family::Catalog`]). Its identity is
/// chosen by the lane, so the work it queues can carry it before it is recorded.
pub(crate) struct CatalogOpened {
    pub job_id: JobId,
    pub kind: JobKind,
    pub asset_id: Option<AssetId>,
    /// The request that started it, when one did.
    pub origin: Option<Origin>,
    /// Shared with the lane's worker: the cancel flag it checks and the activity it publishes to.
    pub control: Arc<JobControl>,
}

/// What a client's leaving a shared job means for its work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Release {
    /// Other clients still want it, or it had already finished: leave the work alone.
    Kept,
    /// Nobody is interested any more and the job is live: its control is cancelled and its key no
    /// longer joins, so the owner stops its work on the worker that holds it.
    Stopped,
}

/// A lane job the owner is about to queue. Its identity is chosen by the caller, so work that
/// names its own job, such as an install's staging directory, can be built before it is queued.
pub(crate) struct NewJob {
    pub job_id: JobId,
    pub kind: JobKind,
    pub module_id: Option<String>,
    pub resource_id: Option<String>,
    pub asset_id: Option<AssetId>,
    pub origin: Option<Origin>,
    /// Grants the job runs under; revoking one cancels it.
    pub grants: Vec<String>,
    /// What the job publishes once its lane picks it up; its `job_id` is filled in then. `None`
    /// derives it from the capability job's kind, module and resource.
    pub activity: Option<ActivitySpec>,
}

struct Entry {
    /// The record's fixed fields and status; `progress`, `result` and `error` are filled in when a
    /// client reads it.
    record: JobRecord,
    output: Option<Output>,
    error: Option<Error>,
    control: Arc<JobControl>,
    /// Present for a shared job, which belongs to the clients interested in it.
    interest: Option<Interest>,
    key: Option<JoinKey>,
    /// Present while a lane job waits; taken when it is dispatched.
    work: Option<Work>,
    grants: Vec<String>,
    origin: Option<Origin>,
    activity: Option<ActivitySpec>,
    /// When and in which consent generation an instrumented job began ([`Jobs::usage_start`]).
    usage: Option<UsageStart>,
}

/// An instrumented job's start, so its terminal outcome is recorded with its duration in the
/// generation it began in: work begun before an opt-in, or across a revocation, records nothing.
#[derive(Clone, Copy, Debug)]
struct UsageStart {
    generation: crate::usage::Generation,
    started: std::time::Instant,
    image: Option<crate::usage::ImageId>,
    /// The photographs a Develop has newly created so far, batch by batch as each commits
    /// ([`Jobs::usage_added`]), so a cancelled or failed one still counts what it committed.
    added: u64,
}

impl Entry {
    fn new(record: JobRecord, control: Arc<JobControl>) -> Self {
        Self {
            record,
            output: None,
            error: None,
            control,
            interest: None,
            key: None,
            work: None,
            grants: Vec::new(),
            origin: None,
            activity: None,
            usage: None,
        }
    }

    fn read(&self) -> JobRecord {
        let mut record = self.record.clone();
        let live = !record.status.is_finished();
        if live {
            record.progress = self.control.progress();
        }
        record.result = match &self.output {
            Some(output) => Some(output.value()),
            None if live => self.control.partial(),
            None => None,
        };
        if let Some(Output::Asset(_, first_open)) = &self.output {
            record.first_open.clone_from(first_open);
        }
        record.error = self.error.as_ref().map(JobError::from);
        record.request_id = self.origin.as_ref().map(|origin| origin.request_id.clone());
        record.ownership = if self.interest.is_some() {
            JobOwnership::Clients
        } else {
            JobOwnership::Catalog
        };
        record
    }

    fn family(&self) -> Family {
        self.record.kind.family()
    }

    fn is_live(&self) -> bool {
        !self.record.status.is_finished()
    }

    /// Whether `client` may read and cancel this job: any client for a lane job, and a client that
    /// requested it for a shared one.
    fn readable_by(&self, client: ClientId) -> bool {
        self.interest
            .as_ref()
            .is_none_or(|interest| interest.requesters.contains(&client))
    }

    /// `client` asks for this shared job: it becomes one of its requesters, and one of the clients
    /// that want it while it is live. A finished job needs no worker, so joining it never revives
    /// interest in work.
    fn join(&mut self, client: ClientId) {
        let live = self.is_live();
        let interest = self.interest.get_or_insert_with(Interest::default);
        interest.requesters.insert(client);
        if live {
            interest.interested.insert(client);
        }
    }
}

struct Dispatch {
    job_id: JobId,
    control: Arc<JobControl>,
    work: Work,
}

struct LaneState {
    lane: Lane,
    waiting: VecDeque<JobId>,
    running: Option<JobId>,
    sender: Option<SyncSender<Dispatch>>,
    thread: Option<JoinHandle<()>>,
}

impl LaneState {
    fn new(lane: Lane) -> Self {
        Self {
            lane,
            waiting: VecDeque::new(),
            running: None,
            sender: None,
            thread: None,
        }
    }
}

/// A job that just finished, for the owner to act on.
pub(crate) struct Finished {
    pub record: JobRecord,
    pub origin: Option<Origin>,
}

/// What a lane job's cancel did.
pub(crate) enum Cancelled {
    /// The job was waiting and is now `cancelled`.
    Removed(JobRecord),
    /// The job is running and will stop at its next checkpoint.
    Requested(JobRecord),
    /// The job had already finished; nothing changed.
    Finished(JobRecord),
}

/// The activity one capability job publishes, from the moment its lane picks it up to the moment
/// it reports back. `detail` names the resource an install or removal is for, or otherwise the
/// module, so the panel's job row says which one is running without a dynamic label.
fn capability_activity(record: &JobRecord) -> ActivitySpec {
    let (kind, label): (&'static str, &'static str) = match record.kind {
        JobKind::Install => (INSTALL, "Installing resource"),
        JobKind::Remove => (REMOVE, "Removing resource"),
        JobKind::Task => ("module.task", "Running task"),
        JobKind::Load => (crate::capabilities::runtime::LOAD, "Loading model"),
        _ => ("export", "Exporting JPEG"),
    };
    let detail = match &record.resource_id {
        Some(resource_id) => format!("{}/{resource_id}", record.module()),
        None => record.module().to_owned(),
    };
    ActivitySpec {
        kind,
        label,
        detail: Some(detail),
        asset_id: None,
        job_id: Some(record.job_id.to_string()),
    }
}

/// Record an instrumented job's terminal outcome in the generation it began in: a source
/// preparation's, an export's (the files it wrote) or a catalog scan's `operation.end`, and the
/// originals a Develop newly committed as `images.added`, counted as its batches committed
/// ([`Jobs::usage_added`]), whether it then completed, was cancelled or failed (photographs it
/// linked to or relinked add nothing). Reads the finished record and its output in place;
/// allocates nothing.
fn usage_finished(collector: &crate::usage::Collector, start: UsageStart, entry: &Entry) {
    use crate::usage::{DurationMs, EventKind, OperationEnd, Outcome as Ended};
    let outcome = match entry.record.status {
        JobStatus::Ready => Ended::Completed,
        JobStatus::Cancelled | JobStatus::Superseded => Ended::Cancelled,
        _ => match entry.error.as_ref().map(|error| error.kind) {
            Some(
                ErrorKind::Validation
                | ErrorKind::Conflict
                | ErrorKind::ConsentRequired
                | ErrorKind::Forbidden
                | ErrorKind::NotReady
                | ErrorKind::ResourceLimit
                | ErrorKind::PreparationRequired
                | ErrorKind::SourceUnavailable,
            ) => Ended::Refused,
            _ => Ended::Failed,
        },
    };
    let duration = DurationMs::from_duration(start.started.elapsed());
    let value = match &entry.output {
        Some(Output::Value(value)) => Some(value),
        _ => None,
    };
    let kind = match entry.record.kind {
        JobKind::Prepare => {
            // The prepared photograph's image ID, from the fingerprint its state already holds.
            let image = match &entry.output {
                Some(Output::Asset(state, _)) => collector.image_id(&state.asset.fingerprint),
                _ => start.image,
            };
            EventKind::OperationEnd(OperationEnd::source_preparation(outcome, duration, image))
        }
        JobKind::Export => EventKind::OperationEnd(OperationEnd::export(
            outcome,
            duration,
            (outcome == Ended::Completed).then_some(1),
            start.image,
        )),
        JobKind::BatchExport => {
            let written = value
                .and_then(|value| value["written"].as_array())
                .map_or(0, |written| written.len() as u64);
            EventKind::OperationEnd(OperationEnd::export(
                outcome,
                duration,
                (outcome == Ended::Completed).then_some(written),
                None,
            ))
        }
        JobKind::IndexRefresh => {
            EventKind::OperationEnd(OperationEnd::catalog_scan(outcome, duration))
        }
        JobKind::DevelopPicks => match crate::usage::AddedCount::new(start.added) {
            Some(count) => EventKind::ImagesAdded { count },
            None => return,
        },
        _ => return,
    };
    collector.record_in(start.generation, kind);
}

fn unknown(job_id: &JobId) -> Error {
    Error::validation(format!("unknown job {job_id}"))
}

/// The one job table and its lanes. The catalog owner holds the only instance.
pub(crate) struct Jobs {
    entries: HashMap<JobId, Entry>,
    wake: Option<crate::api::EventWake>,
    watched: BTreeSet<JobId>,
    /// Finished jobs in the order they finished, every family together; [`Family::retained`] bounds
    /// each family's share.
    finished: VecDeque<JobId>,
    /// The live, or still answering, job for each join key.
    keys: HashMap<JoinKey, JobId>,
    lanes: [LaneState; 3],
    deliver: Deliver,
    /// Where every lane job publishes from the moment its lane picks it up, so `activity.list`
    /// shows capability work and export beside source preparation and analysis.
    board: Arc<ActivityBoard>,
    /// Where an instrumented kind's terminal outcome is recorded ([`UsageStart`]).
    usage: Arc<crate::usage::Collector>,
}

impl Jobs {
    pub(crate) fn new(deliver: Deliver, board: Arc<ActivityBoard>) -> Self {
        Self {
            entries: HashMap::new(),
            wake: None,
            watched: BTreeSet::new(),
            finished: VecDeque::new(),
            keys: HashMap::new(),
            lanes: [
                LaneState::new(Lane::Transfer),
                LaneState::new(Lane::Module),
                LaneState::new(Lane::Export),
            ],
            deliver,
            board,
            usage: Arc::new(crate::usage::Collector::new()),
        }
    }

    /// The host's usage collector, which each instrumented job's terminal outcome is recorded in.
    pub(crate) fn set_usage(&mut self, usage: Arc<crate::usage::Collector>) {
        self.usage = usage;
    }

    /// The usage start of a new job of `kind`: the consent generation and the moment it was
    /// opened, for a kind whose terminal outcome is a usage event, while collection is on. One
    /// atomic load otherwise.
    fn usage_start(&self, kind: JobKind) -> Option<UsageStart> {
        if !matches!(
            kind,
            JobKind::Prepare
                | JobKind::Export
                | JobKind::BatchExport
                | JobKind::IndexRefresh
                | JobKind::DevelopPicks
        ) {
            return None;
        }
        let generation = self.usage.gate().current()?;
        Some(UsageStart {
            generation,
            started: std::time::Instant::now(),
            image: None,
            added: 0,
        })
    }

    /// The image a job is about, for its terminal usage event: the open photograph an export of
    /// it writes. Nothing when the job is not instrumented or collection was off at its start.
    pub(crate) fn set_usage_image(&mut self, job_id: &JobId, image: crate::usage::ImageId) {
        if let Some(start) = self
            .entries
            .get_mut(job_id)
            .and_then(|entry| entry.usage.as_mut())
        {
            start.image = Some(image);
        }
    }

    /// `created` photographs a running Develop's batch has just committed as new, counted toward
    /// the `images.added` it records when it ends, however it ends. Nothing when the job is not
    /// instrumented, collection was off at its start, or it records no usage event (a retry).
    pub(crate) fn usage_added(&mut self, job_id: &JobId, created: u64) {
        if let Some(start) = self
            .entries
            .get_mut(job_id)
            .and_then(|entry| entry.usage.as_mut())
        {
            start.added = start.added.saturating_add(created);
        }
    }

    /// A job that records no usage event when it ends: a retry answered from its first attempt.
    pub(crate) fn forget_usage(&mut self, job_id: &JobId) {
        if let Some(entry) = self.entries.get_mut(job_id) {
            entry.usage = None;
        }
    }

    pub(crate) fn set_wake(&mut self, wake: crate::api::EventWake) {
        self.wake = Some(wake);
    }

    pub(crate) fn change_for(&self, job: &JobId, client: ClientId) -> Result<u64, Error> {
        let entry = self
            .entries
            .get(job)
            .filter(|entry| entry.readable_by(client))
            .ok_or_else(|| unknown(job))?;
        Ok(entry.control.changes.revision.load(Ordering::Acquire))
    }
    pub(crate) fn watch_job(&mut self, job: &JobId) {
        self.watched.insert(job.clone());
        if let Some(entry) = self.entries.get(job) {
            *entry.control.changes.wake.lock().expect("job wake") = self.wake.clone();
            entry.control.changes.armed.store(true, Ordering::Release);
        }
    }
    pub(crate) fn watched_jobs<'a>(&mut self, watched: impl Iterator<Item = &'a JobId>) {
        let watched: BTreeSet<_> = watched.cloned().collect();
        for job in self.watched.difference(&watched) {
            if let Some(entry) = self.entries.get(job) {
                entry.control.changes.armed.store(false, Ordering::Release);
                *entry.control.changes.wake.lock().expect("job wake") = None;
            }
        }
        self.watched = watched;
    }

    /// The board this table publishes every running lane job to, for a test that wants to read what
    /// a job reported without going through `read`'s own `JobRecord` copy.
    #[cfg(test)]
    pub(crate) fn board(&self) -> &Arc<ActivityBoard> {
        &self.board
    }

    // Reading.

    /// One job as the owner reads it, with its live progress, whoever asked for it.
    pub(crate) fn read(&self, job_id: &JobId) -> Option<JobRecord> {
        self.entries.get(job_id).map(Entry::read)
    }

    /// One job as `client` reads it: any lane job, and a shared job this client requested. Any
    /// other job, or one the table no longer keeps, is `validation`.
    pub(crate) fn read_for(&self, job_id: &JobId, client: ClientId) -> Result<JobRecord, Error> {
        self.entries
            .get(job_id)
            .filter(|entry| entry.readable_by(client))
            .map(Entry::read)
            .ok_or_else(|| unknown(job_id))
    }

    /// One job as any client reads it, whoever requested it: for a cancel that may stop a shared
    /// job its caller never requested. One the table does not keep is `validation`.
    pub(crate) fn read_any(&self, job_id: &JobId) -> Result<JobRecord, Error> {
        self.read(job_id).ok_or_else(|| unknown(job_id))
    }

    /// The kind of a job `client` may read.
    pub(crate) fn kind_for(&self, job_id: &JobId, client: ClientId) -> Result<JobKind, Error> {
        self.entries
            .get(job_id)
            .filter(|entry| entry.readable_by(client))
            .map(|entry| entry.record.kind)
            .ok_or_else(|| unknown(job_id))
    }

    /// The kind of a job, whoever asked for it.
    pub(crate) fn kind(&self, job_id: &JobId) -> Option<JobKind> {
        self.entries.get(job_id).map(|entry| entry.record.kind)
    }

    /// Whether `client` still wants this live shared job.
    pub(crate) fn wanted_by(&self, job_id: &JobId, client: ClientId) -> bool {
        self.entries.get(job_id).is_some_and(|entry| {
            entry.is_live()
                && entry
                    .interest
                    .as_ref()
                    .is_some_and(|interest| interest.interested.contains(&client))
        })
    }

    /// Whether any client still wants this shared job.
    pub(crate) fn wanted(&self, job_id: &JobId) -> bool {
        self.entries.get(job_id).is_some_and(|entry| {
            entry
                .interest
                .as_ref()
                .is_some_and(|interest| !interest.interested.is_empty())
        })
    }

    /// Whether any job of this family is queued or running.
    pub(crate) fn any_live(&self, family: Family) -> bool {
        self.entries
            .values()
            .any(|entry| entry.family() == family && entry.is_live())
    }

    /// Every queued or running job of one of `kinds`, in identity order.
    pub(crate) fn live_of(&self, kinds: &[JobKind]) -> Vec<(JobId, JobKind)> {
        let mut live: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.is_live() && kinds.contains(&entry.record.kind))
            .map(|(job_id, entry)| (job_id.clone(), entry.record.kind))
            .collect();
        live.sort_by(|(left, _), (right, _)| left.cmp(right));
        live
    }

    /// Which joinable source flight will allocate new planes: [`JobKind::Prepare`] when a live
    /// preparation of an original nobody has left is among them, else [`JobKind::Develop`] for a
    /// redevelopment, and `None` when there is neither. A flight that only reads artifacts
    /// allocates none.
    pub(crate) fn development_in_flight(&self) -> Option<JobKind> {
        let mut found = None;
        for (key, job_id) in &self.keys {
            let kind = match (key, self.entries.get(job_id)) {
                (JoinKey::Source(_), Some(entry)) => entry.record.kind,
                _ => continue,
            };
            match kind {
                JobKind::Prepare => return Some(kind),
                JobKind::Develop => found = Some(kind),
                _ => {}
            }
        }
        found
    }

    /// The request that started the job, when one did.
    pub(crate) fn origin(&self, job_id: &JobId) -> Option<&Origin> {
        self.entries.get(job_id)?.origin.as_ref()
    }

    /// A finished shared job's outcome as `client` reads it: its status, what it left and its
    /// error, for `job.adopt` to take the prepared asset from.
    pub(crate) fn outcome_for(
        &self,
        job_id: &JobId,
        client: ClientId,
    ) -> Result<(JobStatus, Option<&Output>, Option<&Error>), Error> {
        let entry = self
            .entries
            .get(job_id)
            .filter(|entry| entry.readable_by(client))
            .ok_or_else(|| unknown(job_id))?;
        Ok((
            entry.record.status,
            entry.output.as_ref(),
            entry.error.as_ref(),
        ))
    }

    /// The job a key names, live or still answering.
    pub(crate) fn keyed(&self, key: &JoinKey) -> Option<&JobId> {
        self.keys.get(key)
    }

    // Shared jobs: source preparation, analysis and the catalog's jobs.

    /// Join the job for this key: `client` becomes one of its requesters, and one of the clients
    /// that want it while it is live. A finished job needs no worker, so joining it never revives
    /// interest in work.
    pub(crate) fn join(&mut self, key: &JoinKey, client: ClientId) -> Option<JobId> {
        let job_id = self.keys.get(key)?.clone();
        self.entries.get_mut(&job_id)?.join(client);
        Some(job_id)
    }

    /// Record a shared job the owner has just handed to its own worker: `queued` until the worker
    /// starts it.
    pub(crate) fn open(&mut self, opened: Opened) {
        self.insert(opened);
    }

    /// Record a shared job that is already done, such as an import the verified cache answers or a
    /// report the desktop's preview worker produced.
    pub(crate) fn open_finished(&mut self, opened: Opened, output: Output) {
        let job_id = opened.job_id.clone();
        self.insert(opened);
        self.finish(&job_id, Ok(output));
    }

    /// Record a job the index, preview or library lane runs on its own workers
    /// ([`Family::Catalog`]): `queued` until
    /// the lane starts it ([`Self::start`]), then finished through [`Self::finish`]. Like a lane
    /// job it belongs to no client: any client reads it, a cancel stops it for everyone
    /// ([`Self::cancel`], after which the owner tells the lane) and a disconnect never touches it.
    pub(crate) fn open_catalog(&mut self, opened: CatalogOpened) {
        self.insert_catalog(opened, None);
    }

    /// Record a catalog job shared by interest, one per task of its lane: `client`, the request
    /// that opened it, is its first requester and wants it; a later request for the same task
    /// joins it by its id ([`Self::join_catalog`]). It belongs to the clients that want it, as a
    /// source job does: its requesters read it, a cancel or disconnect releases the caller's
    /// interest ([`Self::release`], [`Self::disconnect`]), and only the last release stops it,
    /// after which the owner tells the lane. `None` for work no client has requested yet, which no
    /// client reads until one joins it.
    pub(crate) fn open_catalog_shared(&mut self, opened: CatalogOpened, client: Option<ClientId>) {
        let interest = Interest {
            requesters: client.into_iter().collect(),
            interested: client.into_iter().collect(),
        };
        self.insert_catalog(opened, Some(interest));
    }

    /// `client` joins `job_id`, a catalog job shared by interest ([`Self::open_catalog_shared`]):
    /// a later request for its task. It becomes one of its requesters, and one of the clients that
    /// want it while it is live. `false`, changing nothing, when the table holds no shared catalog
    /// job of that id.
    pub(crate) fn join_catalog(&mut self, job_id: &JobId, client: ClientId) -> bool {
        match self.entries.get_mut(job_id) {
            Some(entry) if entry.family() == Family::Catalog && entry.interest.is_some() => {
                entry.join(client);
                true
            }
            _ => false,
        }
    }

    /// Join an admitted source job by its durable identity without resolving new targets.
    pub(crate) fn join_source(&mut self, job_id: &JobId, client: ClientId) -> bool {
        match self.entries.get_mut(job_id) {
            Some(entry) if entry.family() == Family::Source && entry.interest.is_some() => {
                entry.join(client);
                true
            }
            _ => false,
        }
    }

    pub(crate) fn published(&self, job_id: &JobId) -> bool {
        self.entries
            .get(job_id)
            .is_some_and(|entry| entry.control.published.load(Ordering::Acquire))
    }

    /// Whether `job_id` belongs to the clients interested in it — a source job, an analysis or a
    /// catalog job shared by interest — rather than to no client.
    pub(crate) fn shared(&self, job_id: &JobId) -> bool {
        self.entries
            .get(job_id)
            .is_some_and(|entry| entry.interest.is_some())
    }

    fn insert_catalog(&mut self, opened: CatalogOpened, interest: Option<Interest>) {
        let CatalogOpened {
            job_id,
            kind,
            asset_id,
            origin,
            control,
        } = opened;
        debug_assert_eq!(
            kind.family(),
            Family::Catalog,
            "{kind:?} is not a catalog job"
        );
        let mut entry = Entry::new(
            JobRecord {
                job_id: job_id.clone(),
                kind,
                status: JobStatus::Queued,
                ownership: JobOwnership::Catalog,
                progress: JobProgress::default(),
                asset_id,
                module_id: None,
                resource_id: None,
                identity: None,
                result: None,
                first_open: Vec::new(),
                error: None,
                request_id: None,
                candidates: None,
            },
            control,
        );
        entry.origin = origin;
        entry.interest = interest;
        entry.usage = self.usage_start(kind);
        self.entries.insert(job_id, entry);
    }

    fn insert(&mut self, opened: Opened) {
        let Opened {
            job_id,
            kind,
            client,
            key,
            asset_id,
            control,
        } = opened;
        let identity = match &key {
            Some(JoinKey::Analysis(identity)) => Some((**identity).clone()),
            _ => None,
        };
        let mut entry = Entry::new(
            JobRecord {
                job_id: job_id.clone(),
                kind,
                status: JobStatus::Queued,
                ownership: JobOwnership::Catalog,
                progress: JobProgress::default(),
                asset_id,
                module_id: None,
                resource_id: None,
                identity,
                result: None,
                error: None,
                first_open: Vec::new(),
                request_id: None,
                candidates: None,
            },
            control,
        );
        entry.interest = Some(Interest {
            requesters: client.into_iter().collect(),
            interested: client.into_iter().collect(),
        });
        if let Some(key) = key {
            self.keys.insert(key.clone(), job_id.clone());
            entry.key = Some(key);
        }
        entry.usage = self.usage_start(kind);
        self.entries.insert(job_id, entry);
    }

    /// The worker has started a queued shared job.
    pub(crate) fn start(&mut self, job_id: &JobId) {
        if let Some(entry) = self.entries.get_mut(job_id)
            && entry.record.status == JobStatus::Queued
        {
            entry.record.status = JobStatus::Running;
            entry.control.changes.changed();
        }
    }

    /// `client` leaves a shared job: it no longer wants the work but still reads the outcome. The
    /// last client leaving a live job cancels its control and stops its key from joining; the owner
    /// then stops the work where its worker holds it. `validation` when this client never
    /// requested the job, which is how a foreign or unknown job is refused.
    pub(crate) fn release(&mut self, job_id: &JobId, client: ClientId) -> Result<Release, Error> {
        let entry = self
            .entries
            .get_mut(job_id)
            .filter(|entry| entry.readable_by(client))
            .ok_or_else(|| unknown(job_id))?;
        let live = entry.is_live();
        let Some(interest) = entry.interest.as_mut() else {
            return Err(unknown(job_id));
        };
        let held = interest.interested.remove(&client);
        if held && live && interest.interested.is_empty() {
            self.stop(job_id);
            return Ok(Release::Stopped);
        }
        Ok(Release::Kept)
    }

    /// A client is gone: it leaves every shared job it wanted, exactly as a cancel does, and owns
    /// nothing any more. Returns the live jobs that lost their last interested client, whose work
    /// the owner then stops (a shared catalog job's through its lane). Lane jobs, and catalog jobs
    /// not shared by interest, are untouched: a disconnect never cancels them.
    pub(crate) fn disconnect(&mut self, client: ClientId) -> Vec<(JobId, JobKind)> {
        let mut orphaned = Vec::new();
        for (job_id, entry) in &mut self.entries {
            let live = entry.is_live();
            let Some(interest) = entry.interest.as_mut() else {
                continue;
            };
            interest.requesters.remove(&client);
            if interest.interested.remove(&client) && live && interest.interested.is_empty() {
                orphaned.push((job_id.clone(), entry.record.kind));
            }
        }
        orphaned.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (job_id, _) in &orphaned {
            self.stop(job_id);
        }
        orphaned
    }

    /// Nobody wants this live shared job: cancel its control and stop its key from joining.
    fn stop(&mut self, job_id: &JobId) {
        let Some(entry) = self.entries.get_mut(job_id) else {
            return;
        };
        entry.control.cancel(CANCELLED);
        if let Some(key) = &entry.key
            && self.keys.get(key) == Some(job_id)
        {
            self.keys.remove(key);
        }
    }

    // Finishing.

    /// Record a job's outcome and retire it. A shared job its last client left ends `cancelled`
    /// whatever its worker produced, and the result is discarded; otherwise success is `ready`, a
    /// `cancelled` error is `cancelled` with the reason the owner gave, and any other error is
    /// `failed`. A job that is not live is left as it is and `None` returned.
    pub(crate) fn finish(
        &mut self,
        job_id: &JobId,
        result: Result<Output, Error>,
    ) -> Option<Finished> {
        let entry = self.entries.get_mut(job_id)?;
        if !entry.is_live() {
            return None;
        }
        let cancel_requested = entry.control.is_cancelled();
        let abandoned = entry
            .interest
            .as_ref()
            .is_some_and(|interest| interest.interested.is_empty() && cancel_requested);
        // Captured from the still-live activity before it ends, so the record keeps the last
        // progress the board carried rather than an empty one.
        entry.record.progress = entry.control.progress();
        let result = if abandoned {
            Err(entry.control.cancelled_error())
        } else {
            result
        };
        match result {
            Ok(output) => {
                entry.record.status = JobStatus::Ready;
                entry.output = Some(output);
            }
            Err(error) if error.kind == ErrorKind::Cancelled => {
                entry.record.status = JobStatus::Cancelled;
                // A transport or module reports its own words for a stop; the reason the owner
                // gave is what a client needs to read.
                entry.error = Some(if cancel_requested {
                    entry.control.cancelled_error()
                } else {
                    error
                });
            }
            Err(error) => {
                entry.record.status = JobStatus::Failed;
                entry.error = Some(error);
            }
        }
        entry.control.finish_activity(match entry.record.status {
            JobStatus::Ready => Outcome::Completed,
            JobStatus::Failed => Outcome::Failed,
            _ => Outcome::Cancelled,
        });
        if let Some(interest) = entry.interest.as_mut() {
            interest.interested.clear();
        }
        if let Some(start) = entry.usage.take() {
            usage_finished(&self.usage, start, entry);
        }
        let finished = Finished {
            record: entry.read(),
            origin: entry.origin.clone(),
        };
        entry.control.changes.changed();
        self.retire(job_id);
        Some(finished)
    }

    /// A queued job a newer request replaced before it ran: a pending analysis another request
    /// displaced from the one slot. A running or finished job is left as it is and `None` is
    /// returned.
    pub(crate) fn supersede(&mut self, job_id: &JobId) -> Option<JobRecord> {
        let entry = self.entries.get_mut(job_id)?;
        if entry.record.status != JobStatus::Queued {
            return None;
        }
        entry.work = None;
        entry.record.status = JobStatus::Superseded;
        if let Some(interest) = entry.interest.as_mut() {
            interest.interested.clear();
        }
        let record = entry.read();
        entry.control.changes.changed();
        self.retire(job_id);
        Some(record)
    }

    /// Move a finished job to the finished records, stop its key answering unless its kind keeps
    /// it, and forget the oldest records past each bound: a family's own share, and for analysis
    /// the ready reports. A live job is never forgotten, because a worker still refers to it.
    fn retire(&mut self, job_id: &JobId) {
        let Some(entry) = self.entries.get(job_id) else {
            return;
        };
        let family = entry.family();
        let kind = entry.record.kind;
        if let Some(key) = &entry.key
            && !key.kept_after(entry.record.status)
            && self.keys.get(key) == Some(job_id)
        {
            self.keys.remove(key);
        }
        self.finished.push_back(job_id.clone());
        if family == Family::Analysis {
            let report = |entry: &Entry| matches!(entry.output, Some(Output::Report(_)));
            while self.count(|entry| entry.family() == Family::Analysis && report(entry))
                > MAX_READY_REPORTS
            {
                self.forget_oldest(|entry| entry.family() == Family::Analysis && report(entry));
            }
        }
        // The catalog's kinds each keep their own share ([`Family::retained`]).
        let share = move |entry: &Entry| match family {
            Family::Catalog => entry.record.kind == kind,
            _ => entry.family() == family,
        };
        while self.count(share) > family.retained() {
            self.forget_oldest(share);
        }
    }

    /// How many finished records match.
    fn count(&self, matching: impl Fn(&Entry) -> bool) -> usize {
        self.finished
            .iter()
            .filter(|id| self.entries.get(*id).is_some_and(&matching))
            .count()
    }

    /// Forget the oldest finished record that matches.
    fn forget_oldest(&mut self, matching: impl Fn(&Entry) -> bool) {
        let Some(position) = self
            .finished
            .iter()
            .position(|id| self.entries.get(id).is_some_and(&matching))
        else {
            return;
        };
        let Some(job_id) = self.finished.remove(position) else {
            return;
        };
        if let Some(entry) = self.entries.remove(&job_id)
            && let Some(key) = &entry.key
            && self.keys.get(key) == Some(&job_id)
        {
            self.keys.remove(key);
        }
    }

    // Lane jobs: capability work and export.

    /// Queue a lane job, or refuse it with `resource-limit` when its lane is full. The job starts
    /// at once when its lane is idle.
    pub(crate) fn submit(
        &mut self,
        job: NewJob,
        control: Arc<JobControl>,
        work: Work,
    ) -> Result<JobRecord, Error> {
        let lane = job
            .kind
            .lane()
            .ok_or_else(|| Error::internal("a lane job needs a lane kind"))?;
        if self.lanes[lane.index()].waiting.len() >= LANE_QUEUE {
            return Err(Error::resource_limit(format!(
                "the {} lane is full",
                lane.name()
            )));
        }
        let job_id = job.job_id;
        let mut entry = Entry::new(
            JobRecord {
                job_id: job_id.clone(),
                kind: job.kind,
                status: JobStatus::Queued,
                ownership: JobOwnership::Catalog,
                progress: JobProgress::default(),
                asset_id: job.asset_id,
                module_id: job.module_id,
                resource_id: job.resource_id,
                identity: None,
                result: None,
                error: None,
                first_open: Vec::new(),
                request_id: None,
                candidates: None,
            },
            control,
        );
        entry.work = Some(work);
        entry.grants = job.grants;
        entry.origin = job.origin;
        entry.activity = job.activity;
        entry.usage = self.usage_start(job.kind);
        self.entries.insert(job_id.clone(), entry);
        self.lanes[lane.index()].waiting.push_back(job_id.clone());
        if let Err(error) = self.dispatch(lane) {
            self.lanes[lane.index()].waiting.retain(|id| id != &job_id);
            self.entries.remove(&job_id);
            return Err(error);
        }
        Ok(self.entries[&job_id].read())
    }

    /// How many more jobs `lane` accepts now: its queue's free places, and one more while it is
    /// idle, since a job submitted to an idle lane starts at once rather than waiting.
    pub(crate) fn lane_room(&self, lane: Lane) -> usize {
        let state = &self.lanes[lane.index()];
        LANE_QUEUE.saturating_sub(state.waiting.len()) + usize::from(state.running.is_none())
    }

    /// Start the next waiting job of an idle lane, spawning its thread on first use.
    fn dispatch(&mut self, lane: Lane) -> Result<(), Error> {
        let state = &mut self.lanes[lane.index()];
        if state.running.is_some() {
            return Ok(());
        }
        let Some(job_id) = state.waiting.pop_front() else {
            return Ok(());
        };
        if state.sender.is_none() {
            let (sender, receiver) = sync_channel(1);
            let deliver = self.deliver.clone();
            let thread = thread::Builder::new()
                .name(format!("luxforge-{}-lane", state.lane.name()))
                .spawn(move || lane_worker(receiver, deliver))
                .map_err(|error| {
                    Error::resource_limit(format!("cannot start the {} lane: {error}", lane.name()))
                });
            match thread {
                Ok(thread) => {
                    state.sender = Some(sender);
                    state.thread = Some(thread);
                }
                Err(error) => {
                    state.waiting.push_front(job_id);
                    return Err(error);
                }
            }
        }
        let entry = self
            .entries
            .get_mut(&job_id)
            .expect("a waiting job has an entry");
        let work = entry.work.take().expect("a waiting job holds its work");
        entry.record.status = JobStatus::Running;
        entry.control.changes.changed();
        let spec = match entry.activity.take() {
            Some(spec) => ActivitySpec {
                job_id: Some(entry.record.job_id.to_string()),
                ..spec
            },
            None => capability_activity(&entry.record),
        };
        entry.control.begin_activity(self.board.begin(spec));
        let dispatch = Dispatch {
            job_id: job_id.clone(),
            control: entry.control.clone(),
            work,
        };
        state.running = Some(job_id);
        // The lane is idle, so its one-slot channel is empty and this never blocks.
        let sent = state
            .sender
            .as_ref()
            .expect("the lane thread was started")
            .send(dispatch);
        if sent.is_err() {
            let job_id = state.running.take().expect("the job was just started");
            self.finish(&job_id, Err(Error::internal("the lane stopped")));
        }
        Ok(())
    }

    /// Cancel a lane job for everyone: a waiting one is removed at once, a running one is asked to
    /// stop at its next checkpoint, and a finished one is left as it is.
    pub(crate) fn cancel(&mut self, job_id: &JobId, reason: &str) -> Option<Cancelled> {
        let entry = self.entries.get_mut(job_id)?;
        match entry.record.status {
            JobStatus::Queued => {
                entry.work = None;
                entry.control.cancel(reason);
                let lane = entry.record.kind.lane();
                let error = entry.control.cancelled_error();
                let record = self.finish(job_id, Err(error))?.record;
                if let Some(lane) = lane {
                    self.lanes[lane.index()].waiting.retain(|id| id != job_id);
                }
                Some(Cancelled::Removed(record))
            }
            JobStatus::Running => {
                entry.control.cancel(reason);
                Some(Cancelled::Requested(entry.read()))
            }
            _ => Some(Cancelled::Finished(entry.read())),
        }
    }

    /// A lane reported its running job: record the outcome and start the lane's next job. A result
    /// for a job that is not running is ignored.
    pub(crate) fn complete(
        &mut self,
        job_id: &JobId,
        result: Result<Value, Error>,
    ) -> Option<Finished> {
        let lane = self.entries.get(job_id)?.record.kind.lane()?;
        if self.lanes[lane.index()].running.as_ref() != Some(job_id) {
            return None;
        }
        let finished = self.finish(job_id, result.map(Output::Value))?;
        self.lanes[lane.index()].running = None;
        if let Err(error) = self.dispatch(lane) {
            // The lane thread exists already, so only a stopped thread gets here; every waiting job
            // fails rather than waiting forever.
            let waiting: Vec<JobId> = self.lanes[lane.index()].waiting.drain(..).collect();
            for job_id in waiting {
                self.finish(&job_id, Err(error.clone()));
            }
        }
        Some(finished)
    }

    /// Live and retained records of one module, oldest first.
    pub(crate) fn of_module(&self, module_id: &str) -> Vec<JobRecord> {
        let mut records: Vec<JobRecord> = self
            .entries
            .values()
            .filter(|entry| entry.record.module_id.as_deref() == Some(module_id))
            .map(Entry::read)
            .collect();
        let order = |record: &JobRecord| {
            self.finished
                .iter()
                .position(|id| id == &record.job_id)
                .unwrap_or(usize::MAX)
        };
        records.sort_by_key(|record| (order(record), record.job_id.clone()));
        records
    }

    /// The queued or running job of this kind for this module and resource, if any.
    pub(crate) fn live(
        &self,
        kind: JobKind,
        module_id: &str,
        resource_id: Option<&str>,
    ) -> Option<JobRecord> {
        self.entries
            .values()
            .find(|entry| {
                entry.record.kind == kind
                    && entry.record.module_id.as_deref() == Some(module_id)
                    && entry.record.resource_id.as_deref() == resource_id
                    && entry.is_live()
            })
            .map(Entry::read)
    }

    /// The most recently finished job of this kind for this module and resource, if still kept.
    pub(crate) fn last_finished(
        &self,
        kind: JobKind,
        module_id: &str,
        resource_id: Option<&str>,
    ) -> Option<JobRecord> {
        self.finished
            .iter()
            .rev()
            .filter_map(|id| self.entries.get(id))
            .find(|entry| {
                entry.record.kind == kind
                    && entry.record.module_id.as_deref() == Some(module_id)
                    && entry.record.resource_id.as_deref() == resource_id
            })
            .map(Entry::read)
    }

    /// Live jobs that run under this grant.
    pub(crate) fn depending_on(&self, grant_id: &str) -> Vec<JobId> {
        let mut ids: Vec<JobId> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.is_live() && entry.grants.iter().any(|grant| grant == grant_id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// How many lane threads have been started.
    #[cfg(test)]
    pub(crate) fn lanes_started(&self) -> usize {
        self.lanes
            .iter()
            .filter(|lane| lane.thread.is_some())
            .count()
    }

    /// Ask every live job to stop, including those on the owner's own workers, without waiting for
    /// any of them.
    pub(crate) fn cancel_live(&self) {
        for entry in self.entries.values() {
            if entry.is_live() {
                entry.control.cancel("the editor is closing");
            }
        }
    }

    /// Stop everything: ask every live job to stop ([`Self::cancel_live`]), drop the lanes'
    /// waiting jobs, close the lanes and wait for their threads, which finish at their job's next
    /// checkpoint.
    pub(crate) fn shutdown(&mut self) {
        self.cancel_live();
        for lane in &mut self.lanes {
            lane.waiting.clear();
            lane.sender = None;
        }
        for lane in &mut self.lanes {
            if let Some(thread) = lane.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// One lane: block for the next job, run it unless it was cancelled on the way, and post its
/// result. A panicking job fails with `internal` instead of taking the lane down.
fn lane_worker(receiver: Receiver<Dispatch>, deliver: Deliver) {
    while let Ok(Dispatch {
        job_id,
        control,
        work,
    }) = receiver.recv()
    {
        let result = if control.is_cancelled() {
            Err(control.cancelled_error())
        } else {
            panic::catch_unwind(AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err(Error::internal("the job stopped unexpectedly")))
        };
        deliver(job_id, result);
    }
}

#[cfg(test)]
#[path = "jobs_usage_tests.rs"]
mod usage_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        sync::mpsc::{Receiver, channel},
        time::Duration,
    };

    /// One finished job as a lane delivers it.
    type Completion = (JobId, Result<Value, Error>);

    /// A job table whose completions arrive on a channel the test reads, as the owner's would, and
    /// whose board keeps work of any duration as recent, so a test can read a job's activity right
    /// after it finishes.
    fn jobs() -> (Jobs, Receiver<Completion>) {
        let (sender, receiver) = channel();
        let sender = Mutex::new(sender);
        let deliver: Deliver = Arc::new(move |job_id, result| {
            let _ = sender.lock().unwrap().send((job_id, result));
        });
        (
            Jobs::new(
                deliver,
                ActivityBoard::with_recent_threshold(Duration::ZERO),
            ),
            receiver,
        )
    }

    fn job(kind: JobKind) -> NewJob {
        NewJob {
            job_id: JobId::new(),
            kind,
            module_id: Some("test.module".into()),
            resource_id: None,
            asset_id: None,
            origin: Some(Origin::new("task.test", "request")),
            grants: vec!["grant-a".into()],
            activity: None,
        }
    }

    /// Work that waits until the test opens its gate, checking its control as it waits.
    fn gated(control: &Arc<JobControl>) -> (Work, SyncSender<()>) {
        let (open, gate) = sync_channel::<()>(1);
        let control = control.clone();
        let work: Work = Box::new(move || {
            loop {
                control.checkpoint()?;
                if gate.recv_timeout(Duration::from_millis(5)).is_ok() {
                    return Ok(json!({"done": true}));
                }
            }
        });
        (work, open)
    }

    fn receive(receiver: &Receiver<Completion>) -> Completion {
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("a completion arrived")
    }

    #[test]
    fn a_lane_runs_one_job_holds_four_and_refuses_the_sixth() {
        let (mut jobs, completions) = jobs();
        assert_eq!(jobs.lanes_started(), 0, "nothing is spawned before a job");
        let control = JobControl::new();
        let (work, open) = gated(&control);
        let first = jobs.submit(job(JobKind::Task), control, work).unwrap();
        assert_eq!(first.status, JobStatus::Running);
        assert_eq!(jobs.lanes_started(), 1, "only the module lane started");
        let mut waiting = Vec::new();
        // Every gate stays open for writing until the end, so a waiting job blocks when it runs.
        let mut gates = Vec::new();
        for _ in 0..LANE_QUEUE {
            let control = JobControl::new();
            let (work, gate) = gated(&control);
            gates.push(gate);
            let record = jobs.submit(job(JobKind::Task), control, work).unwrap();
            assert_eq!(record.status, JobStatus::Queued);
            waiting.push(record.job_id);
        }
        let control = JobControl::new();
        let (work, _refused) = gated(&control);
        let error = jobs.submit(job(JobKind::Task), control, work).unwrap_err();
        assert_eq!(error.kind, ErrorKind::ResourceLimit);
        assert_eq!(error.detail, "the module lane is full");
        // The transfer lane is separate and still empty.
        let control = JobControl::new();
        let (work, open_transfer) = gated(&control);
        let transfer = jobs.submit(job(JobKind::Install), control, work).unwrap();
        assert_eq!(transfer.status, JobStatus::Running);
        // Cancelling a waiting job removes it; the lane has room again.
        let Some(Cancelled::Removed(record)) = jobs.cancel(&waiting[0], "cancelled by test") else {
            panic!("a waiting job is removed");
        };
        assert_eq!(record.status, JobStatus::Cancelled);
        assert_eq!(record.error.unwrap().message, "cancelled by test");
        open.send(()).unwrap();
        let (id, result) = receive(&completions);
        assert_eq!(id, first.job_id);
        let finished = jobs.complete(&id, result).unwrap();
        assert_eq!(finished.record.status, JobStatus::Ready);
        assert_eq!(finished.record.result, Some(json!({"done": true})));
        assert_eq!(
            jobs.read(&waiting[1]).unwrap().status,
            JobStatus::Running,
            "the next waiting job started"
        );
        open_transfer.send(()).unwrap();
        let (id, result) = receive(&completions);
        assert_eq!(id, transfer.job_id);
        assert!(jobs.complete(&id, result).is_some());
        jobs.shutdown();
        let (id, result) = receive(&completions);
        assert_eq!(id, waiting[1]);
        assert_eq!(result.unwrap_err().detail, "the editor is closing");
    }

    #[test]
    fn a_running_cancel_stops_at_the_next_checkpoint_with_its_reason() {
        let (mut jobs, completions) = jobs();
        let control = JobControl::new();
        let (work, _gate) = gated(&control);
        let running = jobs
            .submit(job(JobKind::Install), control.clone(), work)
            .unwrap();
        control.set_progress(Some(1.5), "halfway");
        let read = jobs.read(&running.job_id).unwrap();
        assert_eq!(read.progress.fraction, Some(1.0), "a fraction is clamped");
        assert_eq!(read.progress.message.as_deref(), Some("halfway"));
        assert_eq!(jobs.depending_on("grant-a"), vec![running.job_id.clone()]);
        let Some(Cancelled::Requested(_)) = jobs.cancel(&running.job_id, PERMISSION_REVOKED) else {
            panic!("a running job is asked to stop");
        };
        let (id, result) = receive(&completions);
        let finished = jobs.complete(&id, result).unwrap();
        assert_eq!(finished.record.status, JobStatus::Cancelled);
        let error = finished.record.error.unwrap();
        assert_eq!(error.code, "cancelled");
        assert_eq!(error.message, PERMISSION_REVOKED);
        assert!(jobs.depending_on("grant-a").is_empty());
        let Some(Cancelled::Finished(record)) = jobs.cancel(&running.job_id, "again") else {
            panic!("a finished job is left alone");
        };
        assert_eq!(record.status, JobStatus::Cancelled);
        jobs.shutdown();
    }

    /// A capability job publishes to the activity board the moment its lane picks it up, reports
    /// progress through it and ends it on arrival — the same board `activity.list` and
    /// `source.prepare`/`analysis.request` publish to, and the only place its progress lives.
    #[test]
    fn a_capability_jobs_progress_and_activity_are_on_the_board() {
        let (mut jobs, completions) = jobs();
        let control = JobControl::new();
        let (work, open) = gated(&control);
        let running = jobs
            .submit(job(JobKind::Install), control.clone(), work)
            .unwrap();
        let snapshot = jobs.board().snapshot();
        assert_eq!(
            snapshot.active.len(),
            1,
            "the job is on the board as soon as it runs"
        );
        let entry = &snapshot.active[0].entry;
        assert_eq!(entry.kind, "module.resource.install");
        assert_eq!(entry.job_id.as_deref(), Some(running.job_id.as_str()));
        assert_eq!(entry.detail.as_deref(), Some("test.module"));
        assert!(entry.progress.is_none(), "nothing reported yet");

        control.set_progress(Some(0.5), "halfway");
        let midway = jobs.board().snapshot();
        assert_eq!(
            midway.active[0].entry.progress,
            Some(JobProgress {
                fraction: Some(0.5),
                message: Some("halfway".into())
            }),
            "the board carries the same progress `job.read` answers with"
        );
        assert_eq!(
            jobs.read(&running.job_id).unwrap().progress,
            midway.active[0].entry.progress.clone().unwrap(),
            "job.read reads the board's own progress, not a separate copy"
        );

        open.send(()).unwrap();
        let (id, result) = receive(&completions);
        let finished = jobs.complete(&id, result).unwrap();
        assert_eq!(finished.record.status, JobStatus::Ready);
        let after = jobs.board().snapshot();
        assert!(after.active.is_empty(), "the activity ended with the job");
        assert_eq!(after.recent[0].outcome, Outcome::Completed);
        assert_eq!(
            after.recent[0].entry.job_id.as_deref(),
            Some(running.job_id.as_str())
        );
        jobs.shutdown();
    }

    /// An export job runs on its own lane, publishes the activity it was given with its phase,
    /// and its cancel reaches the render token the job renders under.
    #[test]
    fn an_export_job_publishes_its_own_activity_and_cancels_its_render() {
        let (mut jobs, completions) = jobs();
        let control = JobControl::new();
        let (work, _gate) = gated(&control);
        let asset = crate::AssetId::new();
        let running = jobs
            .submit(
                NewJob {
                    job_id: JobId::new(),
                    kind: JobKind::Export,
                    module_id: None,
                    resource_id: None,
                    asset_id: Some(asset.clone()),
                    origin: Some(Origin::new("export.write", "request")),
                    grants: Vec::new(),
                    activity: Some(ActivitySpec {
                        kind: "export",
                        label: "Exporting JPEG",
                        detail: Some("photo-edited.jpg".into()),
                        asset_id: Some(asset.clone()),
                        job_id: None,
                    }),
                },
                control.clone(),
                work,
            )
            .unwrap();
        assert_eq!(running.status, JobStatus::Running);
        assert_eq!(jobs.lanes_started(), 1, "only the export lane started");
        control.set_phase("encoding");
        let snapshot = jobs.board().snapshot();
        let entry = &snapshot.active[0].entry;
        assert_eq!(
            (entry.kind.as_ref(), entry.label.as_ref()),
            ("export", "Exporting JPEG")
        );
        assert_eq!(entry.detail.as_deref(), Some("photo-edited.jpg"));
        assert_eq!(entry.asset_id.as_ref(), Some(&asset));
        assert_eq!(entry.job_id.as_deref(), Some(running.job_id.as_str()));
        assert_eq!(entry.phase.as_deref(), Some("encoding"));
        assert!(!control.render_cancel().is_cancelled());
        jobs.cancel(&running.job_id, "stop");
        assert!(control.render_cancel().is_cancelled());
        let (id, result) = receive(&completions);
        let finished = jobs.complete(&id, result).unwrap();
        assert_eq!(finished.record.status, JobStatus::Cancelled);
        assert_eq!(finished.record.kind, JobKind::Export);
        jobs.shutdown();
    }

    #[test]
    fn a_panicking_job_fails_and_the_lane_keeps_running_and_records_are_bounded() {
        let (mut jobs, completions) = jobs();
        let panicking = jobs
            .submit(
                job(JobKind::Task),
                JobControl::new(),
                Box::new(|| panic!("module bug")),
            )
            .unwrap();
        let (id, result) = receive(&completions);
        assert_eq!(id, panicking.job_id);
        let finished = jobs.complete(&id, result).unwrap();
        assert_eq!(finished.record.status, JobStatus::Failed);
        assert_eq!(finished.record.error.unwrap().code, "internal");
        for index in 0..FINISHED_RECORDS + 3 {
            jobs.submit(
                job(JobKind::Task),
                JobControl::new(),
                Box::new(move || Ok(json!({"index": index}))),
            )
            .unwrap();
            let (id, result) = receive(&completions);
            jobs.complete(&id, result).unwrap();
        }
        assert!(jobs.read(&panicking.job_id).is_none(), "the oldest is gone");
        assert_eq!(jobs.of_module("test.module").len(), FINISHED_RECORDS);
        assert_eq!(
            jobs.of_module("test.module").last().unwrap().result,
            Some(json!({"index": FINISHED_RECORDS + 2}))
        );
        jobs.shutdown();
    }

    /// An analysis identity that differs from others by its output width.
    fn identity(width: u32) -> AnalysisIdentity {
        AnalysisIdentity {
            asset_id: AssetId::new(),
            source_fingerprint: "sha256:test".into(),
            entry_id: crate::EntryId::new(),
            snapshot_id: crate::SnapshotId::new(),
            recipe_hash: "0".repeat(64),
            draft: None,
            width,
            height: 1,
            domain: crate::analysis::AnalysisDomain,
        }
    }

    fn report() -> Output {
        Output::Report(Box::new(
            crate::analysis::reduce(&[0, 0, 0, 255], 1, 1, &crate::Cancel::never()).unwrap(),
        ))
    }

    /// Open a shared analysis job for `client`, as the owner does before handing it to its worker.
    fn open(jobs: &mut Jobs, key: &JoinKey, client: ClientId) -> JobId {
        let job_id = JobId::new();
        jobs.open(Opened {
            job_id: job_id.clone(),
            kind: JobKind::Analysis,
            client: Some(client),
            key: Some(key.clone()),
            asset_id: None,
            control: JobControl::new(),
        });
        job_id
    }

    /// Two requests for one key share one job, a release leaves the caller's interest only, and
    /// the last release stops the work: its key no longer joins, and whatever its worker reports
    /// afterwards, the job ends `cancelled` with no result. Every requester still reads that
    /// outcome; nobody else can, and the key gets fresh work.
    #[test]
    fn a_shared_job_is_joined_by_key_and_only_its_last_release_stops_it() {
        let (mut jobs, _) = jobs();
        let key = JoinKey::Analysis(Box::new(identity(4)));
        let one = ClientId::testing(1);
        let two = ClientId::testing(2);
        let job = open(&mut jobs, &key, one);
        assert_eq!(
            jobs.join(&key, two),
            Some(job.clone()),
            "the same key joins"
        );
        assert!(jobs.wanted_by(&job, two));
        assert_eq!(jobs.release(&job, one).unwrap(), Release::Kept);
        assert!(jobs.wanted(&job), "the other client still wants it");
        assert_eq!(
            jobs.release(&job, one).unwrap(),
            Release::Kept,
            "a repeat changes nothing"
        );
        assert_eq!(jobs.release(&job, two).unwrap(), Release::Stopped);
        assert_eq!(
            jobs.read(&job).unwrap().status,
            JobStatus::Queued,
            "live until its worker reports"
        );
        assert_eq!(jobs.join(&key, one), None, "a stopped job is not joined");
        let finished = jobs.finish(&job, Ok(report())).unwrap();
        assert_eq!(finished.record.status, JobStatus::Cancelled);
        assert!(
            finished.record.result.is_none(),
            "an abandoned result is discarded"
        );
        assert_eq!(finished.record.error.unwrap().message, CANCELLED);
        for client in [one, two] {
            assert_eq!(
                jobs.read_for(&job, client).unwrap().status,
                JobStatus::Cancelled
            );
        }
        assert_eq!(
            jobs.read_for(&job, ClientId::testing(3)).unwrap_err().kind,
            ErrorKind::Validation
        );
        assert_eq!(
            jobs.release(&job, ClientId::testing(3)).unwrap_err().kind,
            ErrorKind::Validation
        );
        assert_ne!(open(&mut jobs, &key, one), job, "the key gets fresh work");
    }

    /// A ready analysis keeps answering its key, so a later request is a cache hit that joins it
    /// without reviving any interest in work; a superseded one stops answering at once, and its
    /// worker's late outcome is ignored.
    #[test]
    fn a_ready_report_answers_its_key_and_a_superseded_job_does_not() {
        let (mut jobs, _) = jobs();
        let one = ClientId::testing(1);
        let ready = JoinKey::Analysis(Box::new(identity(1)));
        let job = open(&mut jobs, &ready, one);
        jobs.start(&job);
        assert_eq!(jobs.read(&job).unwrap().status, JobStatus::Running);
        jobs.finish(&job, Ok(report())).unwrap();
        let record = jobs.read(&job).unwrap();
        assert_eq!(record.status, JobStatus::Ready);
        assert!(
            record.result.unwrap()["r"].is_array(),
            "the report is the result"
        );
        let two = ClientId::testing(2);
        assert_eq!(jobs.join(&ready, two), Some(job.clone()));
        assert!(!jobs.wanted(&job), "joining a finished job wants no work");
        assert_eq!(jobs.read_for(&job, two).unwrap().status, JobStatus::Ready);

        let replaced = JoinKey::Analysis(Box::new(identity(2)));
        let pending = open(&mut jobs, &replaced, one);
        assert_eq!(
            jobs.supersede(&pending).unwrap().status,
            JobStatus::Superseded
        );
        assert_eq!(
            jobs.join(&replaced, one),
            None,
            "superseded work is requested afresh"
        );
        assert!(
            jobs.finish(&pending, Ok(report())).is_none(),
            "a late outcome is ignored"
        );
    }

    /// A gone client leaves every shared job it wanted and owns nothing any more; the jobs that
    /// lost their last client are the ones returned for the owner to stop. A lane job belongs to
    /// no client, so a disconnect never touches it.
    #[test]
    fn a_disconnect_leaves_every_shared_job_and_never_touches_a_lane_job() {
        let (mut jobs, completions) = jobs();
        let one = ClientId::testing(1);
        let two = ClientId::testing(2);
        let alone = open(&mut jobs, &JoinKey::Analysis(Box::new(identity(1))), one);
        let shared_key = JoinKey::Analysis(Box::new(identity(2)));
        let shared = open(&mut jobs, &shared_key, one);
        jobs.join(&shared_key, two);
        let control = JobControl::new();
        let (work, open_lane) = gated(&control);
        let export = jobs
            .submit(
                NewJob {
                    module_id: None,
                    ..job(JobKind::Export)
                },
                control.clone(),
                work,
            )
            .unwrap();
        assert_eq!(
            jobs.disconnect(one),
            vec![(alone.clone(), JobKind::Analysis)],
            "only the job nobody else wants is stopped"
        );
        assert_eq!(
            jobs.read_for(&alone, one).unwrap_err().kind,
            ErrorKind::Validation,
            "a gone client owns nothing"
        );
        assert!(jobs.wanted_by(&shared, two));
        assert_eq!(
            jobs.read_for(&shared, two).unwrap().ownership,
            JobOwnership::Clients,
            "each record says who it belongs to"
        );
        assert!(!control.is_cancelled(), "the export runs on");
        let record = jobs.read_for(&export.job_id, one).unwrap();
        assert_eq!(
            (record.status, record.ownership),
            (JobStatus::Running, JobOwnership::Catalog),
            "any client reads a lane job"
        );
        open_lane.send(()).unwrap();
        let (id, result) = receive(&completions);
        assert_eq!(
            jobs.complete(&id, result).unwrap().record.status,
            JobStatus::Ready
        );
        jobs.shutdown();
    }

    /// A catalog job belongs to no client: any client reads it, a disconnect leaves it, and
    /// a cancel stops it for everyone, at once while it waits and at its next checkpoint while its
    /// lane runs it. Its outcome is recorded like any other job's.
    #[test]
    fn a_catalog_job_is_read_and_cancelled_by_any_client() {
        let (mut jobs, _) = jobs();
        let one = ClientId::testing(1);
        let two = ClientId::testing(2);
        let open = |jobs: &mut Jobs| {
            let job_id = JobId::new();
            let control = JobControl::new();
            jobs.open_catalog(CatalogOpened {
                job_id: job_id.clone(),
                kind: JobKind::PreviewExtract,
                asset_id: None,
                origin: Some(Origin::new("preview.read", "request")),
                control: control.clone(),
            });
            (job_id, control)
        };

        let (waiting, waiting_control) = open(&mut jobs);
        let record = jobs.read_for(&waiting, two).unwrap();
        assert_eq!(record.status, JobStatus::Queued);
        assert_eq!(record.kind, JobKind::PreviewExtract);
        assert_eq!(record.request_id.as_deref(), Some("request"));
        assert!(jobs.disconnect(one).is_empty(), "a disconnect leaves it");
        let Some(Cancelled::Removed(record)) = jobs.cancel(&waiting, "stopped by a client") else {
            panic!("a waiting catalog job is removed at once");
        };
        assert_eq!(record.status, JobStatus::Cancelled);
        assert!(waiting_control.is_cancelled());

        let (running, running_control) = open(&mut jobs);
        jobs.start(&running);
        assert_eq!(
            jobs.read_for(&running, one).unwrap().status,
            JobStatus::Running
        );
        assert!(matches!(
            jobs.cancel(&running, "stopped by a client"),
            Some(Cancelled::Requested(_))
        ));
        let error = running_control.checkpoint().unwrap_err();
        let finished = jobs.finish(&running, Err(error)).unwrap();
        assert_eq!(finished.record.status, JobStatus::Cancelled);
        assert_eq!(
            finished.record.error.unwrap().message,
            "stopped by a client"
        );

        let (ready, _) = open(&mut jobs);
        jobs.start(&ready);
        let finished = jobs
            .finish(&ready, Ok(Output::Value(json!({"done": true}))))
            .unwrap();
        assert_eq!(finished.record.status, JobStatus::Ready);
        assert_eq!(
            jobs.read_for(&ready, two).unwrap().result,
            Some(json!({"done": true}))
        );
        jobs.shutdown();
    }

    /// A catalog job shared by interest belongs to the clients that asked for it, as a source job
    /// does: a later request joins it by its id, only its requesters read it, a release leaves the
    /// caller's interest alone and the last one stops it — its control is cancelled, and whatever
    /// its lane reports afterwards it ends `cancelled` — while every requester still reads the
    /// outcome. A disconnect releases as a cancel does. A catalog job not shared this way is never
    /// joined, and one opened for nobody is read by nobody until a request joins it.
    #[test]
    fn a_shared_catalog_job_is_joined_by_id_and_only_its_last_release_stops_it() {
        let (mut jobs, _) = jobs();
        let one = ClientId::testing(1);
        let two = ClientId::testing(2);
        let three = ClientId::testing(3);
        let open = |jobs: &mut Jobs, client: Option<ClientId>| {
            let job_id = JobId::new();
            let control = JobControl::new();
            jobs.open_catalog_shared(
                CatalogOpened {
                    job_id: job_id.clone(),
                    kind: JobKind::PreviewExtract,
                    asset_id: None,
                    origin: Some(Origin::new("preview.read", "request")),
                    control: control.clone(),
                },
                client,
            );
            (job_id, control)
        };
        let status = |jobs: &Jobs, job: &JobId, client: ClientId| {
            jobs.read_for(job, client).map(|record| record.status)
        };

        let (job, control) = open(&mut jobs, Some(one));
        assert!(jobs.shared(&job));
        assert!(jobs.join_catalog(&job, two), "a later request joins by id");
        jobs.start(&job);
        assert_eq!(status(&jobs, &job, two).unwrap(), JobStatus::Running);
        assert_eq!(
            status(&jobs, &job, three).unwrap_err().kind,
            ErrorKind::Validation,
            "only its requesters read it"
        );
        assert_eq!(jobs.release(&job, one).unwrap(), Release::Kept);
        assert!(!control.is_cancelled(), "the other client still wants it");
        assert!(jobs.wanted_by(&job, two) && !jobs.wanted_by(&job, one));
        assert_eq!(
            status(&jobs, &job, one).unwrap(),
            JobStatus::Running,
            "the released client still reads it"
        );
        assert_eq!(
            jobs.release(&job, one).unwrap(),
            Release::Kept,
            "a repeat changes nothing"
        );
        assert_eq!(jobs.release(&job, two).unwrap(), Release::Stopped);
        assert!(control.is_cancelled(), "the last release stops it");
        let finished = jobs
            .finish(&job, Ok(Output::Value(json!({"done": true}))))
            .unwrap();
        assert_eq!(finished.record.status, JobStatus::Cancelled);
        assert!(finished.record.result.is_none(), "its result is discarded");
        assert_eq!(finished.record.error.unwrap().message, CANCELLED);
        for client in [one, two] {
            assert_eq!(status(&jobs, &job, client).unwrap(), JobStatus::Cancelled);
        }
        assert!(jobs.join_catalog(&job, three), "a finished job answers");
        assert!(!jobs.wanted(&job), "and no one wants its work");

        // A disconnect leaves the client's interest; a job it alone wanted stops.
        let (kept, kept_control) = open(&mut jobs, Some(one));
        assert!(jobs.join_catalog(&kept, two));
        let (alone, alone_control) = open(&mut jobs, Some(one));
        assert_eq!(
            jobs.disconnect(one),
            vec![(alone.clone(), JobKind::PreviewExtract)]
        );
        assert!(alone_control.is_cancelled() && !kept_control.is_cancelled());
        assert!(jobs.wanted_by(&kept, two));
        assert_eq!(
            status(&jobs, &kept, one).unwrap_err().kind,
            ErrorKind::Validation,
            "a gone client owns nothing"
        );

        // Work nobody requested is read by nobody until a request joins it.
        let (unrequested, _) = open(&mut jobs, None);
        assert!(status(&jobs, &unrequested, two).is_err());
        assert!(jobs.join_catalog(&unrequested, two));
        assert_eq!(status(&jobs, &unrequested, two).unwrap(), JobStatus::Queued);

        // A catalog job that belongs to no client is not shared and never joined.
        let lane = JobId::new();
        jobs.open_catalog(CatalogOpened {
            job_id: lane.clone(),
            kind: JobKind::PreviewExtract,
            asset_id: None,
            origin: None,
            control: JobControl::new(),
        });
        assert!(!jobs.shared(&lane));
        assert!(!jobs.join_catalog(&lane, one));
        assert!(!jobs.join_catalog(&JobId::new(), one), "nor an unknown one");
        assert_eq!(status(&jobs, &lane, three).unwrap(), JobStatus::Queued);
        jobs.shutdown();
    }

    /// The catalog family keeps its finished records per kind: a flood of short preview reads
    /// never pushes out another catalog kind's record its client has still to read.
    #[test]
    fn each_catalog_kind_keeps_its_own_finished_records() {
        let (mut jobs, _) = jobs();
        let finished = |jobs: &mut Jobs, kind: JobKind| {
            let job_id = JobId::new();
            jobs.open_catalog(CatalogOpened {
                job_id: job_id.clone(),
                kind,
                asset_id: None,
                origin: None,
                control: JobControl::new(),
            });
            jobs.start(&job_id);
            jobs.finish(&job_id, Ok(Output::Value(json!({}))));
            job_id
        };
        let refresh = finished(&mut jobs, JobKind::IndexRefresh);
        let reads: Vec<JobId> = (0..FINISHED_RECORDS + 5)
            .map(|_| finished(&mut jobs, JobKind::PreviewExtract))
            .collect();
        let one = ClientId::testing(1);
        assert_eq!(
            jobs.read_for(&refresh, one).unwrap().status,
            JobStatus::Ready,
            "another kind's record is kept"
        );
        assert!(
            jobs.read_for(&reads[0], one).is_err(),
            "the oldest read is forgotten"
        );
        assert!(jobs.read_for(&reads[5], one).is_ok());
        assert_eq!(
            reads
                .iter()
                .filter(|id| jobs.read_for(id, one).is_ok())
                .count(),
            FINISHED_RECORDS
        );
        jobs.shutdown();
    }

    /// Each family keeps its own share of finished records, and analysis at most
    /// [`MAX_READY_REPORTS`] reports, the oldest forgotten first. A live job is never forgotten.
    #[test]
    fn each_familys_finished_records_and_the_reports_stay_bounded() {
        let (mut jobs, completions) = jobs();
        let client = ClientId::testing(1);
        let live = open(&mut jobs, &JoinKey::Analysis(Box::new(identity(0))), client);
        let mut reports = Vec::new();
        for width in 1..=MAX_READY_REPORTS as u32 + 4 {
            let key = JoinKey::Analysis(Box::new(identity(width)));
            let job = open(&mut jobs, &key, client);
            jobs.finish(&job, Ok(report())).unwrap();
            reports.push((job, key));
        }
        for (job, key) in &reports[..4] {
            assert!(jobs.read(job).is_none(), "the oldest reports are forgotten");
            assert_eq!(jobs.join(key, client), None, "and stop answering their key");
        }
        assert_eq!(jobs.read(&reports[4].0).unwrap().status, JobStatus::Ready);
        for width in 100..100 + 2 * FINISHED_RECORDS as u32 {
            let job = open(
                &mut jobs,
                &JoinKey::Analysis(Box::new(identity(width))),
                client,
            );
            jobs.supersede(&job);
        }
        let analyses = jobs
            .entries
            .values()
            .filter(|entry| entry.family() == Family::Analysis && !entry.is_live())
            .count();
        assert_eq!(analyses, FINISHED_RECORDS);
        assert!(jobs.read(&live).is_some(), "a live job is never forgotten");
        // Lane jobs are families of their own, untouched by the analyses above.
        jobs.submit(
            job(JobKind::Task),
            JobControl::new(),
            Box::new(|| Ok(json!({}))),
        )
        .unwrap();
        let (id, result) = receive(&completions);
        jobs.complete(&id, result).unwrap();
        assert_eq!(jobs.of_module("test.module").len(), 1);
        jobs.shutdown();
    }
}

#[cfg(test)]
mod monitoring_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn job_changes_cover_unwatched_progress_rearm_partial_and_terminal_publication() {
        let board = ActivityBoard::new();
        let mut jobs = Jobs::new(Arc::new(|_, _| {}), board.clone());
        let client = ClientId::testing(1);
        let control = JobControl::new();
        let job = JobId::new();
        jobs.open_catalog(CatalogOpened {
            job_id: job.clone(),
            kind: JobKind::SourceFind,
            asset_id: None,
            origin: None,
            control: control.clone(),
        });
        control.begin_activity(board.begin(ActivitySpec {
            kind: "catalog.source-find",
            label: "Find",
            detail: None,
            asset_id: None,
            job_id: Some(job.to_string()),
        }));
        let queued = jobs.change_for(&job, client).unwrap();
        jobs.start(&job);
        assert!(jobs.change_for(&job, client).unwrap() > queued);
        let first = jobs.change_for(&job, client).unwrap();
        control.set_progress(Some(0.2), "found one");
        let changed = jobs.change_for(&job, client).unwrap();
        assert!(
            changed > first,
            "a change before waiter registration remains observable"
        );
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = wakes.clone();
        jobs.set_wake(Arc::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        jobs.watch_job(&job);
        control.update_partial(|value| *value = json!({"paths": ["one"]}));
        control.set_progress(Some(0.3), "found two");
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            1,
            "wakes coalesce until rearm"
        );
        assert_eq!(
            jobs.read_for(&job, client).unwrap().result,
            Some(json!({"paths": ["one"]}))
        );
        jobs.watch_job(&job);
        jobs.finish(&job, Ok(Output::Value(json!({"paths": ["one", "two"]}))));
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        assert_eq!(
            jobs.read_for(&job, client).unwrap().status,
            JobStatus::Ready
        );
        assert_eq!(
            jobs.read_for(&job, client).unwrap().result,
            Some(json!({"paths": ["one", "two"]}))
        );
        jobs.watched_jobs(std::iter::empty());
    }
}

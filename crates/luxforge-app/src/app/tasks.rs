//! The owner tasks. Every desktop request goes through [`send`], which is the same method table the
//! JSON API dispatches; there is no desktop-only mutation path. Every request made off the update
//! loop runs inside one [`owner_task`], on the runtime's blocking pool, and a source preparation is
//! waited for by blocking on the owner's answer ([`wait_source_job`]), never by sleeping and asking
//! again. Each task takes the narrowest completion path the performance rules allow; a
//! gesture's session-only draft requests — `draft.begin`, `draft.set` with its preview job,
//! `draft.reapply` and `draft.cancel` — stay synchronous calls on the update loop
//! ([`draft_set_now`]), and only its `draft.commit` is a task.
use crate::app::{
    crop::StagePlan,
    draft::GestureId,
    message::{
        Message,
        draft::DraftMessage,
        evidence::EvidenceMessage,
        history::HistoryMessage,
        mask::MaskMessage,
        modules::{Discovery, ModulesMessage, Written},
        performance::PerformanceMessage,
        pointer::PointerMessage,
        preset::PresetMessage,
        preview::PreviewMessage,
        sync::SyncMessage,
        view::ViewMessage,
    },
};
use iced::Task;
use luxforge_core::{
    ActionResult, ApiRequest, AssetId, ClientId, ClientSession, ContentPoint, Draft, DraftId,
    DraftTarget, EditorState, EntryId, ErrorKind, EventsResult, HistoryPage, HistoryRow,
    HistorySelection, JobId, Lineage, MAX_PRESET_BYTES, MappingDescriptor, Mutation,
    MutationOutcome, MutationRequest, OwnerHandle, PresetSummary, PreviewJob, PreviewRequest,
    ProxyBounds, RecipeDescription, Version,
    jobs::{JOB_CANCEL, JOB_READ},
    mask::commands::MaskListing,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub(crate) static REQUEST_NUMBER: AtomicU64 = AtomicU64::new(1);
pub(crate) const HISTORY_PAGE_SIZE: usize = 50;
const LINEAGE_LIMIT: usize = 100;
pub(crate) use crate::state::ACTOR;

/// Authoritative state read back from the owner after a change, as much of it as the change's
/// [`Scope`] could have touched. A part that is `None` was not read, and the desktop keeps what it
/// holds or brings it forward itself.
#[derive(Clone, Debug)]
pub(crate) struct Refresh {
    pub(crate) state: EditorState,
    /// Original capture metadata on open; other refreshes keep the per-photo readout.
    pub(crate) capture: Option<luxforge_core::CaptureInfo>,
    /// The newest page of history rows, read when an asset opens or changed elsewhere. `None`
    /// merges the current entry's row into the loaded page.
    pub(crate) history: Option<HistoryPage>,
    /// Read when an asset opens or changed elsewhere; a command of this desktop's names no version,
    /// and a version's own methods read the list in their own task.
    pub(crate) versions: Option<Vec<Version>>,
    /// Read unless the change was this desktop's own commit, whose entry continues the chain from
    /// the entry that was current and joins the loaded lineage on the desktop.
    pub(crate) lineage: Option<Lineage>,
    /// The displayed entry's layers as the recipe panel reads them.
    pub(crate) recipe: RecipeDescription,
    /// The current entry's layers while another entry is displayed, for what follows the current
    /// entry rather than the displayed one: a section's edited dot. `None` when `recipe` is the
    /// current entry's own.
    pub(crate) current_recipe: Option<RecipeDescription>,
    /// The same entry's masks. It is read beside the recipe and never on its own, so the panel can
    /// never show a mask list and a layer list that describe two different entries.
    pub(crate) masks: MaskListing,
    /// The Original entry, read once when an asset opens so Compare needs no search.
    pub(crate) original: Option<EntryId>,
    pub(crate) job: PreviewJob,
    pub(crate) session: ClientSession,
    /// This desktop's own request whose change the refresh read back: the event that request left
    /// in the log needs no refresh of its own when a poll reads it ([`sync_now`]). `None` when the
    /// refresh read back no change of this desktop's.
    pub(crate) request: Option<String>,
    /// The mutation envelope's identity, distinct from the transport request recorded above.
    pub(crate) mutation_request: Option<String>,
    /// What the composite action this refresh read back left out because it does not apply to
    /// the photo, as its answer listed it; empty for every other change.
    pub(crate) skipped: Vec<luxforge_core::SkippedSetting>,
    /// The outcome the command's answer named, `None` when no command of this desktop's was read
    /// back.
    pub(crate) outcome: Option<luxforge_core::MutationOutcome>,
    /// The entry this desktop's own edit collapsed, as its answer named it: its row leaves the
    /// loaded page. `None` for every other change.
    pub(crate) collapsed: Option<EntryId>,
    /// The report of each declared analysis the action this refresh read back used, by query, as
    /// its answer carried it (`analysis`): what an analysis action's tooltip shows, with no query
    /// of its own. Empty for every other change.
    pub(crate) analysis: BTreeMap<String, Value>,
    /// The catalog folder a file opened was filed under, as its Develop's report named it
    /// (`developed[].chosen_folder_id`): what becomes the Develop folder. `None` for every other
    /// refresh.
    pub(crate) folder: Option<luxforge_core::catalog_types::CatalogFolderId>,
}

/// What a refresh reads back, by what the change before it could have touched. Every scope reads
/// `asset.state`, the session, the displayed entry's recipe rows and masks, and one preview job;
/// the rest is read only where the change could have moved it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// An asset opened: the newest history page, its versions and lineage, and the Original's id,
    /// which is read here once for the asset and never again.
    Open,
    /// Another client changed the asset, or a gap in the event log could have hidden any change:
    /// everything an open reads but the Original, which never changes.
    Elsewhere,
    /// This desktop's own commit, answered at this revision. Its entry merges into the loaded page
    /// and joins the loaded lineage on the desktop, so neither is read.
    Commit(u64),
    /// This desktop's own undo, redo or restore, answered at this revision. The current entry moved
    /// along or off the chain, so the lineage is read; the page takes the merge as a commit's does.
    Navigate(u64),
}

impl Scope {
    /// The scope of a mutation from what `method` answered. Undo, redo and restore navigate, and so
    /// does an edit that collapsed an entry, whose result continues from that entry's undo parent
    /// rather than from the entry that was current; every other command that answers a revision
    /// commits. An answer without one says nothing about what it touched, so it is read as a change
    /// made elsewhere.
    pub(crate) fn after(method: &str, answer: &Value) -> Self {
        let Some(revision) = answer["revision"].as_u64() else {
            return Self::Elsewhere;
        };
        match method {
            "history.undo" | "history.redo" | "history.restore" => Self::Navigate(revision),
            _ if collapsed(answer).is_some() => Self::Navigate(revision),
            _ => Self::Commit(revision),
        }
    }

    /// The scope once `asset.state` has been read. A commit or a navigation is merged on the desktop
    /// only when the state read is the one the command left: a later revision means another change
    /// landed in between, which a merge of the current entry would miss, so it is read as one.
    fn at(self, revision: u64) -> Self {
        match self {
            Self::Commit(answered) | Self::Navigate(answered) if answered != revision => {
                Self::Elsewhere
            }
            scope => scope,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PreviewPayload {
    pub(crate) job: PreviewJob,
    pub(crate) session: ClientSession,
}

/// What one live-refresh poll found. One poll answers every kind of change: the asset's state is
/// read back when an event names the open asset at a revision the desktop does not hold, or names
/// it with no revision (a version), the preset library when a `preset.*` event arrived, and
/// `capabilities` says a capability method (`module.*` or `task.*`) was used, whose changes the
/// asset state does not show; a gap in the log, which could have hidden any of them, asks for all
/// three. An event naming another asset, or none, reads nothing back.
///
/// The poll is the only reader of the event log, so its `sequence` is the only one the desktop's
/// event cursor ever takes: the log's newest sequence as `events.since` answered it, which every
/// event the poll acted on is at or below. The sequence any other response carries counts other
/// clients' events this desktop has not read, and is never a cursor.
#[derive(Clone, Debug)]
pub(crate) struct SyncResult {
    pub(crate) sequence: u64,
    pub(crate) refresh: Option<Box<Refresh>>,
    /// The listing and the event sequence it was read at.
    pub(crate) presets: Option<(Vec<PresetSummary>, u64)>,
    pub(crate) capabilities: bool,
    /// A `flags.set` changed the person's flags, which an open Settings sheet reads again.
    pub(crate) flags: bool,
    /// A `preferences.set` changed a preference a General row shows, which the desktop reads
    /// again whether or not the sheet is open.
    pub(crate) preferences: bool,
    /// A `theme.*` method changed the theme library, which the desktop lists again whether or not
    /// the sheet is open.
    pub(crate) themes: bool,
    /// The newest library change an event named, this desktop's own or another client's,
    /// `u64::MAX` after a gap in the event log: Develop reads its folder again when it holds an
    /// older one.
    pub(crate) library: Option<u64>,
    /// A `usage.*` method changed the usage statistics consent, which an eligible desktop reads
    /// again.
    pub(crate) usage: bool,
    /// The update state may have moved: an `update.*` event, the port's own among them, or a
    /// preference or flag change, which the update policy follows. The desktop reads
    /// `update.status` again.
    pub(crate) updates: bool,
    /// A client connected, named itself or disconnected (`session.*`), which an open Agents tab
    /// reads the connected clients again for.
    pub(crate) sessions: bool,
    /// Another client changed the person's module layout (`module.layout`) or installed modules
    /// (`module.installed`), or events were missed: the desktop reads the layout again, and so
    /// does an open Settings › Modules tab.
    pub(crate) module_layout: bool,
    /// The index lane announced a change no request made (`index-watch`) — a camera or phone
    /// connected, locked, unlocked or gone, a volume mounted or taken out, a watched folder
    /// listed — or events were missed: Select reads its cards and devices again while it asks for
    /// devices.
    pub(crate) index_watch: bool,
    /// This desktop's own requests whose events the poll read and skipped, because the answer to
    /// each had already read its change back.
    pub(crate) own: Vec<String>,
    /// The photographs whose history the events moved, this desktop's own or another client's:
    /// Develop reads their large previews again.
    pub(crate) moved: MovedPhotos,
}

/// The photographs a poll's events moved to another entry: those named, or every one after a gap
/// in the event log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MovedPhotos {
    pub(crate) assets: Vec<AssetId>,
    pub(crate) all: bool,
}

#[cfg(test)]
impl SyncResult {
    /// A poll that saw an asset event and read the state back. It read events up to sequence 0,
    /// which moves no cursor; a test that needs one sets `sequence`.
    pub(crate) fn changed(refresh: Refresh) -> Self {
        Self {
            sequence: 0,
            refresh: Some(Box::new(refresh)),
            presets: None,
            capabilities: false,
            flags: false,
            preferences: false,
            themes: false,
            library: None,
            usage: false,
            updates: false,
            sessions: false,
            module_layout: false,
            index_watch: false,
            own: Vec::new(),
            moved: MovedPhotos::default(),
        }
    }
}

/// A capability method's event: it changes a module's settings, grants, resources or jobs, never an
/// asset's history.
pub(crate) fn capability_event(method: &str) -> bool {
    method.starts_with("module.") || method.starts_with("task.")
}
/// One library call of this desktop's and the listing read right after it, so the section shows
/// the library the call left behind rather than the one before it.
#[derive(Clone, Debug)]
pub(crate) struct PresetChange {
    /// What the call itself answered.
    pub(crate) result: Value,
    pub(crate) presets: Vec<PresetSummary>,
    /// The event sequence the listing was read at, which orders it against other listings.
    pub(crate) sequence: u64,
    /// The call's own request, whose event the listing already reflects.
    pub(crate) request: String,
}

/// A host method an evidence script called directly, and what it answered.
#[derive(Clone, Debug)]
pub(crate) struct HostAnswer {
    pub(crate) method: String,
    pub(crate) result: Value,
    /// The library listed after the call, when the method is one of the library's own.
    pub(crate) presets: Option<Vec<PresetSummary>>,
    pub(crate) sequence: u64,
}

/// Offer a job the display bounds the caller computed, when there are any.
///
/// The bounds are decided in `update`, on the thread that owns the window, and travel with the
/// request: a task runs off-thread and must not read the editor. `None` asks for the exact path
/// alone, which is what a zoom at or above 100% and a truncated crop-draft job take.
fn proxied(request: PreviewRequest, proxy: Option<ProxyBounds>) -> PreviewRequest {
    match proxy {
        Some(bounds) => request.proxy(bounds),
        None => request,
    }
}

/// Where a displayed entry's frame is drawn, decided in `update` when its job is asked for and
/// carried by the task that plans it, as the bounds always were: the display bounds, and the view
/// its GPU picture at rest is planned at (`docs/design/gpu-first.md`, stage 2) — the whole frame at
/// those bounds at Fit and below 100%, the visible region at 100% and above.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Drawn {
    pub(crate) proxy: Option<ProxyBounds>,
    pub(crate) gpu: super::gpu_preview::GpuAsk,
}

impl From<Option<ProxyBounds>> for Drawn {
    /// A frame at these display bounds, its GPU picture planned at them, or at none.
    fn from(proxy: Option<ProxyBounds>) -> Self {
        Self {
            proxy,
            gpu: match proxy {
                Some(_) => super::gpu_preview::GpuAsk::Fit,
                None => super::gpu_preview::GpuAsk::Off,
            },
        }
    }
}

impl Drawn {
    /// `request` offered these bounds and planned with its GPU picture at this view.
    fn request(self, request: PreviewRequest) -> Result<PreviewRequest, luxforge_core::Error> {
        let request = proxied(request, self.proxy);
        Ok(match self.gpu {
            super::gpu_preview::GpuAsk::Off => request,
            super::gpu_preview::GpuAsk::Fit => request.gpu_fit(self.proxy.ok_or_else(|| {
                luxforge_core::Error::validation("a GPU Fit preview requires display bounds")
            })?),
            super::gpu_preview::GpuAsk::Coarser(bounds) => request.gpu_fit(bounds),
            super::gpu_preview::GpuAsk::Region(rect, magnification, reduce_after) => {
                request.gpu_region_reducing(rect, magnification, reduce_after)
            }
        })
    }
}

/// A fresh request identity, so a retry of the same press is recognised and a new press is not.
fn request_id() -> String {
    format!(
        "desktop-{}-{}",
        std::process::id(),
        REQUEST_NUMBER.fetch_add(1, Ordering::Relaxed)
    )
}

/// The envelope of a change to something with a revision: an asset or a module's settings.
pub(crate) fn mutation(revision: u64) -> Mutation {
    Mutation {
        expected_revision: revision,
        request_id: request_id(),
        actor: ACTOR.into(),
    }
}

/// The envelope of every other change: the preset library, versions, an import, and module
/// permissions, resources and jobs.
pub(crate) fn request() -> MutationRequest {
    MutationRequest {
        request_id: request_id(),
        actor: ACTOR.into(),
    }
}

/// Run `work` — owner requests, and the blocking waits between them — off the update loop, on the
/// runtime's blocking pool, and hand what it returns back as one message. This is the one way the
/// desktop starts owner work.
///
/// It is the pool and not the task's own future because of how iced 0.14 runs a task:
/// `iced_winit::update` polls every new task once, synchronously, on the update loop before it
/// hands the stream to the runtime, so a future that never awaits completes in that poll and its
/// work runs on the update loop: a hover readout's `render.sample` through a spatial stack would
/// hold the window for minutes, and a RAW white-balance release for the whole redevelopment (0.5
/// to 1.6 s measured). The pool
/// costs one runtime hop per answer — a displayed frame while a redraw is in flight, measured at
/// about 8 ms on a slider release's committed frame — which is why the gesture's `draft.set` and
/// preview job do not come through here at all ([`draft_set_now`]), and why nothing else may wait
/// on the update loop ([performance rule 12](../../../../docs/engineering/performance-rules.md)).
pub(crate) fn owner_task<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    answer: impl FnOnce(T) -> Message + Send + 'static,
) -> Task<Message> {
    Task::perform(off_loop(work), answer)
}

/// [`owner_task`] before its answer becomes a message, for a task that goes on to do something
/// of its own with the answer — a native dialog — before it has one.
pub(crate) fn owner_work<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    Task::perform(off_loop(work), std::convert::identity)
}

/// `work` on the runtime's blocking pool when a runtime is current, which it is whenever iced polls
/// a task; inline otherwise, so a caller polling the future on its own still gets its answer.
pub(crate) async fn off_loop<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle.spawn_blocking(work).await {
            Ok(value) => value,
            Err(error) => match error.try_into_panic() {
                Ok(payload) => std::panic::resume_unwind(payload),
                Err(error) => panic!("an owner task was cancelled: {error}"),
            },
        },
        Err(_) => work(),
    }
}

/// An owner failure with its structured data kept: a `consent-required` or `not-ready` answer
/// needs its `data`, and a `preparation-required` one the job it names, which a plain message
/// would lose. It reads as `code: message`, which is how every other caller reports it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CallError {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) data: Option<Value>,
    pub(crate) job_id: Option<String>,
}

impl CallError {
    /// The owner already changed visible state and is reporting unconfirmed durability.
    pub(crate) fn published(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|data| data["published"] == true)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// The same fields the wire answer's error object carries, so a Rust-only entry point loses
/// nothing a JSON client would read.
impl From<luxforge_core::Error> for CallError {
    fn from(error: luxforge_core::Error) -> Self {
        Self {
            code: error.kind.code().into(),
            job_id: error.preparation_job().map(ToString::to_string),
            message: error.detail,
            data: error.data.map(|data| *data),
        }
    }
}

/// One request through the owner's method table: its answer and the event log's sequence when it
/// was answered. That sequence counts every client's events, including ones this desktop has not
/// read, so it orders answers and is never where the event sync reads from.
pub(crate) fn call(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<(Value, u64), String> {
    send(owner, client, api_request_id(), method, params).map_err(|error| error.to_string())
}

/// [`call`] with the failure's structured data kept, for a caller that acts on it.
pub(crate) fn call_detailed(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<Value, CallError> {
    send(owner, client, api_request_id(), method, params).map(|(answer, _)| answer)
}

/// One change of this desktop's own whose answer the caller reads back: its answer and the request
/// id its event carries, which the caller hands to the event sync once the read-back is on screen.
pub(crate) fn call_own(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<(Value, String), String> {
    call_own_detailed(owner, client, method, params).map_err(|error| error.to_string())
}

/// [`call_own`] with the failure's structured data kept, for a caller that tells one refusal from
/// another by its code.
pub(crate) fn call_own_detailed(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<(Value, String), CallError> {
    let id = api_request_id();
    let (answer, _) = send(owner, client, id.clone(), method, params)?;
    Ok((answer, id))
}

/// A request id no other client's is likely to repeat, so an event is recognised as this desktop's
/// own by its id alone.
fn api_request_id() -> String {
    format!(
        "ui-{}-{}",
        std::process::id(),
        REQUEST_NUMBER.fetch_add(1, Ordering::Relaxed)
    )
}

/// The one owner request every desktop call makes, blocking this thread until the owner answers.
fn send(
    owner: &OwnerHandle,
    client: ClientId,
    id: String,
    method: &str,
    params: Value,
) -> Result<(Value, u64), CallError> {
    sent(owner, client, id, method, params, true)
}

/// [`send`] for the interface thread's synchronous gesture calls, which must not wait on a pixel
/// read: one whose plan reads a pixel is answered at once with `not-ready`
/// ([`OwnerHandle::call_unparked`]).
fn send_unparked(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<(Value, u64), CallError> {
    sent(owner, client, api_request_id(), method, params, false)
}

fn sent(
    owner: &OwnerHandle,
    client: ClientId,
    id: String,
    method: &str,
    params: Value,
    parks: bool,
) -> Result<(Value, u64), CallError> {
    #[cfg(test)]
    owner_calls::record(method);
    let started = std::time::Instant::now();
    let answered = sent_now(owner, client, id, method, params, parks);
    call_latency::record(method, started.elapsed());
    answered
}

/// [`sent`] itself, untimed.
fn sent_now(
    owner: &OwnerHandle,
    client: ClientId,
    id: String,
    method: &str,
    params: Value,
    parks: bool,
) -> Result<(Value, u64), CallError> {
    let request = ApiRequest {
        id,
        method: method.into(),
        params,
        token: None,
    };
    let response = if parks {
        owner.call(client, request)?
    } else {
        owner.call_unparked(client, request)?
    };
    match response.error {
        Some(error) => Err(CallError {
            code: error.code,
            message: error.message,
            data: error.data,
            job_id: error.job_id,
        }),
        None => Ok((response.result.unwrap_or(Value::Null), response.sequence)),
    }
}

/// One preview job from the owner: a request on the owner thread like `call`, which is not a JSON
/// method, so it is counted here.
fn plan_preview(
    owner: &OwnerHandle,
    request: PreviewRequest,
) -> Result<PreviewJob, luxforge_core::Error> {
    #[cfg(test)]
    owner_calls::record("preview_job");
    owner.preview_job(request)
}

/// The owner requests this thread made, in order, so a test can count what one completion path
/// costs. Thread-local, so tests running beside each other count only their own.
#[cfg(test)]
pub(crate) mod owner_calls {
    use std::cell::RefCell;

    thread_local! {
        static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn record(method: &str) {
        CALLS.with(|calls| calls.borrow_mut().push(method.to_owned()));
    }

    /// Every request since the last take, in the order it was made.
    pub(crate) fn take() -> Vec<String> {
        CALLS.with(|calls| std::mem::take(&mut *calls.borrow_mut()))
    }
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Wait for one source job of this client's to finish and answer what it came to: its status when
/// it is ready, and its error when it failed. Each turn reads `job.read` and, while the job is
/// queued or running, blocks until the owner says it ended ([`OwnerHandle::wait_source`]), so the
/// wait costs one owner request per state the job reaches and nothing in between. Decoding and
/// hashing stay on the source worker. The caller's thread blocks: run it inside an [`owner_task`].
pub(crate) fn wait_source_job(
    owner: &OwnerHandle,
    client: ClientId,
    job_id: &str,
) -> Result<Value, CallError> {
    let job = JobId::parse(job_id)?;
    loop {
        let (status, _) = send(
            owner,
            client,
            api_request_id(),
            JOB_READ,
            json!({"job_id":job_id}),
        )?;
        match status["status"].as_str() {
            Some("ready") => return Ok(status),
            Some("failed") => {
                return Err(CallError {
                    code: status["error"]["code"]
                        .as_str()
                        .unwrap_or("internal")
                        .into(),
                    message: status["error"]["message"]
                        .as_str()
                        .unwrap_or("source preparation failed")
                        .into(),
                    data: status["error"].get("data").cloned(),
                    job_id: None,
                });
            }
            Some("queued" | "running") => owner.wait_source(client, Some(&job))?,
            _ => {
                return Err(CallError {
                    code: ErrorKind::Internal.code().into(),
                    message: format!("unexpected source job status: {status}"),
                    data: None,
                    job_id: None,
                });
            }
        }
    }
}

/// Which open the import tasks are for, and the source job the newest of them is waiting on.
///
/// A newer open supersedes an older import still being prepared: the newer task cancels the older
/// job, which ends the older task's wait at once and frees the source worker for the photograph
/// that is now wanted. Nothing wakes to check the generation; the cancel is what the older task
/// notices.
#[derive(Debug, Default)]
pub(crate) struct OpenGuard {
    generation: AtomicU64,
    /// The newest import's generation and source job, once it has one.
    job: Mutex<Option<(u64, String)>>,
}

impl OpenGuard {
    pub(crate) fn load(&self, order: Ordering) -> u64 {
        self.generation.load(order)
    }

    pub(crate) fn store(&self, generation: u64, order: Ordering) {
        self.generation.store(generation, order);
    }

    fn superseded(&self, generation: u64) -> bool {
        self.load(Ordering::Acquire) != generation
    }

    /// Name this import's job as the newest, and return the job of an older import it replaces.
    /// A job an older import shares with this one — the same file opened again — is kept.
    fn claim(&self, generation: u64, job_id: &str) -> Option<String> {
        let mut held = self
            .job
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let older = match held.as_ref() {
            Some((newer, _)) if *newer > generation => return None,
            Some((_, older)) if older != job_id => Some(older.clone()),
            _ => None,
        };
        *held = Some((generation, job_id.to_owned()));
        older
    }

    /// Whether a newer import is waiting on this same job, which the superseded one must not
    /// cancel from under it.
    fn shared_with_newer(&self, generation: u64, job_id: &str) -> bool {
        let held = self
            .job
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.as_ref()
            .is_some_and(|(newer, job)| *newer > generation && job == job_id)
    }
}

/// What a refused preview job waits for before it is asked again.
#[derive(Debug, PartialEq)]
enum PreviewWait {
    /// The source job preparing what the preview needs.
    Preparation(String),
    /// Any source job ending, which makes room on a full source queue.
    Room,
}

/// Whether a refused preview job is worth asking for again, and after what, read from the
/// refusal's kind, preparation and data and never from its message: a failure otherwise.
fn preview_wait(error: &luxforge_core::Error) -> Result<PreviewWait, String> {
    if error.kind == ErrorKind::PreparationRequired {
        return error
            .preparation_job()
            .map(|job| PreviewWait::Preparation(job.to_string()))
            .ok_or_else(|| error.to_string());
    }
    if error.retries_after_source_job() {
        return Ok(PreviewWait::Room);
    }
    Err(error.to_string())
}

/// One preview job, waiting for the source preparation it needs first, or for room on the source
/// worker when its queue is full. Both waits block on the owner's answer ([`OwnerHandle::
/// wait_source`]) and never on a timer. Whether the job is still wanted is not asked here: the
/// desktop decides that when the answer arrives, from the session generation and the asset
/// revision the answer carries beside the job ([`super::Editor`]'s `superseded`), and the preview
/// queue's own generation keeps an older frame from following a newer one on screen.
pub(crate) fn ready_preview_job(
    owner: &OwnerHandle,
    request: PreviewRequest,
) -> Result<PreviewJob, String> {
    let client = request.client;
    loop {
        let error = match plan_preview(owner, request.clone()) {
            Ok(job) => return Ok(job),
            Err(error) => error,
        };
        match preview_wait(&error)? {
            PreviewWait::Preparation(job) => {
                wait_source_job(owner, client, &job).map_err(|error| error.to_string())?;
            }
            // Room is made by a source job ending, and the owner answers the wait when one does:
            // at once when none is queued or running, so this never spins.
            PreviewWait::Room => owner
                .wait_source(client, None)
                .map_err(|error| error.to_string())?,
        }
    }
}

/// Read authoritative state back after a change or an external event, as much of it as `scope`
/// says the change could have touched.
pub(crate) fn refresh(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    scope: Scope,
    drawn: impl Into<Drawn>,
) -> Result<Refresh, String> {
    let drawn = drawn.into();
    let fetch = |method: &str, params: Value| -> Result<Value, String> {
        call(owner, client, method, params).map(|(value, _)| value)
    };
    let state: EditorState = parse(fetch("asset.state", json!({"asset_id":asset_id}))?)?;
    let scope = scope.at(state.revision);
    let whole = matches!(scope, Scope::Open | Scope::Elsewhere);
    let history = if whole {
        Some(parse::<HistoryPage>(fetch(
            "history.list",
            json!({"asset_id":asset_id,"before_sequence":null,"limit":HISTORY_PAGE_SIZE}),
        )?)?)
    } else {
        None
    };
    let versions = if whole {
        Some(parse::<Vec<Version>>(
            fetch("version.list", json!({"asset_id":asset_id}))?["versions"].take(),
        )?)
    } else {
        None
    };
    let lineage = if matches!(scope, Scope::Commit(_)) {
        None
    } else {
        Some(parse::<Lineage>(fetch(
            "history.lineage",
            json!({"asset_id":asset_id,"limit":LINEAGE_LIMIT}),
        )?)?)
    };
    let session: ClientSession = parse(fetch("session.state", json!({}))?)?;
    // The entry the screen will show, named rather than left to the owner, so the recipe rows, the
    // masks and the preview job all describe the entry this state names even if another client
    // commits while they are read. That commit's own event brings its state and frame.
    let selection = session.preview.selection(&state.asset.id);
    let displayed = match &selection {
        HistorySelection::Current => state.current_entry.id.clone(),
        HistorySelection::Entry(entry_id) => entry_id.clone(),
    };
    // The recipe rows of the entry that will be displayed: O(layers) payload reads, no render.
    let recipe: RecipeDescription = parse(fetch(
        "recipe.describe",
        json!({"asset_id":asset_id,"entry_id":displayed}),
    )?)?;
    // A historical preview leaves the current entry's rows unread, and a section's dot follows the
    // current entry, so they are read too: one more O(layers) payload read, only while previewing.
    let current_recipe = match &selection {
        HistorySelection::Entry(_) => Some(parse::<RecipeDescription>(fetch(
            "recipe.describe",
            json!({"asset_id":asset_id,"entry_id":state.current_entry.id}),
        )?)?),
        HistorySelection::Current => None,
    };
    // The masks of that same entry. `recipe.describe` names each layer's mask and `mask.list` names
    // each mask's layers, so reading both together is what lets the panel show the relation from
    // either side without a second round trip.
    let masks: MaskListing = parse(fetch(
        "mask.list",
        mask_list_params(&asset_id, &Some(displayed.clone())),
    )?)?;
    // The Original entry is sequence 0: the last row of a page that reaches it, or else the one row
    // before sequence 1. Read once, when the asset opens.
    let original = match (scope, &history) {
        (Scope::Open, Some(page)) => match page.entries.last().filter(|row| row.sequence == 0) {
            Some(row) => Some(row.id.clone()),
            None => parse::<HistoryPage>(fetch(
                "history.list",
                json!({"asset_id":asset_id,"before_sequence":1,"limit":1}),
            )?)?
            .entries
            .first()
            .map(|row| row.id.clone()),
        },
        _ => None,
    };
    // Every preview of the displayed target is reduced by the same worker that rendered it, so
    // the histogram needs no second render and an `analysis.request` for this identity is a
    // cache hit. A truncated crop-draft job is the one exception; the core refuses to analyse
    // it, because its identity describes the whole stack rather than the prefix it renders.
    // The committed stack's job carries its picture at rest on the GPU and the plans its gestures
    // are likely to draw, which the surface compiles before a drag begins
    // ([`super::gpu_preview`]).
    let job = ready_preview_job(
        owner,
        drawn
            .request(
                PreviewRequest::new(client, asset_id.clone())
                    .entry(Some(displayed))
                    .analyse(),
            )
            .map_err(|error| error.to_string())?,
    )?;
    let capture = if matches!(scope, Scope::Open) {
        parse::<Option<luxforge_core::CaptureInfo>>(
            fetch("source.inspect", json!({"asset_id":asset_id}))?["capture"].take(),
        )?
    } else {
        None
    };
    Ok(Refresh {
        folder: None,
        state,
        capture,
        history,
        versions,
        lineage,
        recipe,
        current_recipe,
        masks,
        original,
        job,
        session,
        request: None,
        mutation_request: None,
        skipped: Vec::new(),
        outcome: None,
        collapsed: None,
        analysis: BTreeMap::new(),
    })
}

/// The entry an edit's answer says auto-collapse hid, if any.
fn collapsed(answer: &Value) -> Option<EntryId> {
    serde_json::from_value(answer.get("collapsed_entry_id")?.clone()).ok()
}

/// Discovery runs once: the controls on screen are whatever the registered modules declare, and
/// where they are drawn is the person's layout, read with them.
pub(crate) fn modules_task(owner: OwnerHandle, client: ClientId) -> Task<Message> {
    owner_task(
        move || {
            let (mut listed, _) = call(&owner, client, "module.list", json!({}))?;
            let modules = parse(listed["modules"].take())?;
            let (layout, _) = call(&owner, client, "module.layout.read", json!({}))?;
            // Which external modules did not load, for their bands and the stale-preview notice:
            // a launch's registry is fixed, so this is read once. Its failure costs only those
            // words, never discovery.
            let packages = call(&owner, client, "module.package.list", json!({}))
                .ok()
                .and_then(|(packages, _)| {
                    crate::state::external_modules::PackageList::parse(packages).ok()
                });
            Ok(Box::new(Discovery {
                modules,
                layout: parse(layout)?,
                packages,
            }))
        },
        |value| Message::Modules(ModulesMessage::Discovered(value)),
    )
}

/// `module.layout.read`, after another client changed the layout.
pub(crate) fn layout_read_task(owner: OwnerHandle, client: ClientId) -> Task<Message> {
    owner_task(
        move || {
            let (layout, _) = call(&owner, client, "module.layout.read", json!({}))?;
            parse(layout)
        },
        |value| Message::Modules(ModulesMessage::Read(value)),
    )
}

/// One layout write of this desktop's — `module.enable`, `module.disable` or `module.order.set` —
/// and the layout it answers, with the request its event carries and what the status bar says.
pub(crate) fn layout_write_task(
    owner: OwnerHandle,
    client: ClientId,
    method: &'static str,
    params: Value,
    status: String,
) -> Task<Message> {
    owner_task(
        move || {
            let (layout, request) = call_own(&owner, client, method, params)?;
            Ok(Box::new(Written {
                layout: parse(layout)?,
                request,
                status,
            }))
        },
        |value| Message::Modules(ModulesMessage::Written(value)),
    )
}

pub(crate) fn import_task(
    owner: OwnerHandle,
    client: ClientId,
    path: PathBuf,
    generation: u64,
    open_guard: Arc<OpenGuard>,
    proxy: Drawn,
    queued: Option<Result<QueuedImport, String>>,
) -> Task<Message> {
    owner_task(
        move || {
            import_now(
                &owner,
                client,
                &path,
                generation,
                &open_guard,
                proxy,
                queued,
            )
        },
        move |result| {
            Message::Sync(SyncMessage::ImportRefreshed(
                generation,
                result.map(Box::new),
            ))
        },
    )
}

fn import_now(
    owner: &OwnerHandle,
    client: ClientId,
    path: &Path,
    generation: u64,
    open_guard: &OpenGuard,
    proxy: impl Into<Drawn>,
    queued: Option<Result<QueuedImport, String>>,
) -> Result<Refresh, String> {
    let QueuedImport { job_id, request } = match queued {
        Some(result) => result?,
        None => queue_import(owner, client, path)?,
    };
    // The Develop brings the file in (or finds the photograph that has its bytes); then its
    // photograph's original is prepared.
    let (asset, folder) = developed_photograph(owner, client, &job_id)?;
    let mut refreshed = open_photograph(owner, client, &asset, generation, open_guard, proxy)?;
    // An open is announced under the `pick.develop` request that brought the file in.
    refreshed.request = Some(request);
    refreshed.folder = Some(folder);
    Ok(refreshed)
}

/// Open a photograph of the catalog as this client's one photograph: its original prepared
/// (`source.prepare`), the preparation adopted (`job.adopt`) and everything an open reads, read
/// back. A newer open supersedes it, as [`OpenGuard`] says. The open path every open shares: a
/// file opened (after its Develop) and a photograph of Develop's filmstrip moved to.
pub(crate) fn open_photograph(
    owner: &OwnerHandle,
    client: ClientId,
    asset: &AssetId,
    generation: u64,
    open_guard: &OpenGuard,
    proxy: impl Into<Drawn>,
) -> Result<Refresh, String> {
    if open_guard.superseded(generation) {
        return Err("superseded open".into());
    }
    let job_id = prepare_photograph(owner, client, asset)?;
    // An older open still preparing is no longer wanted: leaving its job ends its task's wait.
    if let Some(older) = open_guard.claim(generation, &job_id) {
        let _ = call(owner, client, JOB_CANCEL, json!({"job_id":older}));
    }
    let prepared = wait_source_job(owner, client, &job_id);
    if open_guard.superseded(generation) {
        if !open_guard.shared_with_newer(generation, &job_id) {
            let _ = call(owner, client, JOB_CANCEL, json!({"job_id":job_id}));
        }
        return Err("superseded open".into());
    }
    let mut prepared = prepared.map_err(|error| error.to_string())?;
    let state: EditorState = parse(prepared["result"].take())?;
    call(owner, client, "job.adopt", json!({"job_id":job_id}))?;
    let refreshed = refresh(owner, client, state.asset.id, Scope::Open, proxy)?;
    if open_guard.superseded(generation) {
        return Err("superseded open".into());
    }
    Ok(refreshed)
}

/// [`open_photograph`] as an owner task, answered as an import is, under its generation.
pub(crate) fn photograph_task(
    owner: OwnerHandle,
    client: ClientId,
    asset: AssetId,
    generation: u64,
    open_guard: Arc<OpenGuard>,
    proxy: Drawn,
) -> Task<Message> {
    owner_task(
        move || open_photograph(&owner, client, &asset, generation, &open_guard, proxy),
        move |result| {
            Message::Sync(SyncMessage::ImportRefreshed(
                generation,
                result.map(Box::new),
            ))
        },
    )
}

/// The initial request can begin before the platform event loop and still finish through the
/// ordinary open path. Its clock includes startup work.
#[derive(Debug)]
pub(crate) struct QueuedImport {
    job_id: String,
    request: String,
}

#[cfg(test)]
impl QueuedImport {
    /// The Develop's job.
    pub(crate) fn job_id(&self) -> &str {
        &self.job_id
    }
}

pub(crate) struct StartupImport {
    pub(crate) started: Instant,
    pub(crate) result: Result<QueuedImport, String>,
}

pub(crate) fn start_import(owner: &OwnerHandle, client: ClientId, path: &Path) -> StartupImport {
    let started = Instant::now();
    let result = queue_import(owner, client, path);
    StartupImport { started, result }
}

/// Start opening the file at `path`: it is picked and developed at once (`pick.develop` of its path
/// into the folder the plan proposes), and, since the person chose it, a file on a card is
/// developed where it is (`confirm_removable`).
pub(crate) fn queue_import(
    owner: &OwnerHandle,
    client: ClientId,
    path: &Path,
) -> Result<QueuedImport, String> {
    let (result, request) = call_own(
        owner,
        client,
        "pick.develop",
        json!({
            "targets": {"kind": "paths", "paths": [path]},
            "into": [],
            "confirm_removable": true,
            "mutation": request(),
        }),
    )?;
    let job_id = result["job_id"]
        .as_str()
        .ok_or("pick.develop did not return a job")?
        .to_owned();
    Ok(QueuedImport { job_id, request })
}

/// The photograph a Develop of one file brought in — created, linked to the photograph that
/// already has its bytes, or relinked — and the catalog folder its report says its choice named,
/// once its job ends, or why it brought none.
pub(crate) fn developed_photograph(
    owner: &OwnerHandle,
    client: ClientId,
    job_id: &str,
) -> Result<(AssetId, luxforge_core::catalog_types::CatalogFolderId), String> {
    let mut ended = wait_source_job(owner, client, job_id).map_err(|error| error.to_string())?;
    let report = ended["result"].take();
    if let Some(failed) = report["failed"]
        .as_array()
        .and_then(|failed| failed.first())
    {
        let message = failed["message"]
            .as_str()
            .unwrap_or("the file was not developed");
        return Err(match failed["code"].as_str() {
            Some(code) => format!("{code}: {message}"),
            None => message.to_owned(),
        });
    }
    let developed = &report["developed"][0];
    Ok((
        parse(developed["asset_id"].clone())?,
        parse(developed["chosen_folder_id"].clone())?,
    ))
}

/// Prepare a photograph's original to open it (`source.prepare`), answering the source job that
/// [`wait_source_job`] waits on and `job.adopt` takes.
pub(crate) fn prepare_photograph(
    owner: &OwnerHandle,
    client: ClientId,
    asset: &AssetId,
) -> Result<String, String> {
    let (prepared, _) = call(owner, client, "source.prepare", json!({"asset_id": asset}))?;
    prepared["job_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "source.prepare did not return a source job".to_owned())
}

/// One command and the refresh its answer calls for, as the plain calls [`state_task`] runs: an
/// ordinary commit reads `asset.state`, the session, the displayed entry's recipe rows and masks and
/// one preview job; undo, redo and restore add the lineage ([`Scope`]).
pub(crate) fn command_now(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    method: &str,
    params: Value,
    proxy: impl Into<Drawn>,
) -> Result<Refresh, String> {
    let mutation_request = params["mutation"]["request_id"].as_str().map(str::to_owned);
    let (mut answer, request) = call_own(owner, client, method, params)?;
    let scope = Scope::after(method, &answer);
    let mut refreshed = refresh(owner, client, asset_id, scope, proxy)?;
    refreshed.request = Some(request);
    refreshed.mutation_request = mutation_request;
    refreshed.collapsed = collapsed(&answer);
    // A composite's skips and its outcome are part of its answer, not of any state read back
    // afterwards.
    if let Some(skipped) = answer.get("skipped") {
        refreshed.skipped = parse(skipped.clone())?;
    }
    // So is the report of the analysis it ran.
    if let Some(analysis) = answer.get_mut("analysis") {
        refreshed.analysis = parse(analysis.take())?;
    }
    if let Some(outcome) = answer.get("outcome") {
        refreshed.outcome = Some(parse(outcome.clone())?);
    }
    Ok(refreshed)
}

pub(crate) fn state_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    method: String,
    params: Value,
    proxy: Drawn,
) -> Task<Message> {
    owner_task(
        move || command_now(&owner, client, asset_id, &method, params, proxy),
        |result| Message::Sync(SyncMessage::Refreshed(result.map(Box::new))),
    )
}

/// One history selection method and its preview job; the answer clears `busy`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn preview_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    method: &'static str,
    params: Value,
    proxy: Drawn,
    answered: fn(Result<Box<PreviewPayload>, String>) -> Message,
) -> Task<Message> {
    owner_task(
        move || {
            let (mut result, _) = call(&owner, client, method, params)?;
            let session: ClientSession = parse(result["session"].take())?;
            // A history selection or a return draws its picture at rest on the GPU, as a commit
            // does.
            let job = ready_preview_job(
                &owner,
                proxy
                    .request(
                        PreviewRequest::new(client, asset_id)
                            .entry(entry_id)
                            .analyse(),
                    )
                    .map_err(|error| error.to_string())?,
            )?;
            Ok(PreviewPayload { job, session })
        },
        move |result| answered(result.map(Box::new)),
    )
}

/// Prepare the selection already changed by comparison's synchronous session command, including
/// a historical selection restored on exit. `PreviewRequest::new` alone would request Current
/// rather than that selection.
fn comparison_preview_now(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    session: ClientSession,
    proxy: impl Into<Drawn>,
) -> Result<PreviewPayload, String> {
    let entry = session.preview.selected_entry(&asset_id).cloned();
    // Compare's Before, and the selection an exit restores, draw their pictures at rest on the
    // GPU as any displayed entry does.
    let job = ready_preview_job(
        owner,
        proxy
            .into()
            .request(PreviewRequest::new(client, asset_id).entry(entry).analyse())
            .map_err(|error| error.to_string())?,
    )?;
    Ok(PreviewPayload { job, session })
}

pub(crate) fn comparison_preview_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    session: ClientSession,
    proxy: Drawn,
) -> Task<Message> {
    owner_task(
        move || comparison_preview_now(&owner, client, asset_id, session, proxy),
        |result| Message::Preview(PreviewMessage::Loaded(result.map(Box::new))),
    )
}

/// The displayed entry's layers and masks, read after a history selection changed which entry is
/// shown. It reads payloads only: no decode, no render, no source access.
pub(crate) fn recipe_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: EntryId,
) -> Task<Message> {
    let requested = entry_id.clone();
    owner_task(
        move || {
            let (described, _) = call(
                &owner,
                client,
                "recipe.describe",
                json!({"asset_id":asset_id,"entry_id":entry_id}),
            )?;
            let (masks, _) = call(
                &owner,
                client,
                "mask.list",
                mask_list_params(&asset_id, &Some(entry_id)),
            )?;
            Ok(RecipeRead {
                recipe: parse::<RecipeDescription>(described)?,
                masks: parse::<MaskListing>(masks)?,
            })
        },
        move |result| {
            Message::Sync(SyncMessage::RecipeDescribed(
                requested,
                result.map(Box::new),
            ))
        },
    )
}

/// The `mask.list` request for one entry. The entry is omitted rather than sent as null, because
/// the method's optional envelope field takes an identity or nothing at all — the session's own
/// selection is what answers when it is absent.
fn mask_list_params(asset_id: &AssetId, entry_id: &Option<EntryId>) -> Value {
    match entry_id {
        Some(entry_id) => json!({"asset_id":asset_id,"entry_id":entry_id}),
        None => json!({ "asset_id": asset_id }),
    }
}

/// One entry's layers and masks, always read together.
#[derive(Clone, Debug)]
pub(crate) struct RecipeRead {
    pub(crate) recipe: RecipeDescription,
    pub(crate) masks: MaskListing,
}

/// The crop draft's only preview job: the stack truncated to the layers before the crop layer, which
/// is exactly that layer's input stage. A start and a Reapply plan it from the current entry
/// ([`StagePlan::Open`]); a zoom that needs a phase of the stage on screen no held frame serves
/// plans it again from that stage's entry ([`StagePlan::Zoom`]), because the desktop keeps no
/// planned job. A start's `draft.begin` is its own task, which cancels any draft the crop displaced
/// first; this job reads the stored stack, not the session's draft, so it does not wait for either.
///
/// The job names the entry it truncated, and the desktop opens the draft on it only while that entry
/// is still the current one it holds.
pub(crate) fn crop_preview_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    layer_count: usize,
    plan: StagePlan,
    view: StageAsk,
) -> Task<Message> {
    let entry = match &plan {
        StagePlan::Open => None,
        StagePlan::Zoom(entry) => Some(entry.clone()),
    };
    owner_task(
        move || crop_preview(&owner, client, asset_id, entry, layer_count, view),
        |result| {
            Message::Crop(crate::app::message::crop::CropMessage::PreviewReady(
                plan,
                result.map(Box::new),
            ))
        },
    )
}

/// One parameterless read-only query of the crop frame's module, answered with the angle it
/// suggests for `entry`. It commits nothing.
pub(crate) fn level_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry: EntryId,
    query: String,
) -> Task<Message> {
    let asked = entry.clone();
    owner_task(
        move || {
            let params = json!({"asset_id": asset_id, "entry_id": entry});
            call(&owner, client, &format!("query.{query}"), params).map(|(value, _)| value)
        },
        move |result| {
            Message::Crop(crate::app::message::crop::CropMessage::Levelled {
                entry: asked,
                result,
            })
        },
    )
}

/// How a crop draft's input stage is asked for: at the stage's display bounds, with the GPU's
/// picture at rest of the layer prefix planned at them when the GPU is to draw it, or exactly, as
/// a percentage zoom that draws the stage at its own size asks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StageAsk {
    pub(crate) bounds: Option<ProxyBounds>,
    pub(crate) gpu: bool,
}

/// The plain calls [`crop_preview_task`] runs: `entry`'s stack, or the current one's, truncated to
/// its first `layer_count` layers, at `view`'s bounds and with the GPU's plan where it asks.
pub(crate) fn crop_preview(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry: Option<EntryId>,
    layer_count: usize,
    view: StageAsk,
) -> Result<PreviewJob, String> {
    let request = proxied(
        PreviewRequest::new(client, asset_id)
            .entry(entry)
            .layers(layer_count),
        view.bounds,
    );
    let request = if let (true, Some(bounds)) = (view.gpu, view.bounds) {
        request.gpu_fit(bounds)
    } else {
        request
    };
    ready_preview_job(owner, request)
}

/// Open this client's one draft for a gesture, on the calling thread, as [`draft_set_now`] runs:
/// `draft.begin` is a session-only request that writes no catalog, so the gesture's first
/// `draft.set` goes in the same update as the press instead of a displayed frame later
/// ([performance rule 12](../../../../docs/engineering/performance-rules.md#rules)).
///
/// The target is the identities the gesture edits, by the parameter names its action declares them
/// under ([`DraftTarget`]): for a module action the host's `mask` field, the mask the panel's
/// sections are bound to, so the drafted preview shows the masked layer the release will commit
/// rather than the global one; for a `mask.*` command the mask and component the gesture edits. A
/// global gesture sends none and drafts as it always has.
pub(crate) fn draft_begin_now(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    action: &str,
    target: &DraftTarget,
) -> Result<Draft, String> {
    // A begin plans nothing, so it reads no pixel; sent unparked all the same, so if one ever did
    // the gesture would be refused rather than the interface thread wait for it.
    let (draft, _) = send_unparked(
        owner,
        client,
        "draft.begin",
        draft_begin_params(asset_id, action, target),
    )
    .map_err(|error| error.to_string())?;
    parse::<Draft>(draft)
}

/// The `draft.begin` request one action and target produce. One spelling for every gesture, so no
/// two can disagree about where an identity goes.
pub(crate) fn draft_begin_params(asset_id: AssetId, action: &str, target: &DraftTarget) -> Value {
    let mut params = json!({"asset_id":asset_id,"action":action});
    let envelope = params.as_object_mut().expect("the envelope is an object");
    for (name, identity) in target {
        envelope.insert(name.clone(), json!(identity));
    }
    params
}

/// One `draft.set` and, for a gesture that previews its settings, the one preview job for the
/// settings it accepted, as a single round trip. The gesture's bound is one of these per tick, so
/// pairing them here is what keeps a preview from being requested for settings the core never
/// accepted. `preview` names the asset and the proxy bounds of that job; the crop frame asks for
/// none, because it is drawn over its input stage, which no drafted field changes.
///
/// The job asks for the reduction too. The contract requires the counts and the overlays to
/// describe the image currently presented, drafts included, and a drafted preview renders the whole
/// stack — so the worker that produced those pixels reduces them, exactly as it does for a
/// committed frame. A gesture therefore still costs one `draft.set` and one preview job per tick:
/// the analysis rides the job it already asked for and no second render happens.
///
/// It runs on the calling thread, synchronously: the owner's share is two `O(layers)` requests
/// that measure well under a millisecond, while handing the answer back through the runtime costs
/// a whole display frame whenever a redraw is in flight, which during a drag is always. A gesture
/// therefore pays the round trip where it is cheapest instead of waiting a frame for its result.
///
/// Every drafting gesture sends through here: a slider's, a mask shape's and the crop frame's. The
/// mask overlay's coverage grid is not asked for here, because
/// [`crate::app::Editor::request_preview`] attaches it to every job it queues, this one included —
/// one rule for every preview path, so the grid is requested once.
///
/// As `gpu` asks, the owner plans the draft's GPU preview with the job (`PreviewJob::gpu`): the
/// plan a tick is drawn from, or its reason, and the boundary it starts from, in the same answer,
/// so a tick drawn on the GPU adds no hop ([`super::gpu_preview`]). At Fit and below 100% it is
/// planned at the job's display bounds, which below 100% are the stage's displayed size, and at a
/// percentage zoom of 100% or more over the region it names.
pub(crate) fn draft_set_now(
    owner: &OwnerHandle,
    client: ClientId,
    draft_id: DraftId,
    fields: Value,
    preview: Option<(AssetId, Option<ProxyBounds>)>,
    gpu: super::gpu_preview::GpuAsk,
) -> SetNow {
    draft_set_at(
        owner,
        client,
        draft_id,
        fields,
        preview,
        gpu,
        Instant::now(),
        false,
    )
}

/// What one `draft.set` answered, with the preview job of the fields it accepted when one was
/// asked for, and where its time went.
pub(crate) type SetAnswer = (Draft, Option<PreviewJob>, RoundTrip);

/// What one of the interface thread's synchronous gesture calls came to: [`draft_set_now`] or
/// [`draft_reapply_now`].
#[derive(Debug)]
pub(crate) enum Now<T> {
    /// The owner answered, without waiting on any pixel read.
    Answered(Result<T, String>),
    /// The draft's plan reads a pixel the session does not hold — a colour-limited stroke's seed,
    /// on the stroke's first tick or once a Reapply has rebased it — which the owner's tile service
    /// reads off its thread, on the GPU's device, a cold compile included. The interface thread
    /// waits on no such read: the owner answered at once, having changed nothing, and the same call
    /// goes through [`draft_set_task`] or [`draft_reapply_task`], whose answer arrives as a message.
    ReadsPixel,
}

/// What [`draft_set_now`] came to.
pub(crate) type SetNow = Now<SetAnswer>;

#[cfg(test)]
impl<T> Now<T> {
    /// The answer of a call that reads no pixel.
    pub(crate) fn answered(self) -> Result<T, String> {
        match self {
            Self::Answered(result) => result,
            Self::ReadsPixel => panic!("the call reads a pixel"),
        }
    }
}

/// The owner's answer that an unparked call reads a pixel ([`OwnerHandle::call_unparked`]).
fn reads_pixel(error: &CallError) -> bool {
    error.code == luxforge_core::ErrorKind::NotReady.code()
        && error.data.as_ref().and_then(|data| data["reason"].as_str())
            == Some(luxforge_core::PIXEL_READ_REQUIRED)
}

/// A `draft.set` that reads a pixel, to be sent where it may wait for the read: everything the
/// gesture's synchronous set carried, and when it was asked for.
#[derive(Clone)]
pub(crate) struct SetRead {
    pub(crate) owner: OwnerHandle,
    pub(crate) client: ClientId,
    pub(crate) gesture: GestureId,
    pub(crate) draft_id: DraftId,
    pub(crate) fields: Value,
    pub(crate) preview: Option<(AssetId, Option<ProxyBounds>)>,
    pub(crate) gpu: super::gpu_preview::GpuAsk,
    pub(crate) queued: Instant,
}

impl SetRead {
    /// Send the set, waiting for its pixel read, and answer it as [`DraftMessage::Set`] for the
    /// gesture and draft that sent it. Blocks its caller: [`draft_set_task`] runs it on the
    /// runtime's blocking pool.
    pub(crate) fn run(self) -> Message {
        let Self {
            owner,
            client,
            gesture,
            draft_id,
            fields,
            preview,
            gpu,
            queued,
        } = self;
        let draft = draft_id.clone();
        let result =
            match draft_set_at(&owner, client, draft_id, fields, preview, gpu, queued, true) {
                SetNow::Answered(result) => result,
                // A call that may park is never refused for its read.
                SetNow::ReadsPixel => Err("the owner refused to read the draft's pixel".to_owned()),
            };
        Message::Draft(DraftMessage::Set {
            gesture,
            draft,
            result: result.map(Box::new),
        })
    }
}

/// The gesture calls that read a pixel and were sent to the blocking pool, as a test finds them.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ReadsWaiting {
    pub(crate) sets: Vec<SetRead>,
    pub(crate) reapplies: Vec<ReapplyRead>,
}

/// [`draft_set_now`] where it may wait for a pixel read: on the runtime's blocking pool, its answer
/// arriving as [`DraftMessage::Set`].
pub(crate) fn draft_set_task(set: SetRead) -> Task<Message> {
    owner_task(move || set.run(), std::convert::identity)
}

/// One `draft.set` and its preview job, the set parked for a pixel read only where `parks` says it
/// may wait for one.
#[allow(clippy::too_many_arguments)]
fn draft_set_at(
    owner: &OwnerHandle,
    client: ClientId,
    draft_id: DraftId,
    fields: Value,
    preview: Option<(AssetId, Option<ProxyBounds>)>,
    gpu: super::gpu_preview::GpuAsk,
    queued: Instant,
    parks: bool,
) -> SetNow {
    let started = Instant::now();
    let params = json!({"draft_id":draft_id,"fields":fields});
    let answer = if parks {
        send(owner, client, api_request_id(), "draft.set", params)
    } else {
        send_unparked(owner, client, "draft.set", params)
    };
    let draft = match answer {
        Ok((draft, _)) => draft,
        Err(error) if reads_pixel(&error) => return SetNow::ReadsPixel,
        Err(error) => return SetNow::Answered(Err(error.to_string())),
    };
    let answered = Instant::now();
    let result = parse::<Draft>(draft).and_then(|draft| {
        let job = preview
            .map(|(asset_id, proxy)| {
                let request = PreviewRequest::new(client, asset_id)
                    .draft(draft_id)
                    .analyse();
                let request = Drawn { proxy, gpu }.request(request)?;
                plan_preview(owner, request)
            })
            .transpose()
            .map_err(|error| error.to_string())?;
        let planned = Instant::now();
        Ok((
            draft,
            job,
            RoundTrip {
                queued,
                started,
                answered,
                planned,
            },
        ))
    });
    SetNow::Answered(result)
}

/// Where the time of one `draft.set` round trip went, so an evidence run can tell the executor's
/// scheduling from the owner's own work.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RoundTrip {
    /// The task was created in `update`.
    pub(crate) queued: Instant,
    /// The task began running on the executor.
    pub(crate) started: Instant,
    /// The owner answered `draft.set`.
    pub(crate) answered: Instant,
    /// The owner returned the preview job.
    pub(crate) planned: Instant,
}

impl RoundTrip {
    /// The four legs in milliseconds: executor wait, `draft.set` on the owner, the preview job on
    /// the owner, and the return to `update` measured against `now`.
    pub(crate) fn legs_ms(&self, now: Instant) -> [f64; 4] {
        let ms = |from: Instant, to: Instant| to.duration_since(from).as_secs_f64() * 1000.0;
        [
            ms(self.queued, self.started),
            ms(self.started, self.answered),
            ms(self.answered, self.planned),
            ms(self.planned, now),
        ]
    }
}

/// Commit the draft once, as the plain call its task runs. A real outcome is read back exactly as
/// any other command's is; a no-op outcome created no entry, so nothing is refreshed and the gesture
/// simply ends.
///
/// The answer is read as a `mask.*` command's, which is the mutation envelope and, for a drafted
/// host command, what it changed — the history label, the mask, the component. A module action's
/// answer is the envelope alone, which that shape reads too; reading a mask command's as the bare
/// envelope would refuse its extra fields by name and lose a commit the core had already made.
pub(crate) fn draft_commit_now(
    owner: &OwnerHandle,
    client: ClientId,
    draft_id: &DraftId,
    asset_id: AssetId,
    mutation: Mutation,
    proxy: impl Into<Drawn>,
) -> Result<Option<Refresh>, String> {
    let (committed, request) = call_own(
        owner,
        client,
        "draft.commit",
        json!({"draft_id":draft_id,"mutation":mutation}),
    )?;
    let result = parse::<ActionResult>(committed)?;
    if result.mutation.outcome == MutationOutcome::NoOp {
        return Ok(None);
    }
    // A commit that collapsed an entry continues from that entry's undo parent, so the lineage
    // is read as a navigation's is.
    let scope = match &result.mutation.collapsed_entry_id {
        Some(_) => Scope::Navigate(result.mutation.revision),
        None => Scope::Commit(result.mutation.revision),
    };
    let mut refreshed = refresh(owner, client, asset_id, scope, proxy)?;
    refreshed.request = Some(request);
    refreshed.collapsed = result.mutation.collapsed_entry_id;
    Ok(Some(refreshed))
}

pub(crate) fn draft_commit_task(
    owner: OwnerHandle,
    client: ClientId,
    gesture: GestureId,
    draft_id: DraftId,
    asset_id: AssetId,
    mutation: Mutation,
    proxy: Drawn,
) -> Task<Message> {
    let draft = draft_id.clone();
    owner_task(
        move || draft_commit_now(&owner, client, &draft_id, asset_id, mutation, proxy),
        move |result| {
            Message::Draft(DraftMessage::Committed {
                gesture,
                draft,
                result: result.map(|refresh| refresh.map(Box::new)),
            })
        },
    )
}

/// What a cancel reads back after it: the displayed entry's own preview, drawn there.
pub(crate) type Reseed = (AssetId, Option<EntryId>, Drawn);

/// What a cancel answers: whether the owner ended the draft, and the frame read back after it.
pub(crate) type Cancelled = (
    Result<(), String>,
    Option<Result<Box<PreviewPayload>, String>>,
);

/// End the draft, then read back what the screen needs, on the calling thread, as
/// [`draft_set_now`] runs: `draft.cancel` is session-only, and the frame read back is one plan and
/// one session read. The session is read **after** the cancel, so the one the desktop adopts can no
/// longer hold the draft.
pub(crate) fn draft_cancel_now(
    owner: &OwnerHandle,
    client: ClientId,
    draft_id: &DraftId,
    reseed: Option<Reseed>,
) -> Cancelled {
    // A cancel plans nothing and the reseed's preview is planned without parking a read: neither
    // waits on a pixel read. The cancel goes unparked all the same, as `draft.begin` does.
    let cancelled = send_unparked(owner, client, "draft.cancel", json!({"draft_id":draft_id}))
        .map(|_| ())
        .map_err(|error| error.to_string());
    let reseed = reseed.map(|(asset_id, entry_id, proxy)| {
        current_preview(owner, client, asset_id, entry_id, proxy).map(Box::new)
    });
    (cancelled, reseed)
}

/// Rebase the draft on the current revision, on the calling thread, as [`draft_set_now`] runs:
/// `draft.reapply` is session-only, and the fields it re-sends follow it in the same update. The
/// rebase replans the draft over the new stack, so a colour-limited stroke's seed is read again:
/// that reapply is answered [`Now::ReadsPixel`] at once and goes through [`draft_reapply_task`].
pub(crate) fn draft_reapply_now(
    owner: &OwnerHandle,
    client: ClientId,
    draft_id: &DraftId,
) -> Now<Draft> {
    let params = json!({"draft_id":draft_id});
    match send_unparked(owner, client, "draft.reapply", params) {
        Ok((draft, _)) => Now::Answered(parse::<Draft>(draft)),
        Err(error) if reads_pixel(&error) => Now::ReadsPixel,
        Err(error) => Now::Answered(Err(error.to_string())),
    }
}

/// A `draft.reapply` that reads a pixel, to be sent where it may wait for the read.
#[derive(Clone)]
pub(crate) struct ReapplyRead {
    pub(crate) owner: OwnerHandle,
    pub(crate) client: ClientId,
    pub(crate) gesture: GestureId,
    pub(crate) draft_id: DraftId,
}

impl ReapplyRead {
    /// Send the reapply, waiting for its pixel read, and answer it as [`DraftMessage::Reapplied`]
    /// for the gesture and draft that sent it. Blocks its caller: [`draft_reapply_task`] runs it on
    /// the runtime's blocking pool.
    pub(crate) fn run(self) -> Message {
        let Self {
            owner,
            client,
            gesture,
            draft_id,
        } = self;
        let result = call(
            &owner,
            client,
            "draft.reapply",
            json!({"draft_id":draft_id}),
        )
        .and_then(|(draft, _)| parse::<Draft>(draft));
        Message::Draft(DraftMessage::Reapplied {
            gesture,
            draft: draft_id,
            result: result.map(Box::new),
        })
    }
}

/// [`draft_reapply_now`] where it may wait for a pixel read: on the runtime's blocking pool, its
/// answer arriving as [`DraftMessage::Reapplied`].
pub(crate) fn draft_reapply_task(reapply: ReapplyRead) -> Task<Message> {
    owner_task(move || reapply.run(), std::convert::identity)
}

/// The displayed entry's own preview again, without a draft: what the canvas must show once a
/// gesture ended without committing. One preview job and one session read, no state or history
/// request and no history refresh. It is a displayed target, so its own worker reduces it and the
/// inspector follows the committed pixels back rather than emptying itself.
/// [`current_preview_task`]'s work on the calling thread, for a test that runs what the runtime's
/// executor would.
#[cfg(test)]
pub(crate) fn current_preview_now(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    proxy: Drawn,
) -> Result<PreviewPayload, String> {
    current_preview(owner, client, asset_id, entry_id, proxy)
}

pub(crate) fn current_preview_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    proxy: Drawn,
) -> Task<Message> {
    owner_task(
        move || current_preview(&owner, client, asset_id, entry_id, proxy),
        |result| Message::Preview(PreviewMessage::Loaded(result.map(Box::new))),
    )
}

/// Plan one entry or active draft for live coverage. Its source goes directly to the coverage
/// worker, without queueing a photograph render or retaining the evaluation on the desktop.
pub(crate) fn mask_coverage_source_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    draft: Option<DraftId>,
    epoch: u64,
) -> Task<Message> {
    owner_task(
        move || {
            let mut request = PreviewRequest::new(client, asset_id).entry(entry_id);
            if let Some(draft) = draft {
                request = request.draft(draft);
            }
            ready_preview_job(&owner, request)
        },
        move |result| {
            Message::Preview(PreviewMessage::MaskCoverageSource {
                epoch,
                result: result.map(Box::new),
            })
        },
    )
}

/// Plan the stack of one displayed entry again for the Masks panel's thumbnails, as a preview is
/// planned but rendering nothing: the job is handed to the thumbnail worker, never to the preview.
pub(crate) fn thumbnail_source_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: EntryId,
) -> Task<Message> {
    owner_task(
        move || thumbnail_source(&owner, client, asset_id, entry_id),
        |result| Message::Preview(PreviewMessage::ThumbnailSource(result.map(Box::new))),
    )
}

/// The plain calls [`thumbnail_source_task`] runs.
pub(crate) fn thumbnail_source(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: EntryId,
) -> Result<PreviewJob, String> {
    ready_preview_job(
        owner,
        PreviewRequest::new(client, asset_id).entry(Some(entry_id)),
    )
}

/// Plan one view-only frame without reading or changing the session. The app re-reads its local
/// pan before admission, so a coalesced scroll remains the newest rectangle. At a percentage zoom
/// of 100% or more the frame carries its GPU picture over the region `gpu` names
/// ([`super::gpu_preview`]): a committed stack's view plan at rest, with the plans a gesture there
/// draws and the boundary it starts from, so the first stroke after a zoom or a pan draws on the
/// GPU from its first tick; a paused draft's next tick, over the view a pan moved to.
pub(crate) fn view_preview_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    draft: Option<DraftId>,
    epoch: u64,
    gpu: super::gpu_preview::GpuAsk,
) -> Task<Message> {
    owner_task(
        move || {
            let mut request = PreviewRequest::new(client, asset_id)
                .entry(entry_id)
                .analyse();
            if let Some(draft) = draft {
                request = request.draft(draft);
            }
            if let super::gpu_preview::GpuAsk::Region(rect, magnification, reduce_after) = gpu {
                request = request.gpu_region_reducing(rect, magnification, reduce_after);
            }
            ready_preview_job(&owner, request)
        },
        move |result| {
            Message::Preview(PreviewMessage::ViewLoaded {
                epoch,
                result: result.map(Box::new),
            })
        },
    )
}

/// The plain calls [`current_preview_task`] runs.
pub(crate) fn current_preview(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    proxy: Drawn,
) -> Result<PreviewPayload, String> {
    // The displayed entry's picture at rest on the GPU, as every displayed entry's job carries it.
    let job = plan_preview(
        owner,
        proxy
            .request(
                PreviewRequest::new(client, asset_id)
                    .entry(entry_id)
                    .analyse(),
            )
            .map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let (session, _) = call(owner, client, "session.state", json!({}))?;
    Ok(PreviewPayload {
        job,
        session: parse::<ClientSession>(session)?,
    })
}

/// [`current_preview`] for a displayed entry whose original may have to be prepared again first:
/// its job waits on the owner's source job ([`ready_preview_job`]), as an open's does. What Develop
/// asks for when it shows a photograph whose pixels were let go (`app/residency.rs`).
pub(crate) fn prepared_preview(
    owner: &OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    proxy: Drawn,
) -> Result<PreviewPayload, String> {
    let job = ready_preview_job(
        owner,
        proxy
            .request(
                PreviewRequest::new(client, asset_id)
                    .entry(entry_id)
                    .analyse(),
            )
            .map_err(|error| error.to_string())?,
    )?;
    let (session, _) = call(owner, client, "session.state", json!({}))?;
    Ok(PreviewPayload {
        job,
        session: parse::<ClientSession>(session)?,
    })
}

/// The identity-stamped geometry map of the displayed entry or rebased draft, read once when a
/// mask gesture opens or is reapplied.
/// Every later pointer position is mapped from it locally, so a drag costs no host call per move.
/// The answer names the gesture that asked, so a map is never given to another one.
pub(crate) fn transform_task(
    owner: OwnerHandle,
    client: ClientId,
    gesture: GestureId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    draft_id: Option<DraftId>,
) -> Task<Message> {
    owner_task(
        move || {
            let (transform, _) = call(
                &owner,
                client,
                "render.transform",
                json!({"asset_id":asset_id,"entry_id":entry_id,"draft_id":draft_id}),
            )?;
            parse::<MappingDescriptor>(transform)
        },
        move |result| Message::Mask(MaskMessage::Transform(gesture, result)),
    )
}

/// [`transform_task`] answered as `answer` says: the Corrections workspace's pins ask for the map
/// of the entry on screen through the same `render.transform`, answered to their own seam.
pub(crate) fn transform_task_to(
    owner: OwnerHandle,
    client: ClientId,
    gesture: GestureId,
    asset_id: AssetId,
    entry_id: Option<EntryId>,
    answer: fn(GestureId, Result<MappingDescriptor, String>) -> Message,
) -> Task<Message> {
    owner_task(
        move || {
            let (transform, _) = call(
                &owner,
                client,
                "render.transform",
                json!({"asset_id":asset_id,"entry_id":entry_id}),
            )?;
            parse::<MappingDescriptor>(transform)
        },
        move |result| answer(gesture, result),
    )
}

pub(crate) fn session_task(
    owner: OwnerHandle,
    client: ClientId,
    method: &'static str,
    params: Value,
) -> Task<Message> {
    owner_task(
        move || {
            let (result, _) = call(&owner, client, method, params)?;
            parse::<ClientSession>(result)
        },
        |value| Message::View(ViewMessage::SessionUpdated(value)),
    )
}

/// Panel collapse, canvas mode and the thirds overlay are per-client session state the owner holds;
/// the desktop keeps no copy outside the session it adopts back.
pub(crate) fn workspace_task(owner: OwnerHandle, client: ClientId, params: Value) -> Task<Message> {
    owner_task(
        move || {
            let (result, _) = call(&owner, client, "workspace.set", params)?;
            parse::<ClientSession>(result)
        },
        |value| Message::View(ViewMessage::WorkspaceUpdated(value)),
    )
}

/// Where one picked view pixel lands in the content stage. This is `render.locate`, the same method
/// an API client calls, so the canvas and the API share one mapping and the desktop holds none of
/// it. It reads only, costs `O(layers)` in the core and rasterizes nothing, so it runs off the
/// update loop like every other owner call and no pick blocks the pointer.
pub(crate) fn locate_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry: EntryId,
    mode: String,
    target: super::masks::FieldTarget,
    (x, y): (u32, u32),
) -> Task<Message> {
    let picked = entry.clone();
    let picked_mode = mode.clone();
    owner_task(
        move || {
            let (located, _) = call(
                &owner,
                client,
                "render.locate",
                json!({"asset_id":asset_id,"entry_id":entry,"x":x,"y":y}),
            )?;
            parse::<ContentPoint>(located)
        },
        move |result| {
            Message::Pointer(PointerMessage::Located {
                entry: picked.clone(),
                mode: picked_mode.clone(),
                target: target.clone(),
                view: (x, y),
                result,
            })
        },
    )
}

/// One declared read-only query at a located content pixel, which is what a `sample-apply` canvas
/// mode asks before it commits anything.
///
/// `method` is the whole method name, because the two kinds of pick read two namespaces: a module's
/// is `query.<id>` and the host's own is a `mask.*` read. Either way it mutates nothing, writes no
/// history entry and emits no event, and the core answers it from point samples over the compiled
/// evaluation a commit would plan against, so a pick renders no frame. The coordinate parameter names
/// and the extra envelope fields — the mask a host pick addresses — come from the declaration and from
/// the panel's own selection, not from this file.
#[allow(clippy::too_many_arguments)]
pub(crate) fn query_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    entry: EntryId,
    target: super::masks::FieldTarget,
    method: String,
    action: String,
    coordinates: (String, String),
    envelope: serde_json::Map<String, Value>,
    point: (u32, u32),
) -> Task<Message> {
    let answered = entry.clone();
    owner_task(
        move || {
            let mut params = json!({"asset_id":asset_id,"entry_id":entry});
            let object = params.as_object_mut().expect("the envelope is an object");
            for (name, value) in envelope {
                object.insert(name, value);
            }
            object.insert(coordinates.0, Value::from(point.0));
            object.insert(coordinates.1, Value::from(point.1));
            call(&owner, client, &method, params).map(|(value, _)| value)
        },
        move |result| {
            Message::Pointer(PointerMessage::SampleQueried {
                entry: answered.clone(),
                target: target.clone(),
                action: action.clone(),
                point,
                result,
            })
        },
    )
}

pub(crate) fn pan_task(owner: OwnerHandle, client: ClientId, x: f32, y: f32) -> Task<Message> {
    owner_task(
        move || {
            let (result, _) = call(&owner, client, "view.set", json!({"pan_x":x,"pan_y":y}))?;
            parse::<ClientSession>(result)
        },
        |value| Message::View(ViewMessage::PanSynced(value)),
    )
}

pub(crate) fn versions_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    method: &'static str,
    params: Value,
) -> Task<Message> {
    owner_task(
        move || {
            let (_, request) = call_own(&owner, client, method, params)?;
            let (mut listed, _) =
                call(&owner, client, "version.list", json!({"asset_id":asset_id}))?;
            Ok((parse::<Vec<Version>>(listed["versions"].take())?, request))
        },
        |value| Message::History(HistoryMessage::VersionsLoaded(value)),
    )
}

pub(crate) fn sync_task(
    owner: OwnerHandle,
    client: ClientId,
    held: Option<(AssetId, u64)>,
    after: u64,
    own: Vec<String>,
    proxy: Drawn,
) -> Task<Message> {
    owner_task(
        move || sync_now(&owner, client, held, after, &own, proxy),
        |value| Message::Sync(SyncMessage::Synced(value)),
    )
}

/// One read of the counters by the Performance section's sampler, as the owner answered it. The
/// board its job rows show is long-running work's, read on the update loop (`app/performance.rs`).
#[derive(Clone, Debug)]
pub(crate) struct PerformanceRead {
    pub(crate) resources: Value,
    /// Milliseconds since the Unix epoch, taken the moment `resources.read` answered, so evidence
    /// can place the sample beside a reading of this process that another program took.
    pub(crate) wall_ms: u64,
}

/// One sampler read off the UI thread: `resources.read`, through the same method table as any API
/// client, answered as one message tagged with the sampling epoch that asked for it. It mutates
/// nothing and emits no event, so a sampling section never makes this or any other client
/// resynchronise.
pub(crate) fn performance_task(owner: OwnerHandle, client: ClientId, epoch: u64) -> Task<Message> {
    owner_task(
        move || read_performance(&owner, client),
        move |result| {
            Message::Performance(PerformanceMessage::Sampled {
                epoch,
                result: result.map(Box::new),
            })
        },
    )
}

pub(crate) fn read_performance(
    owner: &OwnerHandle,
    client: ClientId,
) -> Result<PerformanceRead, String> {
    let (resources, _) = call(owner, client, "resources.read", json!({}))?;
    let wall_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default();
    Ok(PerformanceRead { resources, wall_ms })
}

/// The method the index lane's own announcements carry in `events.since`: a change no request
/// made, such as a device connected or a volume mounted.
const INDEX_WATCH: &str = "index-watch";

/// A method whose event changes the preset library rather than an asset.
fn is_library_event(method: &str) -> bool {
    method.starts_with("preset.")
}

/// One poll: the events since `after`, then only the reads they call for. A poll that saw nothing
/// reads nothing else, and a preset event from another client costs one `preset.list` and no asset
/// refresh or preview.
///
/// `held` is the asset on screen and the revision the desktop holds of it, or `None` with no
/// photograph open, when no event is read back as an asset's. Only an event that names
/// that asset is read back, and one naming a revision at or below the held one is skipped: the
/// desktop already shows it. A change to another photograph, an import of one, or an artifact
/// collection costs the poll nothing. A version names the asset and no revision, since it moves
/// none, so it is read back.
///
/// `own` names this desktop's requests whose answers already read their changes back and reached
/// the screen. Their events are read and skipped, so a commit of this desktop's own costs its poll
/// nothing; any other event, including one of this desktop's whose read-back never arrived, is
/// read back here. Every read is made after `events.since` answered, so it covers every event up to
/// the sequence the poll returns.
pub(crate) fn sync_now(
    owner: &OwnerHandle,
    client: ClientId,
    held: Option<(AssetId, u64)>,
    after: u64,
    own: &[String],
    proxy: impl Into<Drawn>,
) -> Result<SyncResult, String> {
    let proxy = proxy.into();
    let (events, _) = call(owner, client, "events.since", json!({"after":after}))?;
    let mut events: EventsResult = parse(events)?;
    let sequence = events.current_sequence;
    let (read, others): (Vec<_>, Vec<_>) = std::mem::take(&mut events.events)
        .into_iter()
        .partition(|event| own.contains(&event.request_id));
    events.events = others;
    let library = events.gap
        || events
            .events
            .iter()
            .any(|event| is_library_event(&event.method));
    // A capability event changes a module, never the asset, so it alone renders nothing.
    let capabilities = events.gap
        || events
            .events
            .iter()
            .any(|event| capability_event(&event.method));
    // A flag or preference change touches no asset, so it alone reads only the flags, while
    // shown, and the preferences.
    let flags = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("flags."));
    let preferences = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("preferences."));
    // A theme event changes the library, never an asset: it alone lists the themes again.
    let themes = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("theme."));
    // A library change, this desktop's own among them, names the journal sequence it recorded.
    let library_change = if events.gap {
        Some(u64::MAX)
    } else {
        events
            .events
            .iter()
            .chain(&read)
            .filter_map(|event| event.library_sequence)
            .map(|sequence| sequence.0)
            .max()
    };
    // A consent change touches no asset: it alone reads the consent again.
    let usage = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("usage."));
    // The update status follows the port's own events, `update.skip` and `update.install`, and
    // the preferences its policy is read from.
    let updates = preferences
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("update."));
    // A connection, an identification or a disconnection touches no asset: it alone reads the
    // connected clients again, while the Agents tab is open.
    let sessions = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method.starts_with("session."));
    // A module layout change, or another client's install, uninstall or folder load, touches no
    // asset: it alone reads the layout again, for the workspace and an open Settings › Modules
    // tab, whose rows show what is installed.
    let module_layout = events.gap
        || events.events.iter().any(|event| {
            event.method == luxforge_core::module_layout::LAYOUT_EVENT
                || event.method == luxforge_core::module_store::INSTALLED_EVENT
        });
    // The index lane's own announcements: a device or volume came or went, or a watched folder
    // was listed.
    let index_watch = events.gap
        || events
            .events
            .iter()
            .any(|event| event.method == INDEX_WATCH);
    // An event that leaves an asset at a new revision moved its history; a version moves none.
    let mut moved = MovedPhotos {
        assets: Vec::new(),
        all: events.gap,
    };
    for event in events.events.iter().chain(&read) {
        if let (Some(asset_id), Some(_)) = (&event.asset_id, event.revision)
            && !moved.assets.contains(asset_id)
        {
            moved.assets.push(asset_id.clone());
        }
    }
    let asset = held.as_ref().is_some_and(|(asset_id, held)| {
        events.gap
            || events.events.iter().any(|event| {
                event.asset_id.as_ref() == Some(asset_id)
                    && event.revision.is_none_or(|revision| revision > *held)
            })
    });
    let presets = if library {
        Some(list_presets(owner, client)?)
    } else {
        None
    };
    let refresh = match held.filter(|_| asset) {
        Some((asset_id, _)) => Some(Box::new(refresh(
            owner,
            client,
            asset_id,
            Scope::Elsewhere,
            proxy,
        )?)),
        None => None,
    };
    Ok(SyncResult {
        sequence,
        refresh,
        presets,
        capabilities,
        flags,
        preferences,
        themes,
        library: library_change,
        usage,
        updates,
        sessions,
        module_layout,
        index_watch,
        own: read.into_iter().map(|event| event.request_id).collect(),
        moved,
    })
}

/// The whole library, as `preset.list` lists it: record reads only, no render and no source.
pub(crate) fn list_presets(
    owner: &OwnerHandle,
    client: ClientId,
) -> Result<(Vec<PresetSummary>, u64), String> {
    let (mut listed, sequence) = call(owner, client, "preset.list", json!({}))?;
    Ok((parse(listed["presets"].take())?, sequence))
}

/// Load the library, at startup and whenever this desktop needs the listing again.
pub(crate) fn presets_task(owner: OwnerHandle, client: ClientId) -> Task<Message> {
    owner_task(
        move || list_presets(&owner, client),
        |result| Message::Preset(PresetMessage::Listed(result)),
    )
}

/// One library method and the listing after it.
fn preset_change(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<PresetChange, String> {
    let (result, request) = call_own(owner, client, method, params)?;
    let (presets, sequence) = list_presets(owner, client)?;
    Ok(PresetChange {
        result,
        presets,
        sequence,
        request,
    })
}

/// Capture the checked fields from one entry, store them as a preset and list the library, as one
/// task: `capture` is the whole `preset.capture` request and `create` the `preset.create` request
/// the captured settings complete.
pub(crate) fn preset_create_now(
    owner: &OwnerHandle,
    client: ClientId,
    capture: Value,
    mut create: Value,
) -> Result<PresetChange, String> {
    let (mut captured, _) = call(owner, client, "preset.capture", capture)?;
    create["settings"] = captured["settings"].take();
    preset_change(owner, client, "preset.create", create)
}

pub(crate) fn preset_create_task(
    owner: OwnerHandle,
    client: ClientId,
    capture: Value,
    create: Value,
) -> Task<Message> {
    owner_task(
        move || preset_create_now(&owner, client, capture, create),
        |result| Message::Preset(PresetMessage::Created(result.map(Box::new))),
    )
}

/// Read one chosen preset file as text, on the task's thread. A file larger than the importer
/// accepts is refused from its length before a byte is read, the read itself is bounded in case the
/// file grows meanwhile, and text that is not UTF-8 is refused rather than guessed at.
pub(crate) fn read_preset_file(path: &Path) -> Result<String, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let too_large = |length: u64| {
        format!(
            "{}: {name} is {length} bytes; a preset file is at most 1 MiB ({MAX_PRESET_BYTES} bytes)",
            ErrorKind::ResourceLimit.code()
        )
    };
    let unreadable = |error: std::io::Error| {
        format!(
            "{}: cannot read {name}: {error}",
            ErrorKind::FileAccess.code()
        )
    };
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let length = file.metadata().map_err(unreadable)?.len();
    if length > MAX_PRESET_BYTES as u64 {
        return Err(too_large(length));
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_PRESET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() > MAX_PRESET_BYTES {
        return Err(too_large(bytes.len() as u64));
    }
    String::from_utf8(bytes).map_err(|_| {
        format!(
            "{}: {name} is not UTF-8 text",
            ErrorKind::UnsupportedInput.code()
        )
    })
}

/// Import one preset file: read it here, send its text and name to `preset.import`, and list the
/// library. A `.cube` file goes by its path to `preset.import-lut`, which keeps its table. The
/// owner thread never touches the file.
pub(crate) fn preset_import_now(
    owner: &OwnerHandle,
    client: ClientId,
    path: &Path,
) -> Result<PresetChange, String> {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cube"))
    {
        return preset_change(
            owner,
            client,
            "preset.import-lut",
            json!({"path": path, "mutation": request()}),
        );
    }
    let content = read_preset_file(path)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    preset_change(
        owner,
        client,
        "preset.import",
        json!({"content": content, "file_name": file_name, "mutation": request()}),
    )
}

pub(crate) fn preset_import_task(
    owner: OwnerHandle,
    client: ClientId,
    path: PathBuf,
) -> Task<Message> {
    owner_task(
        move || preset_import_now(&owner, client, &path),
        |result| Message::Preset(PresetMessage::Imported(result.map(Box::new))),
    )
}

pub(crate) fn preset_delete_now(
    owner: &OwnerHandle,
    client: ClientId,
    id: &str,
) -> Result<PresetChange, String> {
    preset_change(
        owner,
        client,
        "preset.delete",
        json!({"preset_id": id, "mutation": request()}),
    )
}

pub(crate) fn preset_delete_task(
    owner: OwnerHandle,
    client: ClientId,
    id: String,
) -> Task<Message> {
    owner_task(
        move || preset_delete_now(&owner, client, &id),
        |result| Message::Preset(PresetMessage::Deleted(result.map(Box::new))),
    )
}

/// One imported preset's whole import report, as the text Copy puts on the clipboard.
pub(crate) fn preset_report_task(
    owner: OwnerHandle,
    client: ClientId,
    id: String,
) -> Task<Message> {
    owner_task(
        move || {
            let (read, _) = call(&owner, client, "preset.read", json!({"preset_id": id}))?;
            serde_json::to_string_pretty(&read["preset"]["report"])
                .map_err(|error| error.to_string())
        },
        |result| Message::Preset(PresetMessage::ReportRead(result)),
    )
}

/// Export one preset: `preset.export` writes the document, the native save dialog chooses where,
/// suggesting the document's own file name, and the file is written here once the dialog has
/// answered. Replacing an existing file is the dialog's own question; nothing is written without
/// it, and a cancelled dialog writes nothing.
pub(crate) fn preset_export_task(
    owner: OwnerHandle,
    client: ClientId,
    id: String,
) -> Task<Message> {
    owner_work(move || {
        let (exported, _) = call(&owner, client, "preset.export", json!({"preset_id": id}))?;
        let file_name = exported["file_name"]
            .as_str()
            .ok_or("preset.export returned no file name")?
            .to_owned();
        let content = exported["content"]
            .as_str()
            .ok_or("preset.export returned no content")?
            .to_owned();
        Ok::<_, String>((file_name, content))
    })
    .then(|exported| {
        Task::perform(
            async move {
                let (file_name, content) = exported?;
                let Some(file) = rfd::AsyncFileDialog::new()
                    .set_file_name(&file_name)
                    .add_filter("Luxforge preset", &["lfpreset"])
                    .save_file()
                    .await
                else {
                    return Ok(None);
                };
                std::fs::write(file.path(), content).map_err(|error| {
                    format!(
                        "{}: cannot write {}: {error}",
                        ErrorKind::FileAccess.code(),
                        file.file_name()
                    )
                })?;
                Ok(Some(file.file_name()))
            },
            |result| Message::Preset(PresetMessage::Exported(result)),
        )
    })
}

/// One host method as an evidence script names it, with the library listed after it when the
/// method is one of the library's own, exactly as the section refreshes after its own calls.
pub(crate) fn host_task(
    owner: OwnerHandle,
    client: ClientId,
    method: String,
    params: Value,
) -> Task<Message> {
    owner_task(
        move || {
            let (result, sequence) = call(&owner, client, &method, params)?;
            let (presets, sequence) = if is_library_event(&method) {
                let (presets, seen) = list_presets(&owner, client)?;
                (Some(presets), sequence.max(seen))
            } else {
                (None, sequence)
            };
            Ok(HostAnswer {
                method,
                result,
                presets,
                sequence,
            })
        },
        |result| Message::Evidence(EvidenceMessage::HostAnswered(result.map(Box::new))),
    )
}

pub(crate) fn older_task(
    owner: OwnerHandle,
    client: ClientId,
    asset_id: AssetId,
    before_sequence: u64,
) -> Task<Message> {
    owner_task(
        move || {
            let (page, _) = call(
                &owner,
                client,
                "history.list",
                json!({"asset_id":asset_id,"before_sequence":before_sequence,"limit":HISTORY_PAGE_SIZE}),
            )?;
            parse::<HistoryPage>(page)
        },
        |value| Message::History(HistoryMessage::OlderLoaded(value)),
    )
}

/// Merge one entry's row into the loaded page, newest first and bounded to one page: what a commit,
/// an undo, a redo and a restore of this desktop's own do in place of reading the page again, as
/// performance rule 7 asks.
pub(crate) fn merge_current_entry(history: &mut HistoryPage, entry: HistoryRow) {
    history.entries.retain(|existing| existing.id != entry.id);
    let position = history
        .entries
        .partition_point(|existing| existing.sequence > entry.sequence);
    history.entries.insert(position, entry);
    history.entries.truncate(HISTORY_PAGE_SIZE);
    history.next_before_sequence = (history.entries.len() == HISTORY_PAGE_SIZE)
        .then(|| history.entries.last().expect("page is not empty").sequence);
}

#[cfg(test)]
mod tests {
    #[test]
    fn preview_fit_without_bounds_is_an_explicit_refusal() {
        let (opened, _) = Opened::new();
        let request = PreviewRequest::new(opened.client, opened.asset.clone());
        let error = Drawn {
            proxy: None,
            gpu: super::super::gpu_preview::GpuAsk::Fit,
        }
        .request(request)
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(error.detail, "a GPU Fit preview requires display bounds");
        opened.finish();
    }

    use super::*;
    use crate::app::testing::entry;

    /// A real owner with the S0 fixture imported, and the refresh the open task reads for it.
    struct Opened {
        owner: OwnerHandle,
        join: std::thread::JoinHandle<()>,
        catalog: PathBuf,
        client: ClientId,
        asset: AssetId,
        refresh: Refresh,
    }

    impl Opened {
        /// The plain calls [`import_task`] runs, with the calls of its refresh recorded.
        fn new() -> (Self, Vec<String>) {
            let catalog = std::env::temp_dir().join(format!(
                "luxforge-refresh-scope-{}-{}.sqlite",
                std::process::id(),
                REQUEST_NUMBER.fetch_add(1, Ordering::Relaxed)
            ));
            let (owner, join) = OwnerHandle::start(&catalog).unwrap();
            let client = owner.register();
            let fixture =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg");
            let asset = crate::app::testing::import_and_adopt(&owner, client, &fixture);
            owner_calls::take();
            let refresh = refresh(&owner, client, asset.clone(), Scope::Open, None).unwrap();
            let calls = owner_calls::take();
            let opened = Self {
                owner,
                join,
                catalog,
                client,
                asset,
                refresh,
            };
            (opened, calls)
        }

        /// One command of the desktop's own, as [`state_task`] runs it, and the owner calls it made.
        fn command(&mut self, method: &str, mut params: Value) -> Vec<String> {
            params["asset_id"] = json!(self.asset);
            params["mutation"] = json!(mutation(self.refresh.state.revision));
            owner_calls::take();
            self.refresh = command_now(
                &self.owner,
                self.client,
                self.asset.clone(),
                method,
                params,
                None,
            )
            .unwrap_or_else(|error| panic!("{method}: {error}"));
            owner_calls::take()
        }

        fn finish(self) {
            self.owner.stop();
            self.join.join().unwrap();
            std::fs::remove_file(self.catalog).unwrap();
        }
    }

    #[test]
    fn comparison_prepares_before_and_the_restored_historical_entry() {
        let (mut opened, _) = Opened::new();
        let original = opened.refresh.state.current_entry.id.clone();
        opened.command("edit.transform", json!({"transform": "rotate-left"}));
        let historical = opened.refresh.state.current_entry.id.clone();
        opened.command("edit.transform", json!({"transform": "rotate-right"}));
        call(
            &opened.owner,
            opened.client,
            "preview.select",
            json!({"asset_id": opened.asset, "entry_id": historical}),
        )
        .unwrap();
        for (enabled, expected) in [(true, original), (false, historical)] {
            let (mut answer, _) = call(
                &opened.owner,
                opened.client,
                "preview.compare",
                json!({"asset_id": opened.asset, "enabled": enabled}),
            )
            .unwrap();
            let session = parse(answer["session"].take()).unwrap();
            let payload = comparison_preview_now(
                &opened.owner,
                opened.client,
                opened.asset.clone(),
                session,
                None,
            )
            .unwrap();
            assert_eq!(payload.job.evaluation.entry().id, expected);
            assert_eq!(
                payload.session.preview.selected_entry(&opened.asset),
                Some(&expected)
            );
        }
        opened.finish();
    }

    /// The owner calls each completion path makes, counted at the call helper: a commit reads only
    /// what its panels show and one preview job, undo, redo and restore add the lineage, and only
    /// the open reads the page, the versions and the Original — which it finds on that page.
    #[test]
    fn a_commit_an_undo_and_a_restore_read_back_only_what_they_changed() {
        let (mut opened, open) = Opened::new();
        assert_eq!(
            open,
            [
                "asset.state",
                "history.list",
                "version.list",
                "history.lineage",
                "session.state",
                "recipe.describe",
                "mask.list",
                "preview_job",
                "source.inspect",
            ],
            "an open finds the Original on the page it read"
        );
        let original = opened.refresh.state.current_entry.id.clone();
        assert_eq!(opened.refresh.original, Some(original.clone()));

        let commit = opened.command("edit.transform", json!({"transform": "rotate-left"}));
        assert_eq!(
            commit,
            [
                "edit.transform",
                "asset.state",
                "session.state",
                "recipe.describe",
                "mask.list",
                "preview_job",
            ]
        );
        let refreshed = &opened.refresh;
        assert!(refreshed.history.is_none() && refreshed.versions.is_none());
        assert!(refreshed.lineage.is_none() && refreshed.original.is_none());
        assert_eq!(
            refreshed.job.evaluation.entry().id,
            refreshed.state.current_entry.id
        );
        assert_eq!(refreshed.recipe.entry_id, refreshed.state.current_entry.id);

        let navigated = [
            "asset.state",
            "history.lineage",
            "session.state",
            "recipe.describe",
            "mask.list",
            "preview_job",
        ];
        let undo = opened.command("history.undo", json!({}));
        assert_eq!(undo[0], "history.undo");
        assert_eq!(undo[1..], navigated);
        assert_eq!(opened.refresh.state.current_entry.id, original);
        let redo = opened.command("history.redo", json!({}));
        assert_eq!(redo[0], "history.redo");
        assert_eq!(redo[1..], navigated);
        let restore = opened.command("history.restore", json!({"entry_id": original}));
        assert_eq!(restore[0], "history.restore");
        assert_eq!(restore[1..], navigated);
        let lineage = opened
            .refresh
            .lineage
            .as_ref()
            .expect("a restore reads the lineage");
        assert_eq!(
            lineage.steps[0].entry_id,
            opened.refresh.state.current_entry.id
        );
        opened.finish();
    }

    /// The event sync reads back only changes to the photograph on screen that it does not already
    /// hold. Against a real owner with two photographs: another client's import of a second one and
    /// its edit there cost the poll nothing past `events.since` — no refresh and no preview job —
    /// and neither does the open photograph's own import event, whose revision the desktop holds.
    /// An edit to the open photograph is read back, and read again from the same cursor once the
    /// desktop holds its revision, it is skipped. A version named on the open photograph moves no
    /// revision and is still read back.
    #[test]
    fn the_event_sync_reads_back_only_the_open_photographs_changes_it_does_not_hold() {
        let (opened, _) = Opened::new();
        let agent = opened.owner.register();
        let other = crate::app::testing::import_and_adopt(
            &opened.owner,
            agent,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-2.jpg"),
        );
        assert_ne!(other, opened.asset);
        call(
            &opened.owner,
            agent,
            "edit.transform",
            json!({"asset_id": other, "mutation": mutation(0), "transform": "rotate-left"}),
        )
        .unwrap();
        let held = opened.refresh.state.revision;
        let poll = |after: u64, held: u64| {
            owner_calls::take();
            let polled = sync_now(
                &opened.owner,
                opened.client,
                Some((opened.asset.clone(), held)),
                after,
                &[],
                None,
            )
            .expect("the poll answers");
            (polled, owner_calls::take())
        };
        let (polled, calls) = poll(0, held);
        assert!(
            polled.refresh.is_none(),
            "another photo's import and edit read nothing back"
        );
        assert_eq!(calls, ["events.since"], "and plan no preview job");
        assert!(
            polled.moved.assets.contains(&other) && !polled.moved.all,
            "but the edited photo is named as moved, for its cached previews"
        );
        let cursor = polled.sequence;

        call(
            &opened.owner,
            agent,
            "edit.transform",
            json!({"asset_id": opened.asset, "mutation": mutation(held), "transform": "rotate-right"}),
        )
        .unwrap();
        let (polled, calls) = poll(cursor, held);
        let refresh = polled.refresh.expect("the open photo's edit is read back");
        assert_eq!(refresh.state.revision, held + 1);
        assert!(calls.contains(&"preview_job".to_owned()));
        let (again, calls) = poll(cursor, held + 1);
        assert!(
            again.refresh.is_none(),
            "the same event is skipped once its revision is held"
        );
        assert_eq!(calls, ["events.since"]);

        call(
            &opened.owner,
            agent,
            "version.create",
            json!({"asset_id": opened.asset, "name": "Kept", "mutation": request()}),
        )
        .unwrap();
        let (polled, _) = poll(again.sequence, held + 1);
        assert_eq!(
            polled.moved,
            MovedPhotos::default(),
            "a version moves no photo's entry"
        );
        let versions = polled
            .refresh
            .expect("a version is read back")
            .versions
            .expect("with the versions");
        assert_eq!(versions.len(), 1);
        opened.finish();
    }

    /// A commit is merged on the desktop only when the state read is the one the commit left: when
    /// another client's commit landed in between, the refresh reads what an event from elsewhere
    /// reads, page and lineage included, so no entry goes missing from the loaded page.
    #[test]
    fn a_commit_overtaken_by_another_clients_reads_the_page() {
        let (opened, _) = Opened::new();
        let agent = opened.owner.register();
        let answered = opened.refresh.state.revision;
        call(
            &opened.owner,
            agent,
            "edit.transform",
            json!({"asset_id": opened.asset, "mutation": mutation(answered),
                   "transform": "rotate-right"}),
        )
        .unwrap();
        owner_calls::take();
        let read = refresh(
            &opened.owner,
            opened.client,
            opened.asset.clone(),
            Scope::Commit(answered),
            None,
        )
        .unwrap();
        assert_eq!(
            owner_calls::take(),
            [
                "asset.state",
                "history.list",
                "version.list",
                "history.lineage",
                "session.state",
                "recipe.describe",
                "mask.list",
                "preview_job",
            ]
        );
        assert_eq!(read.history.expect("the page").entries.len(), 2);
        assert!(
            read.original.is_none(),
            "the Original is read once, at open"
        );
        opened.finish();
    }

    /// The desktop through its own update, against a real owner: the poll's event cursor advances
    /// only past events a poll read. Another client's change that lands between two of the
    /// desktop's own calls — a version named, which moves no revision and so conflicts with nothing
    /// — is answered past by every response after it, and it still reaches the next poll, which
    /// reads it and the versions back. The desktop's own import and commits are read and skipped,
    /// and no answer moves the cursor backwards.
    #[test]
    fn the_event_sequence_advances_only_past_events_a_poll_read() {
        use crate::app::{Editor, message::Message, testing};
        let (mut editor, catalog) = testing::boot();
        let (owner, client) = (editor.owner.clone(), editor.client);
        let agent = owner.register();
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg");
        let opened = import_now(
            &owner,
            client,
            &fixture,
            0,
            &OpenGuard::default(),
            None,
            None,
        )
        .expect("the import opens");
        let asset = opened.state.asset.id.clone();
        let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(opened)))));
        assert_eq!(editor.sync.sequence, 0, "an open reads no event");
        let mut cursor = editor.sync.sequence;
        let mut poll = |editor: &mut Editor| {
            let own = editor.sync.own_requests.iter().cloned().collect::<Vec<_>>();
            let revision = editor.document.state.as_ref().expect("a photo").revision;
            let polled = sync_now(
                &owner,
                client,
                Some((asset.clone(), revision)),
                editor.sync.sequence,
                &own,
                None,
            )
            .expect("the poll answers");
            let result = (polled.refresh.is_some(), polled.own.len());
            let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(polled))));
            assert!(editor.sync.sequence >= cursor, "never backwards");
            cursor = editor.sync.sequence;
            result
        };
        assert_eq!(
            poll(&mut editor),
            (false, 2),
            "the desktop's own import, its Develop's change and its job's end, is read and costs \
             nothing"
        );
        let caught_up = editor.sync.sequence;

        let command = |editor: &mut Editor, transform: &str| {
            let revision = editor.document.state.as_ref().unwrap().revision;
            let refreshed = command_now(
                &editor.owner,
                client,
                asset.clone(),
                "edit.transform",
                json!({"asset_id": asset, "mutation": mutation(revision), "transform": transform}),
                None,
            )
            .expect("the command commits");
            let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(
                refreshed,
            )))));
        };
        command(&mut editor, "rotate-left");
        call(
            &owner,
            agent,
            "version.create",
            json!({"asset_id": asset, "name": "Keep", "mutation": request()}),
        )
        .unwrap();
        command(&mut editor, "rotate-right");
        assert_eq!(
            editor.sync.sequence, caught_up,
            "the commits' answers, which count the agent's event, move no cursor"
        );
        assert!(
            editor.document.versions.is_empty(),
            "no read so far saw the version"
        );

        assert_eq!(
            poll(&mut editor),
            (true, 2),
            "the agent's event is read back; the two commits are skipped"
        );
        assert_eq!(
            editor
                .document
                .versions
                .iter()
                .map(|version| version.name.as_str())
                .collect::<Vec<_>>(),
            ["Keep"],
            "the version named between the two commits reached the screen"
        );
        assert_eq!(editor.sync.sequence, caught_up + 3);
        assert!(
            editor.sync.own_requests.is_empty(),
            "every skipped event is forgotten"
        );
        assert_eq!(
            poll(&mut editor),
            (false, 0),
            "and the next poll reads nothing"
        );

        // An answer read at an older sequence never moves the cursor back.
        let stale = SyncResult {
            sequence: caught_up,
            refresh: None,
            presets: None,
            capabilities: false,
            flags: false,
            preferences: false,
            themes: false,
            library: None,
            usage: false,
            updates: false,
            sessions: false,
            module_layout: false,
            index_watch: false,
            own: Vec::new(),
            moved: Default::default(),
        };
        let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(stale))));
        assert_eq!(editor.sync.sequence, caught_up + 3);
        testing::finish(editor, catalog);
    }

    /// Each import claims the guard with its job: a newer one is handed the older job to cancel,
    /// which is what ends the older task's wait, while a job both share — the same file opened
    /// again — is never cancelled from under the newer, and an older import displaces nothing.
    #[test]
    fn a_newer_open_names_the_older_import_job_to_cancel_and_keeps_a_shared_one() {
        let guard = OpenGuard::default();
        assert_eq!(guard.claim(1, "job-a"), None);
        assert_eq!(guard.claim(2, "job-b").as_deref(), Some("job-a"));
        assert_eq!(guard.claim(1, "job-c"), None, "an older import is late");
        assert!(guard.shared_with_newer(1, "job-b") && !guard.shared_with_newer(1, "job-a"));
        assert_eq!(guard.claim(3, "job-b"), None, "the same job is kept");
        assert!(guard.shared_with_newer(2, "job-b"));
        assert!(
            !guard.shared_with_newer(3, "job-b"),
            "nothing newer holds it"
        );
    }

    #[test]
    fn current_entry_merge_is_newest_first_and_bounded() {
        let asset = AssetId::new();
        let row = |sequence: u64| HistoryRow::from(&entry(&asset, sequence, None));
        let mut history = HistoryPage {
            entries: (0..HISTORY_PAGE_SIZE as u64).rev().map(row).collect(),
            next_before_sequence: None,
        };
        merge_current_entry(&mut history, row(HISTORY_PAGE_SIZE as u64));
        assert_eq!(history.entries.len(), HISTORY_PAGE_SIZE);
        assert_eq!(history.entries[0].sequence, HISTORY_PAGE_SIZE as u64);
        assert_eq!(history.entries.last().unwrap().sequence, 1);
        assert_eq!(history.next_before_sequence, Some(1));
    }

    /// A refused preview waits for what its refusal's kind, preparation and data name, and only
    /// that: both full source queues wait for room whatever their message says, and a message that
    /// merely reads like a full queue, with no data behind it, is a failure.
    #[test]
    fn a_refused_preview_waits_for_what_its_code_and_data_name() {
        for full in [
            luxforge_core::Error::source_queue_full("source preparation queue is full"),
            luxforge_core::Error::source_queue_full(
                "RAW mosaic queue is full; retry after the active development",
            ),
            luxforge_core::Error::source_queue_full("a reworded refusal"),
        ] {
            assert_eq!(preview_wait(&full), Ok(PreviewWait::Room), "{full}");
        }
        let job = JobId::new();
        let preparing = luxforge_core::Error::preparation_required("prepare the original")
            .with_preparation(luxforge_core::Preparation::Queued(job.clone()));
        assert_eq!(
            preview_wait(&preparing),
            Ok(PreviewWait::Preparation(job.to_string()))
        );

        let text_only = luxforge_core::Error::resource_limit("source preparation queue is full");
        assert_eq!(
            preview_wait(&text_only),
            Err("resource-limit: source preparation queue is full".into())
        );
        let other = luxforge_core::Error::resource_limit("the export lane is full");
        assert!(preview_wait(&other).is_err());
    }

    /// The Rust-only entry points keep what the wire answer's error object carries.
    #[test]
    fn a_core_error_keeps_its_data_and_job_as_a_call_error() {
        let refusal = CallError::from(luxforge_core::Error::unavailable_effect("test.effect", &[]));
        assert_eq!(refusal.code, "incompatible");
        assert_eq!(refusal.message, "unavailable effect test.effect");
        assert_eq!(refusal.data, Some(json!({"effect_id": "test.effect"})));
        let job = JobId::new();
        let waiting = CallError::from(
            luxforge_core::Error::preparation_required("prepare the original")
                .with_preparation(luxforge_core::Preparation::Queued(job.clone())),
        );
        assert_eq!(waiting.job_id, Some(job.to_string()));
    }
}

/// How long the desktop's owner calls took, per method, from the call to its answer on the
/// calling thread: for an evidence run's last event ([`call_latency::record`], [`call_latency::report`]).
pub(crate) mod call_latency {
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        sync::{Mutex, PoisonError},
        time::Duration,
    };

    #[derive(Default)]
    struct Calls {
        count: u64,
        total_ms: f64,
        longest_ms: f64,
        over_50ms: u64,
    }

    /// Per method, at most the registry's methods' worth of entries.
    static CALLS: Mutex<BTreeMap<String, Calls>> = Mutex::new(BTreeMap::new());

    pub(crate) fn record(method: &str, took: Duration) {
        let ms = took.as_secs_f64() * 1000.0;
        let mut calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = match calls.get_mut(method) {
            Some(entry) => entry,
            None => calls.entry(method.to_owned()).or_default(),
        };
        entry.count += 1;
        entry.total_ms += ms;
        entry.longest_ms = entry.longest_ms.max(ms);
        entry.over_50ms += u64::from(ms > 50.0);
    }

    /// How many calls each method has had, which an export's evidence records to show the
    /// requests its gestures made.
    pub(crate) fn counts() -> Value {
        let calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
        Value::Object(
            calls
                .iter()
                .map(|(method, calls)| (method.clone(), json!(calls.count)))
                .collect(),
        )
    }

    /// Each method's count, mean, longest and calls over 50 ms.
    pub(crate) fn report() -> Value {
        let calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
        Value::Object(
            calls
                .iter()
                .map(|(method, calls)| {
                    (
                        method.clone(),
                        json!({
                            "count": calls.count,
                            "mean_ms": calls.total_ms / calls.count.max(1) as f64,
                            "longest_ms": calls.longest_ms,
                            "over_50ms": calls.over_50ms,
                        }),
                    )
                })
                .collect(),
        )
    }
}

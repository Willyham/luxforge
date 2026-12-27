//! The library lane on the owner: its worker ([`LibraryLane`], its thread started on the lane's
//! first job), the jobs it runs and what they post back, and the handlers of `pick.*`, `folder.*`,
//! `asset.move`, `asset.send-back`, `asset.remove`, `asset.restore`, `collection.*`, `library.*`,
//! `catalog.empty-removed`, `source.check`, `source.missing`, `source.find`, `source.locate`,
//! `source.relink`, `batch.*` and `catalog.info` (`crate::catalog_types::api`). The library itself
//! is `crate::library`.
//!
//! One file per family of methods beside this one: `picks.rs` (`pick.*`), `journal.rs`
//! (`library.*`), `organize.rs` (`folder.*`, `asset.move`, `collection.*`), `sources.rs`
//! (`source.check`, `source.locate`), `missing.rs` (`source.missing`, `source.find`,
//! `source.relink`), `remove.rs` (`asset.remove`, `asset.restore`, `catalog.empty-removed`)
//! and `info.rs` (`catalog.info`). Every
//! method that changes the library records it through [`change`], which runs the journal in one
//! catalog transaction and announces the change it recorded as one event.

mod info;
mod journal;
#[cfg(test)]
mod journal_tests;
mod picks;

// Catalog folders and collections: `folder.*`, `asset.move`, `collection.*`.
#[cfg(test)]
mod catalog_folder_tests;
pub(in crate::api) mod organize;

// Availability and Locate: `source.check`, `source.locate`.
#[cfg(test)]
mod locate_tests;
pub(in crate::api) mod sources;
#[cfg(test)]
mod worker_tests;

// Developing picks: `pick.plan`, `pick.develop`, `asset.send-back`.
pub(in crate::api) mod develop;
#[cfg(test)]
mod develop_picks_tests;
#[cfg(test)]
mod durable_requests_tests;
/// Opening a file as every client does — develop, prepare, adopt — for the core's tests.
#[cfg(test)]
pub(in crate::api) mod opening;

// Resolving missing originals: `source.missing`, `source.find`, `source.relink`.
pub(in crate::api) mod missing;
#[cfg(test)]
mod resolve_missing_tests;

// Removing: `asset.remove`, `asset.restore`, `catalog.empty-removed`.
pub(in crate::api) mod remove;
#[cfg(test)]
mod remove_tests;

// Batch settings and export: `batch.apply-settings`, `batch.export`.
pub(in crate::api) mod batch;
#[cfg(test)]
mod batch_tests;

pub(in crate::api) use info::catalog_info;
pub(in crate::api) use journal::{library_inspect, library_journal, library_redo, library_undo};
pub(in crate::api) use picks::{pick_list, pick_set};

use super::{Call, ClientId, Owner, catalog::Poster};
use crate::{
    Error, JobId,
    activity::ActivityBoard,
    api::announce_once,
    catalog_types::{LibraryAnswer, ViewItem},
    library::journal::{self as library_journal, Outcome, Request},
};
use rusqlite::Transaction;
use std::sync::Arc;

// The lane's worker.
use super::catalog::CatalogMessage;
use crate::{
    AssetId, JobStatus,
    activity::ActivitySpec,
    api::Origin,
    catalog_types::{JobStarted, jobs::CatalogJob},
    jobs::{CatalogOpened, JobControl, Jobs, LANE_QUEUE, Output},
    library::{locate::Phase, worker},
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    panic::{self, AssertUnwindSafe},
    sync::mpsc::SyncSender,
};

/// What the lane's worker runs for one job, off the owner: everything the job needs, moved to the
/// worker, given the job's [`JobContext`]. It answers the owner's half.
pub(super) type Work = Box<dyn FnOnce(&JobContext<'_>) -> Commit + Send>;

/// What a job's work is given on the worker: its control (its cancel flag and the activity it
/// publishes to), where a test may hold it, and a way to commit part of its result as it goes.
pub(super) struct JobContext<'a> {
    pub control: &'a JobControl,
    /// The same control, to share with a thread that wakes the job as its answer is ready.
    shared: &'a Arc<JobControl>,
    job_id: &'a JobId,
    hold: Option<&'a Hold>,
    poster: &'a Poster,
    lane: LaneKind,
}

impl JobContext<'_> {
    /// The job's control, for another thread to wake the job with
    /// ([`JobControl::wake_waiters`]) once what the job waits for has arrived.
    pub(super) fn shared_control(&self) -> Arc<JobControl> {
        self.shared.clone()
    }

    /// The job this work belongs to, for an owner's half that records against it.
    pub(super) fn job_id(&self) -> &JobId {
        self.job_id
    }

    /// Let a test hold the job as it reaches `phase`; nothing otherwise.
    pub(super) fn pause(&self, phase: Phase) {
        if let Some(hold) = self.hold {
            hold(phase);
        }
    }

    /// Reconcile a file already made visible. Cancellation cannot erase a publication fact;
    /// this carries no catalog mutation and therefore does not bypass the ordinary commit gate.
    pub(super) fn published(&self, origin: Origin, error: Option<Error>) {
        self.poster
            .post(self.lane.message(LibraryMessage::Published {
                job_id: self.job_id.clone(),
                origin,
                error,
            }));
    }

    /// Run `commit` on the owner now, before the job ends, and answer what it answered: a job that
    /// commits in batches, as a Develop does, keeps every batch it committed whatever happens to
    /// the rest. The worker waits for the owner, which runs the commit between two messages and
    /// records what it announced. A job cancelled by then commits nothing and answers `cancelled`,
    /// as does a job whose owner has stopped.
    pub(super) fn commit(&self, commit: Commit) -> Result<Value, Error> {
        self.control.checkpoint()?;
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.poster.post(self.lane.message(LibraryMessage::Partial {
            job_id: self.job_id.clone(),
            commit,
            reply,
        }));
        answer
            .recv()
            .unwrap_or_else(|_| Err(self.control.cancelled_error()))
    }
}

/// The owner's half of a job: it records what the worker found and answers the job's result, which
/// `job.read` reads.
pub(super) type Commit = Box<dyn FnOnce(&mut Owner) -> Result<Value, Error> + Send>;

/// What the worker calls as a job reaches each [`Phase`]; only a test sets one, to hold a job there.
pub(super) type Hold = Arc<dyn Fn(Phase) + Send + Sync>;

/// A job for the lane: its identity, its kind, what the activity board says of it, the request that
/// started it and its work.
pub(super) struct Task {
    pub job_id: JobId,
    pub job: &'static CatalogJob,
    pub asset_id: Option<AssetId>,
    /// The board's second line, such as the file being verified.
    pub detail: Option<String>,
    pub origin: Origin,
    pub work: Work,
}

/// A job waiting for the worker.
struct Queued {
    job_id: JobId,
    control: Arc<JobControl>,
    activity: ActivitySpec,
    work: Work,
}

/// A job handed to the worker.
struct Dispatch {
    job_id: JobId,
    control: Arc<JobControl>,
    work: Work,
    hold: Option<Hold>,
}

/// Which of the owner's lanes of this shape a [`LibraryLane`] is: the library lane; the merge lane
/// (`super::merge`), which runs one merge or preparing merge preview at a time with at most one
/// waiting; or the merge preview lane, which draws merge previews again from their retained proxies
/// (`merge.preview-update`), so an update never waits behind a merge. Each has its own worker
/// thread and its own [`CatalogMessage`] variant, and the same job machinery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LaneKind {
    Library,
    Merge,
    Preview,
}

impl LaneKind {
    fn thread(self) -> &'static str {
        match self {
            Self::Library => "luxforge-library",
            Self::Merge => "luxforge-merge",
            Self::Preview => "luxforge-merge-preview",
        }
    }

    /// How many jobs may wait behind the running one.
    fn waiting(self) -> usize {
        match self {
            Self::Library => LANE_QUEUE,
            Self::Merge => super::merge::MERGE_QUEUE,
            Self::Preview => super::merge::PREVIEW_QUEUE,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::Merge => "merge",
            Self::Preview => "merge preview",
        }
    }

    /// `message` as this lane's worker posts it to the owner.
    pub(super) fn message(self, message: LibraryMessage) -> CatalogMessage {
        match self {
            Self::Library => CatalogMessage::Library(message),
            Self::Merge => CatalogMessage::Merge(message),
            Self::Preview => CatalogMessage::MergePreview(message),
        }
    }

    /// This lane's state on `owner`.
    fn of(self, owner: &mut Owner) -> &mut LibraryLane {
        match self {
            Self::Library => &mut owner.catalog.library,
            Self::Merge => &mut owner.catalog.merge.lane,
            Self::Preview => &mut owner.catalog.merge.updates,
        }
    }
}

/// The library lane's state on the owner: one worker thread, started on the lane's first job, that
/// runs one job at a time while at most [`LANE_QUEUE`] wait, and blocks on its channel while idle.
/// What it finds comes back as [`LibraryMessage::Done`], which the owner commits. The merge lane is
/// one too ([`LaneKind::Merge`]).
pub(super) struct LibraryLane {
    kind: LaneKind,
    poster: Poster,
    board: Arc<ActivityBoard>,
    waiting: VecDeque<Queued>,
    running: Option<(JobId, Arc<JobControl>)>,
    /// The worker's one-slot channel; it is sent to only while the worker is idle.
    worker: Option<SyncSender<Dispatch>>,
    hold: Option<Hold>,
    // Resolving missing originals: the files finished finds verified, which
    // `source.relink` commits.
    verified: crate::library::missing::Verifications,
    /// Worker-start failures returned while dispatching; recorded before the owner answers.
    endings: Vec<(JobId, Error)>,
    /// A visible publication failure wins over cancellation that arrives after the file appeared.
    publication_failure: Option<(JobId, Error)>,
    #[cfg(test)]
    start_failure: Option<Error>,
}

/// What the library lane's worker posts back.
pub(super) enum LibraryMessage {
    /// A file already exists on disk, whether or not its durability was confirmed.
    Published {
        job_id: JobId,
        origin: Origin,
        error: Option<Error>,
    },
    /// The worker finished a job's work: the owner runs its commit and records the result.
    Done { job_id: JobId, commit: Commit },
    /// The running job commits part of its result now and waits for the answer
    /// ([`JobContext::commit`]).
    Partial {
        job_id: JobId,
        commit: Commit,
        reply: SyncSender<Result<Value, Error>>,
    },
    /// Hold every job dispatched from now on at each phase it reaches, or stop holding them.
    #[cfg(test)]
    Hold(Option<Hold>),
    /// Run this on the owner, between messages, as a test arranges the catalog.
    #[cfg(any(test, feature = "test-holds"))]
    Run(Box<dyn FnOnce(&mut Owner) + Send>),
}

impl LibraryLane {
    pub(super) fn new(poster: Poster, board: Arc<ActivityBoard>) -> Self {
        Self::of_kind(LaneKind::Library, poster, board)
    }

    pub(super) fn of_kind(kind: LaneKind, poster: Poster, board: Arc<ActivityBoard>) -> Self {
        Self {
            kind,
            poster,
            board,
            waiting: VecDeque::new(),
            running: None,
            worker: None,
            hold: None,
            verified: Default::default(),
            endings: Vec::new(),
            publication_failure: None,
            #[cfg(test)]
            start_failure: None,
        }
    }

    /// Open `task` as a `queued` catalog job and start it once the worker is idle, answering the
    /// start as the method does. Refused with `resource-limit`, opening nothing, when
    /// [`LANE_QUEUE`] jobs (one, on the merge lane) already wait behind a running one.
    pub(super) fn queue(&mut self, jobs: &mut Jobs, task: Task) -> Result<JobStarted, Error> {
        if self.is_full() {
            let waiting = self.kind.waiting();
            let jobs = if waiting == 1 { "job" } else { "jobs" };
            return Err(Error::resource_limit(format!(
                "{waiting} {jobs} already wait for the {} lane",
                self.kind.name()
            )));
        }
        let job_id = task.job_id.clone();
        let queued = self.open(jobs, task);
        self.waiting.push_back(queued);
        self.dispatch(jobs);
        let status = jobs
            .read(&job_id)
            .map_or(JobStatus::Queued, |record| record.status);
        Ok(JobStarted {
            job_id,
            status,
            deduplicated: false,
        })
    }

    /// Queue `task` straight behind `after`, a job of this lane's that it continues (a merge or an
    /// update of a merge preview still preparing), outside the waiting bound: it is the same work
    /// carried on, never a request of its own. Behind the running job when `after` is not waiting.
    pub(super) fn queue_after(&mut self, jobs: &mut Jobs, task: Task, after: &JobId) -> JobStarted {
        let job_id = task.job_id.clone();
        let at = self
            .waiting
            .iter()
            .position(|queued| queued.job_id == *after)
            .map_or(0, |at| at + 1);
        let queued = self.open(jobs, task);
        self.waiting.insert(at, queued);
        self.dispatch(jobs);
        let status = jobs
            .read(&job_id)
            .map_or(JobStatus::Queued, |record| record.status);
        JobStarted {
            job_id,
            status,
            deduplicated: false,
        }
    }

    /// Open `task` as a `queued` catalog job, for the waiting queue.
    fn open(&self, jobs: &mut Jobs, task: Task) -> Queued {
        let Task {
            job_id,
            job,
            asset_id,
            detail,
            origin,
            work,
        } = task;
        let control = JobControl::new();
        jobs.open_catalog(CatalogOpened {
            job_id: job_id.clone(),
            kind: job.kind,
            asset_id: asset_id.clone(),
            origin: Some(origin),
            control: control.clone(),
        });
        Queued {
            job_id: job_id.clone(),
            control,
            activity: ActivitySpec {
                kind: job.activity,
                label: job.label,
                detail,
                asset_id,
                job_id: Some(job_id.to_string()),
            },
            work,
        }
    }

    /// Whether a job queued now would be refused: one runs and as many as may wait already do.
    pub(super) fn is_full(&self) -> bool {
        self.running.is_some() && self.waiting.len() >= self.kind.waiting()
    }

    /// Record a job whose answer is already known — a retry's, which its first attempt recorded —
    /// as finished at once, so the retry is answered as the first attempt was: a job to read.
    pub(super) fn answered(
        jobs: &mut Jobs,
        job: &'static CatalogJob,
        asset_id: Option<AssetId>,
        origin: Origin,
        answer: Value,
    ) -> JobStarted {
        let job_id = JobId::new();
        jobs.open_catalog(CatalogOpened {
            job_id: job_id.clone(),
            kind: job.kind,
            asset_id,
            origin: Some(origin),
            control: JobControl::new(),
        });
        // A retry's answer is not a second operation: it records no usage event.
        jobs.forget_usage(&job_id);
        jobs.finish(&job_id, Ok(Output::Value(answer)));
        JobStarted {
            job_id,
            status: JobStatus::Ready,
            deduplicated: true,
        }
    }

    /// [`Self::answered`] for a request whose first attempt ended without a result: the retry is
    /// answered as a finished job with that error, as `job.read` reads it.
    pub(super) fn ended(
        jobs: &mut Jobs,
        job: &'static CatalogJob,
        origin: Origin,
        error: Error,
    ) -> JobStarted {
        let job_id = JobId::new();
        jobs.open_catalog(CatalogOpened {
            job_id: job_id.clone(),
            kind: job.kind,
            asset_id: None,
            origin: Some(origin),
            control: JobControl::new(),
        });
        jobs.finish(&job_id, Err(error));
        let status = jobs
            .read(&job_id)
            .map_or(JobStatus::Failed, |record| record.status);
        JobStarted {
            job_id,
            status,
            deduplicated: true,
        }
    }

    /// Hand the next waiting job to the worker when it is idle, starting its thread on first use.
    fn dispatch(&mut self, jobs: &mut Jobs) {
        while self.running.is_none() {
            let Some(queued) = self.waiting.pop_front() else {
                return;
            };
            let sender = match self.worker() {
                Ok(sender) => sender,
                Err(error) => {
                    self.endings.push((queued.job_id.clone(), error.clone()));
                    jobs.finish(&queued.job_id, Err(error));
                    continue;
                }
            };
            jobs.start(&queued.job_id);
            queued
                .control
                .begin_activity(self.board.begin(queued.activity));
            let dispatch = Dispatch {
                job_id: queued.job_id.clone(),
                control: queued.control.clone(),
                work: queued.work,
                hold: self.hold.clone(),
            };
            // The worker is idle, so its one-slot channel is empty and this never blocks.
            if sender.send(dispatch).is_err() {
                self.worker = None;
                let error = Error::internal(format!("the {} lane stopped", self.kind.name()));
                self.endings.push((queued.job_id.clone(), error.clone()));
                jobs.finish(&queued.job_id, Err(error));
                continue;
            }
            self.running = Some((queued.job_id, queued.control));
        }
    }

    /// The worker's channel, its thread started on first use.
    fn worker(&mut self) -> Result<SyncSender<Dispatch>, Error> {
        #[cfg(test)]
        if let Some(error) = self.start_failure.take() {
            return Err(error);
        }
        if let Some(sender) = &self.worker {
            return Ok(sender.clone());
        }
        let poster = self.poster.clone();
        let kind = self.kind;
        let sender = worker::start(kind.thread(), move |dispatch| run(dispatch, &poster, kind))?;
        self.worker = Some(sender.clone());
        Ok(sender)
    }

    /// Catalog jobs belong to no client, so a client leaving changes nothing here.
    pub(super) fn disconnect(&mut self, _: ClientId) {}

    /// `job.cancel` cancelled one of this lane's jobs in the job table: a waiting one, which the
    /// table has already finished, leaves the queue, answering true; a running one stops at its
    /// next checkpoint, and a result that arrives after the cancel is not committed.
    fn unqueue(&mut self, job_id: &JobId) -> bool {
        let waiting = self.waiting.len();
        self.waiting.retain(|queued| queued.job_id != *job_id);
        self.waiting.len() != waiting
    }

    /// Whether `job_id` is this lane's, waiting or running: a job a client may block on until it
    /// ends ([`OwnerHandle::wait_source`](crate::api::OwnerHandle::wait_source)).
    pub(super) fn holds(&self, job_id: &JobId) -> bool {
        self.running
            .as_ref()
            .is_some_and(|(running, _)| running == job_id)
            || self.waiting.iter().any(|queued| queued.job_id == *job_id)
    }

    /// Stop as the owner stops: the running job is cancelled and the worker's channel closed, so
    /// the thread ends at its job's next checkpoint. It is not waited for, since its last post may
    /// be waiting for room in the owner's channel, which the owner drops after the lanes stop.
    pub(super) fn shutdown(self) {
        if let Some((_, control)) = &self.running {
            control.cancel("the editor is closing");
        }
    }
}

/// One job on the worker ([`worker::start`]): run its work unless it was cancelled on the way, and
/// post the owner's half back. A job whose work panics fails with `internal` and the worker goes on.
fn run(dispatch: Dispatch, poster: &Poster, lane: LaneKind) {
    let Dispatch {
        job_id,
        control,
        work,
        hold,
    } = dispatch;
    let context = JobContext {
        control: &control,
        shared: &control,
        job_id: &job_id,
        hold: hold.as_ref(),
        poster,
        lane,
    };
    let commit: Commit = if control.is_cancelled() {
        let error = control.cancelled_error();
        Box::new(move |_| Err(error))
    } else {
        panic::catch_unwind(AssertUnwindSafe(|| work(&context)))
            .unwrap_or_else(|_| Box::new(|_| Err(Error::internal("the job stopped unexpectedly"))))
    };
    poster.post(lane.message(LibraryMessage::Done { job_id, commit }));
}

/// Handle what the worker posted: commit a finished job's result unless it was cancelled first,
/// record it in the job table, announce what it changed, and start the next job.
pub(super) fn handle(owner: &mut Owner, kind: LaneKind, message: LibraryMessage) {
    match message {
        LibraryMessage::Done { job_id, commit } => {
            let lane = kind.of(owner);
            let control = match &lane.running {
                Some((running, _)) if *running == job_id => {
                    lane.running.take().map(|(_, control)| control)
                }
                _ => None,
            };
            let publication_failure = kind
                .of(owner)
                .publication_failure
                .take()
                .filter(|(job, _)| *job == job_id)
                .map(|(_, error)| error);
            // A cancel the owner took before the result arrived wins: nothing is committed.
            let first = owner.announced.len();
            owner.service.catalog_terminal_job = Some(job_id.clone());
            let result =
                panic::catch_unwind(AssertUnwindSafe(|| match (publication_failure, control) {
                    (Some(error), _) => Err(error),
                    (_, Some(control)) if control.is_cancelled() => Err(control.cancelled_error()),
                    _ => commit(owner),
                }))
                .unwrap_or_else(|_| Err(Error::internal("the job's result could not be recorded")));
            owner.service.catalog_terminal_job = None;
            name_the_job(owner, first, &job_id);
            announce_end(owner, &job_id);
            let result = match crate::editor::catalog_requests::finish(
                &owner.service.connection,
                &job_id,
                &result,
            ) {
                Ok(()) => result,
                Err(error) => Err(error),
            };
            owner.jobs.finish(&job_id, result.map(Output::Value));
            if kind != LaneKind::Library {
                super::merge::ended(owner, &job_id);
            }
            owner.record_announced();
            // A client blocked until this job ended ([`OwnerHandle::wait_source`]) reads it now.
            //
            // [`OwnerHandle::wait_source`]: crate::api::OwnerHandle::wait_source
            owner.release_waiters(|waiter| waiter.job.as_ref() == Some(&job_id));
            let (catalog, jobs) = (&mut owner.catalog, &mut owner.jobs);
            match kind {
                LaneKind::Library => catalog.library.dispatch(jobs),
                LaneKind::Merge => catalog.merge.lane.dispatch(jobs),
                LaneKind::Preview => catalog.merge.updates.dispatch(jobs),
            }
            let _ = record_endings(owner, kind);
        }
        LibraryMessage::Published {
            job_id,
            origin,
            error,
        } => {
            if kind
                .of(owner)
                .running
                .as_ref()
                .is_some_and(|(running, _)| *running == job_id)
            {
                announce_once(&mut owner.announced, &origin.job(job_id.clone()));
                if let Some(error) = error {
                    let recorded = crate::editor::catalog_requests::finish(
                        &owner.service.connection,
                        &job_id,
                        &Err(error.clone()),
                    );
                    // Keep the publication detail even if the catalog write itself fails. The
                    // admission still prevents a restart from repeating the file publication.
                    let error = match recorded {
                        Ok(()) => error,
                        Err(recording) => {
                            let mut data = error.data.as_deref().cloned().unwrap_or_else(
                                || serde_json::json!({"published":true,"durable":false}),
                            );
                            data["request_recording_error"] = serde_json::json!(recording.detail);
                            recording.with_data(data)
                        }
                    };
                    kind.of(owner).publication_failure = Some((job_id, error));
                }
                owner.record_announced();
            }
        }
        LibraryMessage::Partial {
            job_id,
            commit,
            reply,
        } => {
            let running = match &kind.of(owner).running {
                Some((running, control)) if *running == job_id => Some(control.clone()),
                _ => None,
            };
            let first = owner.announced.len();
            let result = match running {
                Some(control) if !control.is_cancelled() => {
                    panic::catch_unwind(AssertUnwindSafe(|| commit(owner))).unwrap_or_else(|_| {
                        Err(Error::internal("part of the job could not be recorded"))
                    })
                }
                Some(control) => Err(control.cancelled_error()),
                None => Err(Error::internal("the job is no longer running")),
            };
            name_the_job(owner, first, &job_id);
            owner.record_announced();
            let _ = reply.send(result);
        }
        #[cfg(test)]
        LibraryMessage::Hold(hold) => kind.of(owner).hold = hold,
        #[cfg(any(test, feature = "test-holds"))]
        LibraryMessage::Run(run) => run(owner),
    }
}

/// `job.cancel` cancelled one of this lane's jobs. A waiting one ended with the cancel, so its end
/// is announced now; a running one's is announced when its worker posts back.
pub(super) fn cancelled(owner: &mut Owner, kind: LaneKind, job_id: &JobId) {
    if kind.of(owner).unqueue(job_id) {
        let _ = crate::editor::catalog_requests::finish(
            &owner.service.connection,
            job_id,
            &Err(Error::cancelled("the queued job was cancelled")),
        );
        announce_end(owner, job_id);
        if kind != LaneKind::Library {
            super::merge::ended(owner, job_id);
        }
    }
}

/// Announce that `job_id` ended, however it ended: one event under the request that started it,
/// naming the job, so a client waits for events rather than polling `job.read`.
fn announce_end(owner: &mut Owner, job_id: &JobId) {
    if let Some(origin) = owner.jobs.origin(job_id).cloned() {
        announce_once(&mut owner.announced, &origin.job(job_id.clone()));
    }
}

/// Name `job_id` on every event its commit announced (those from `first` on): a Develop's batch, a
/// Locate's change, what a check changed.
fn name_the_job(owner: &mut Owner, first: usize, job_id: &JobId) {
    for origin in owner.announced.iter_mut().skip(first) {
        origin.job_id = Some(job_id.clone());
    }
}

/// Record one library change and announce it: `change` runs the journal in one catalog
/// transaction ([`EditorService::library_write`](crate::EditorService::library_write)), and a
/// change it recorded now is one event naming its sequence, however many items it covered, and is
/// handed to the lanes that follow its items ([`Owner::library_changed`]). A change that moved
/// exactly one photograph's original (a Locate, or its undo) also names that photograph, as every
/// change to one photograph does, so a client showing it reads it again. A retry the journal
/// answered announces nothing and hands over nothing, as its first attempt did.
///
/// Every library change goes through here, the index lane's indexed folders included:
/// `index.add-folder` passes `|tx| { upsert_volume(tx, &volume)?; journal::apply(tx, request,
/// vec![(LibraryItem::IndexedFolder { path }, Desired::Value(Some(folder)))], label) }`, and
/// `index.remove-folder` the same with `Desired::Value(None)`; undo and redo rewrite the
/// `indexed_folders` row from the journal like any other item.
pub(super) fn change(
    owner: &mut Owner,
    origin: &crate::api::Origin,
    change: impl FnOnce(&Transaction<'_>) -> Result<Outcome, Error>,
) -> Result<LibraryAnswer, Error> {
    let (outcome, _) = owner.service.library_write_answer(change, |outcome| {
        crate::api::methods::value(outcome.answer())
    })?;
    changed(owner, origin, &outcome);
    Ok(outcome.answer())
}

pub(super) fn change_answer(
    owner: &mut Owner,
    origin: &crate::api::Origin,
    change: impl FnOnce(&Transaction<'_>) -> Result<Outcome, Error>,
    answer: impl FnOnce(LibraryAnswer) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let (outcome, answer) = owner
        .service
        .library_write_answer(change, |outcome| answer(outcome.answer()))?;
    changed(owner, origin, &outcome);
    Ok(answer)
}

pub(super) fn changed(owner: &mut Owner, origin: &crate::api::Origin, outcome: &Outcome) {
    if let Some(sequence) = outcome.announced() {
        let mut announced = origin.clone().library(sequence);
        let mut sources = outcome.sources();
        if let (Some(asset), None) = (sources.next(), sources.next()) {
            announced = announced.changed(asset.clone(), None);
        }
        announce_once(&mut owner.announced, &announced);
        owner.library_changed(origin, outcome.items());
    }
}

/// The answer a request's first attempt recorded, when it recorded a change: a retry is answered
/// before its targets are resolved again, so it neither reads the disk nor fails on a file that has
/// moved since.
pub(super) fn retried(owner: &Owner, request: Request<'_>) -> Result<Option<LibraryAnswer>, Error> {
    if owner.service.catalog_request.is_some() {
        return Ok(None);
    }
    Ok(
        library_journal::answered(&owner.service.connection, request)?
            .map(|answered| answered.answer()),
    )
}

/// The items selected in the calling client's view.
fn selected(owner: &Owner, client: ClientId) -> Result<Vec<ViewItem>, Error> {
    owner.catalog.views.selected(client)
}

/// The common durable gate precedes selection, presets, source verification and journal replay.
pub(super) fn durable_retry(
    owner: &mut Owner,
    key: &crate::editor::catalog_requests::Key,
    request: &crate::ApiRequest,
    client: ClientId,
) -> Result<Option<Value>, Error> {
    let Some(recorded) = crate::editor::catalog_requests::lookup(&owner.service.connection, key)?
    else {
        return Ok(None);
    };
    let Some(job_id) = recorded.job_id else {
        let mut answer = recorded
            .answer
            .ok_or_else(|| Error::incompatible("catalog request has no answer"))?;
        super::requests::mark(&mut answer, true);
        if key.method == "index.add-folder" {
            forget_stale_listing(owner, &mut answer);
        }
        return Ok(Some(answer));
    };
    static COLLECT: crate::catalog_types::jobs::CatalogJob =
        crate::catalog_types::jobs::CatalogJob {
            kind: crate::jobs::JobKind::Collect,
            job_kind: "collect",
            activity: "artifact.collect",
            label: "Collecting artifacts",
        };
    let job = crate::catalog_types::jobs::CATALOG_JOBS
        .iter()
        .chain(std::iter::once(&COLLECT))
        .find(|job| Some(job.job_kind) == recorded.job_kind.as_deref())
        .ok_or_else(|| Error::incompatible("catalog request names an unknown job kind"))?;
    if let Some(live) = owner.jobs.read(&job_id) {
        if job.kind == crate::jobs::JobKind::Collect {
            owner.jobs.join_source(&job_id, client);
        }
        return super::super::methods::value(JobStarted {
            job_id,
            status: live.status,
            deduplicated: true,
        })
        .map(Some);
    }
    let origin = Origin::new(&request.method, &request.id);
    let interrupted = recorded.answer.is_none() && recorded.error.is_none();
    let result = match recorded.answer {
        Some(mut answer) => {
            mark_existing_retry(&mut answer);
            Ok(answer)
        },
        None => Err(recorded.error.unwrap_or_else(|| Error::cancelled("the admitted request was interrupted when Luxforge stopped; already committed work is retained; use a new request_id to start new work").with_data(serde_json::json!({"reason":"interrupted"})))),
    };
    if interrupted {
        crate::editor::catalog_requests::finish(&owner.service.connection, &job_id, &result)?;
    }
    let started = if job.kind == crate::jobs::JobKind::Collect {
        let id = JobId::new();
        owner.jobs.open(crate::jobs::Opened {
            job_id: id.clone(),
            kind: job.kind,
            client: Some(client),
            key: None,
            asset_id: None,
            control: JobControl::new(),
        });
        owner.jobs.forget_usage(&id);
        owner.jobs.finish(&id, result.map(Output::Value));
        JobStarted {
            status: owner
                .jobs
                .read(&id)
                .expect("newly finished collection")
                .status,
            job_id: id,
            deduplicated: true,
        }
    } else {
        match result {
            Ok(answer) => {
                LibraryLane::answered(&mut owner.jobs, job, recorded.asset_id, origin, answer)
            }
            Err(error) => LibraryLane::ended(&mut owner.jobs, job, origin, error),
        }
    };
    super::super::methods::value(started).map(Some)
}

/// Admit fully resolved immutable work before making it visible to the worker.
pub(super) fn admit(owner: &Owner, task: &Task, resolved: &Value) -> Result<(), Error> {
    if let Some(key) = &owner.service.catalog_request {
        crate::editor::catalog_requests::admit(
            &owner.service.connection,
            key,
            &task.job_id,
            task.job.job_kind,
            task.asset_id.as_ref(),
            resolved,
        )?;
    }
    Ok(())
}

pub(super) fn queue(owner: &mut Owner, task: Task, resolved: Value) -> Result<JobStarted, Error> {
    if owner.catalog.library.is_full() {
        return Err(Error::resource_limit(format!(
            "{LANE_QUEUE} library jobs already wait"
        )));
    }
    admit(owner, &task, &resolved)?;
    let started = owner.catalog.library.queue(&mut owner.jobs, task)?;
    record_endings(owner, LaneKind::Library)?;
    Ok(started)
}

pub(super) fn record_endings(owner: &mut Owner, kind: LaneKind) -> Result<(), Error> {
    let endings = std::mem::take(&mut kind.of(owner).endings);
    for (job, error) in endings {
        crate::editor::catalog_requests::finish(&owner.service.connection, &job, &Err(error))?;
    }
    Ok(())
}

fn mark_existing_retry(answer: &mut Value) {
    if let Value::Object(fields) = answer {
        if let Some(deduplicated) = fields.get_mut("deduplicated") {
            *deduplicated = Value::Bool(true);
        }
        if let Some(change) = fields.get_mut("change") {
            mark_existing_retry(change);
        }
    }
}

/// Listing identities are disposable; only still-readable jobs belong in a replayed folder answer.
pub(super) fn forget_stale_listing(owner: &Owner, answer: &mut Value) {
    if let Some(id) = answer.get("job_id").cloned()
        && let Ok(id) = serde_json::from_value::<JobId>(id)
        && owner.jobs.read(&id).is_none()
        && let Value::Object(fields) = answer
    {
        fields.remove("job_id");
    }
}

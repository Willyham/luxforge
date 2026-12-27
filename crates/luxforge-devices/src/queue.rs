//! A device thread's bounded priority queue and the caller's half of a request.
//!
//! Callers push into the queue without waiting: a full queue refuses with [`DeviceError::Busy`].
//! The device thread takes the most urgent request that is still wanted; a request whose
//! [`Pending`] was cancelled or dropped is discarded when it is reached, so it never costs a call
//! to the device.
#![forbid(unsafe_code)]

use crate::{DeviceError, Listing, Priority, TimedTransfer, Transfer};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel},
    },
    time::Duration,
};

/// The most requests one device's queue holds; a push beyond it is refused with
/// [`DeviceError::Busy`].
pub const QUEUE_CAPACITY: usize = 256;

/// What the caller and the device thread share about one request.
#[derive(Debug, Default)]
pub(crate) struct Ticket {
    cancelled: AtomicBool,
    progress: AtomicU64,
}

impl Ticket {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) fn set_progress(&self, bytes: u64) {
        self.progress.store(bytes, Ordering::SeqCst);
    }
}

/// The answer to one request, still to come. Dropping it withdraws the request: one still queued
/// is never sent to the device, and a fetch in progress stops at its next range.
#[derive(Debug)]
pub struct Pending<T> {
    answer: Receiver<Result<T, DeviceError>>,
    ticket: Arc<Ticket>,
}

impl<T> Pending<T> {
    /// Wait for the answer. A device that went away before answering gives
    /// [`DeviceError::Unavailable`].
    pub fn wait(self) -> Result<T, DeviceError> {
        self.answer.recv().unwrap_or(Err(DeviceError::Unavailable))
    }

    /// Wait at most `timeout` for the answer; `None` if it has not come.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<T, DeviceError>> {
        match self.answer.recv_timeout(timeout) {
            Ok(answer) => Some(answer),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Err(DeviceError::Unavailable)),
        }
    }

    /// The answer if it has come.
    pub fn try_take(&self) -> Option<Result<T, DeviceError>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(DeviceError::Unavailable)),
        }
    }

    /// Withdraw the request. A queued request is discarded; a fetch stops before its next range
    /// and answers [`DeviceError::Cancelled`], leaving no file. A single read or thumbnail already
    /// sent to the device completes, and its answer is discarded.
    pub fn cancel(&self) {
        self.ticket.cancelled.store(true, Ordering::SeqCst);
    }

    /// The bytes a fetch has written so far; 0 for other requests.
    pub fn progress(&self) -> u64 {
        self.ticket.progress.load(Ordering::SeqCst)
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The device thread's half of a request: where its answer goes.
pub(crate) struct Reply<T> {
    sender: SyncSender<Result<T, DeviceError>>,
}

impl<T> Reply<T> {
    /// Send the answer. The channel holds one answer and this is its only send, so it never
    /// waits; a caller that has gone is ignored.
    pub(crate) fn send(self, answer: Result<T, DeviceError>) {
        let _ = self.sender.try_send(answer);
    }
}

pub(crate) fn pending<T>() -> (Pending<T>, Reply<T>, Arc<Ticket>) {
    let (sender, answer) = sync_channel(1);
    let ticket = Arc::new(Ticket::default());
    (
        Pending {
            answer,
            ticket: ticket.clone(),
        },
        Reply { sender },
        ticket,
    )
}

/// One request to a device thread.
pub(crate) enum Work {
    /// List again for the device's own sake (after an unlock); no one waits for it.
    Refresh,
    List(Reply<Listing>),
    Read {
        path: String,
        offset: u64,
        length: u64,
        reply: Reply<Vec<u8>>,
    },
    Thumbnail {
        path: String,
        reply: Reply<Vec<u8>>,
    },
    Fetch {
        path: String,
        destination: PathBuf,
        reply: Reply<u64>,
    },
    Time {
        path: String,
        transfer: Transfer,
        reply: Reply<TimedTransfer>,
    },
}

impl Work {
    /// Answer the request with `error` without doing it.
    pub(crate) fn refuse(self, error: DeviceError) {
        match self {
            Work::Refresh => {}
            Work::List(reply) => reply.send(Err(error)),
            Work::Read { reply, .. } | Work::Thumbnail { reply, .. } => reply.send(Err(error)),
            Work::Fetch { reply, .. } => reply.send(Err(error)),
            Work::Time { reply, .. } => reply.send(Err(error)),
        }
    }
}

pub(crate) struct Job {
    pub(crate) work: Work,
    pub(crate) ticket: Arc<Ticket>,
}

#[derive(Default)]
struct State {
    /// One queue per [`Priority`], most urgent first.
    levels: [VecDeque<Job>; Priority::COUNT],
    closed: Option<DeviceError>,
}

impl State {
    fn len(&self) -> usize {
        self.levels.iter().map(VecDeque::len).sum()
    }
}

pub(crate) struct Queue {
    state: Mutex<State>,
    ready: Condvar,
}

impl Queue {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job`, or give it back with the reason it was refused.
    pub(crate) fn push(&self, priority: Priority, job: Job) -> Result<(), (Job, DeviceError)> {
        {
            let mut state = self.lock();
            if let Some(error) = &state.closed {
                let error = error.clone();
                return Err((job, error));
            }
            if state.len() >= QUEUE_CAPACITY {
                // Withdrawn requests still hold places; let them go before refusing.
                for level in &mut state.levels {
                    level.retain(|queued| !queued.ticket.cancelled());
                }
                if state.len() >= QUEUE_CAPACITY {
                    return Err((job, DeviceError::Busy));
                }
            }
            state.levels[priority.index()].push_back(job);
        }
        self.ready.notify_one();
        Ok(())
    }

    /// Queue a [`Work::Refresh`] at [`Priority::Urgent`], unless the queue is closed or full.
    pub(crate) fn refresh(&self) {
        let job = Job {
            work: Work::Refresh,
            ticket: Arc::new(Ticket::default()),
        };
        let _ = self.push(Priority::Urgent, job);
    }

    /// The most urgent request still wanted, without waiting. `Err` once the queue is closed.
    pub(crate) fn try_pop(&self) -> Result<Option<Job>, DeviceError> {
        let mut state = self.lock();
        if let Some(error) = &state.closed {
            return Err(error.clone());
        }
        for level in &mut state.levels {
            while let Some(job) = level.pop_front() {
                if !job.ticket.cancelled() {
                    return Ok(Some(job));
                }
            }
        }
        Ok(None)
    }

    /// Why the queue takes no more requests, once it is closed.
    pub(crate) fn closed(&self) -> Option<DeviceError> {
        self.lock().closed.clone()
    }

    /// Wait until a request is queued or the queue closes.
    pub(crate) fn wait(&self) {
        let mut state = self.lock();
        while state.closed.is_none() && state.len() == 0 {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Refuse every queued request and every later push with `error`.
    pub(crate) fn close(&self, error: DeviceError) {
        let jobs: Vec<Job> = {
            let mut state = self.lock();
            if state.closed.is_none() {
                state.closed = Some(error.clone());
            }
            state.levels.iter_mut().flat_map(|l| l.drain(..)).collect()
        };
        for job in jobs {
            job.work.refuse(error.clone());
        }
        self.ready.notify_all();
    }
}

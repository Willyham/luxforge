//! One device's read queue: the requests the lanes' workers wait on, in the lane's order, fed to
//! the device's port one at a time.
//!
//! PTP serves one request at a time and the port answers in the order it was asked, so the order
//! is kept here: a worker's request waits in a set ordered by its class, then by its arrival, and
//! only the first of them is sent to the port, when the port has nothing of this queue's. A
//! request is one range (at most [`MAX_READ`]), one thumbnail or one whole-file hand-over, so a
//! look-ahead frame waits for at most the one range a background read has running.
//!
//! - **Bounded.** At most [`DEVICE_QUEUE_CAPACITY`] requests wait; a caller past that waits for
//!   room before it joins, as a sender waits on the port's own channel. Each caller is a worker
//!   thread asking for one request, so the lanes' few workers never reach the bound.
//! - **A request nobody wants leaves.** A waiting caller whose work was cancelled leaves the set
//!   when it is next woken — by [`DeviceQueue::wake`], which the preview lane calls after a
//!   cancel, or by the running request ending — and never reaches the device. A caller whose
//!   range is running returns at once and leaves the range to end on the device's thread, which
//!   frees the queue: a running read is not interruptible below one range. A hand-over is
//!   cancelled through its ticket and waited for, so it leaves no file behind.
//! - **Nothing polls.** Callers wait on one condition variable, signalled when the port's answer
//!   arrives (on the device's thread, which only records it), when a caller leaves, and by
//!   [`DeviceQueue::wake`].
use crate::catalog_types::PreviewPriority;
use luxforge_devices::{Device, DeviceError, MAX_READ, Ticket};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
};

/// The most requests waiting for one device at once.
pub(crate) const DEVICE_QUEUE_CAPACITY: usize = 16;

/// Whose read a request is, in the order the device serves them
/// (`docs/design/connected-cameras.md`, "One reader per device").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ReadClass {
    /// The loupe's look-ahead, the frame on screen first, and its 100% check.
    LookAhead,
    /// Visible grid cells.
    Visible,
    /// The index lane's header reads.
    Headers,
    /// The rest of a view.
    Background,
}

impl From<PreviewPriority> for ReadClass {
    fn from(priority: PreviewPriority) -> Self {
        match priority {
            PreviewPriority::LookAhead => Self::LookAhead,
            PreviewPriority::Visible => Self::Visible,
            PreviewPriority::Background => Self::Background,
        }
    }
}

/// Whether the work a request is for was cancelled: the job's own flag, read wherever the request
/// waits.
pub(crate) type Stop = Arc<dyn Fn() -> bool + Send + Sync>;

/// A [`Stop`] that never stops, for work nothing cancels.
#[cfg(test)]
pub(crate) fn never() -> Stop {
    Arc::new(|| false)
}

/// What one request asks the device for.
enum Ask<'a> {
    Read { offset: u64, length: usize },
    Thumbnail,
    Fetch { to: &'a Path },
}

/// What the device answered.
enum Answer {
    Bytes(Vec<u8>),
    Fetched(u64),
}

#[derive(Default)]
struct State {
    /// The callers waiting for the port, each by its class and its turn.
    waiting: BTreeSet<(ReadClass, u64)>,
    next: u64,
    /// The turn of the request at the port, until its answer arrives.
    running: Option<u64>,
    /// Whether the caller of the running request has left it.
    abandoned: bool,
    /// The running request's answer, for the caller still waiting for it.
    answer: Option<(u64, Result<Answer, DeviceError>)>,
    /// The most that ever waited at once.
    #[cfg(test)]
    peak: usize,
    /// How many requests reached the port.
    #[cfg(test)]
    sent: u64,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The port answered the request of `turn`: on the device's thread, so it only records.
    fn answered(&self, turn: u64, answer: Result<Answer, DeviceError>) {
        let mut state = self.lock();
        if state.running == Some(turn) {
            state.running = None;
            if !std::mem::take(&mut state.abandoned) {
                state.answer = Some((turn, answer));
            }
        }
        self.changed.notify_all();
    }
}

const PART_READS_UNKNOWN: u8 = 0;
const PART_READS_YES: u8 = 1;
const PART_READS_NO: u8 = 2;

/// One connected device's read queue. See the module documentation.
pub(crate) struct DeviceQueue {
    device: Device,
    /// The device's name, for messages.
    name: String,
    shared: Arc<Shared>,
    /// Whether the device reads parts of files, once a listing or a read has said.
    part_reads: AtomicU8,
}

impl std::fmt::Debug for DeviceQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceQueue")
            .field("device", &self.name)
            .finish_non_exhaustive()
    }
}

impl DeviceQueue {
    pub(crate) fn new(device: Device, name: String) -> Self {
        Self {
            device,
            name,
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            }),
            part_reads: AtomicU8::new(PART_READS_UNKNOWN),
        }
    }

    /// The device's port, for the one request that is not a read: its listing.
    pub(crate) fn device(&self) -> &Device {
        &self.device
    }

    /// The device's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Whether the device reads parts of files; none until a listing or a read has said.
    pub(crate) fn part_reads(&self) -> Option<bool> {
        match self.part_reads.load(Ordering::Relaxed) {
            PART_READS_YES => Some(true),
            PART_READS_NO => Some(false),
            _ => None,
        }
    }

    /// Record what a listing or a read learned of the device's part reads.
    pub(crate) fn learn_part_reads(&self, part_reads: bool) {
        let learned = if part_reads {
            PART_READS_YES
        } else {
            PART_READS_NO
        };
        self.part_reads.store(learned, Ordering::Relaxed);
    }

    /// Wake every caller to look at its work's cancellation again.
    pub(crate) fn wake(&self) {
        let _state = self.shared.lock();
        self.shared.changed.notify_all();
    }

    /// At most [`MAX_READ`] bytes of the file at `offset`, fewer where the file ends first.
    pub(crate) fn read(
        &self,
        path: &str,
        offset: u64,
        length: usize,
        class: ReadClass,
        stop: &Stop,
    ) -> Result<Vec<u8>, DeviceError> {
        let ask = Ask::Read {
            offset,
            length: length.min(MAX_READ),
        };
        match self.request(path, ask, class, stop) {
            Ok(Answer::Bytes(bytes)) => {
                self.learn_part_reads(true);
                Ok(bytes)
            }
            Ok(Answer::Fetched(_)) => Err(DeviceError::Cancelled),
            Err(error) => {
                if error == DeviceError::PartReadsUnsupported {
                    self.learn_part_reads(false);
                }
                Err(error)
            }
        }
    }

    /// The file's thumbnail as the device stores it.
    pub(crate) fn thumbnail(
        &self,
        path: &str,
        class: ReadClass,
        stop: &Stop,
    ) -> Result<Vec<u8>, DeviceError> {
        match self.request(path, Ask::Thumbnail, class, stop)? {
            Answer::Bytes(bytes) => Ok(bytes),
            Answer::Fetched(_) => Err(DeviceError::Cancelled),
        }
    }

    /// The whole file handed over to `to`, which does not exist: its length. A cancelled or
    /// failed hand-over leaves nothing.
    pub(crate) fn fetch(
        &self,
        path: &str,
        to: &Path,
        class: ReadClass,
        stop: &Stop,
    ) -> Result<u64, DeviceError> {
        match self.request(path, Ask::Fetch { to }, class, stop)? {
            Answer::Fetched(length) => Ok(length),
            Answer::Bytes(_) => Err(DeviceError::Cancelled),
        }
    }

    /// Wait for the port in `class`'s order, send `ask` and wait for its answer.
    fn request(
        &self,
        path: &str,
        ask: Ask<'_>,
        class: ReadClass,
        stop: &Stop,
    ) -> Result<Answer, DeviceError> {
        let shared = &self.shared;
        let mut state = shared.lock();
        // Room in the queue first: a caller past the bound waits outside it.
        while state.waiting.len() >= DEVICE_QUEUE_CAPACITY {
            if stop() {
                return Err(DeviceError::Cancelled);
            }
            state = shared.wait(state);
        }
        state.next += 1;
        let turn = state.next;
        state.waiting.insert((class, turn));
        #[cfg(test)]
        {
            state.peak = state.peak.max(state.waiting.len());
        }
        loop {
            if stop() {
                state.waiting.remove(&(class, turn));
                shared.changed.notify_all();
                return Err(DeviceError::Cancelled);
            }
            // The port is free once the last answer has been taken by the caller it is for.
            if state.running.is_none()
                && state.answer.is_none()
                && state.waiting.first() == Some(&(class, turn))
            {
                break;
            }
            state = shared.wait(state);
        }
        state.waiting.remove(&(class, turn));
        state.running = Some(turn);
        state.abandoned = false;
        #[cfg(test)]
        {
            state.sent += 1;
        }
        // Sent without the lock: a port whose thread has ended answers within the call.
        drop(state);
        shared.changed.notify_all();
        let ticket = self.send(path, &ask, turn, stop);
        let mut state = shared.lock();
        let mut stopping = false;
        loop {
            if let Some((answered, _)) = &state.answer
                && *answered == turn
            {
                let (_, answer) = state.answer.take().expect("the answer was just seen");
                drop(state);
                shared.changed.notify_all();
                return answer;
            }
            if !stopping && stop() {
                match ask {
                    // A hand-over stops after the range it is writing and removes what it
                    // wrote: its answer says which.
                    Ask::Fetch { .. } => {
                        ticket.cancel();
                        stopping = true;
                    }
                    // A range or a thumbnail runs to its end on the device's thread, which then
                    // frees the queue; nobody waits for it.
                    Ask::Read { .. } | Ask::Thumbnail => {
                        if state.running == Some(turn) {
                            state.abandoned = true;
                        }
                        return Err(DeviceError::Cancelled);
                    }
                }
            }
            state = shared.wait(state);
        }
    }

    /// Send `ask` to the port, answered into the queue's state on the device's thread.
    fn send(&self, path: &str, ask: &Ask<'_>, turn: u64, stop: &Stop) -> Ticket {
        let shared = self.shared.clone();
        match ask {
            Ask::Read { offset, length } => {
                self.device
                    .read_then(path, *offset, *length, move |answer| {
                        shared.answered(turn, answer.map(Answer::Bytes));
                    })
            }
            Ask::Thumbnail => self.device.thumbnail_then(path, move |answer| {
                shared.answered(turn, answer.map(Answer::Bytes));
            }),
            Ask::Fetch { to } => {
                // The hand-over looks at the work's cancellation after each range it writes, so
                // one nobody wakes for still stops.
                let own: Arc<OnceLock<Ticket>> = Arc::default();
                let progress = {
                    let (own, stop) = (own.clone(), stop.clone());
                    Box::new(move |_, _| {
                        if stop()
                            && let Some(ticket) = own.get()
                        {
                            ticket.cancel();
                        }
                    })
                };
                let to: PathBuf = to.to_path_buf();
                let ticket = self
                    .device
                    .fetch_then(path, &to, Some(progress), move |answer| {
                        shared.answered(turn, answer.map(Answer::Fetched));
                    });
                let _ = own.set(ticket.clone());
                ticket
            }
        }
    }

    /// The most requests that ever waited at once.
    #[cfg(test)]
    pub(crate) fn peak(&self) -> usize {
        self.shared.lock().peak
    }

    /// How many requests wait now.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.shared.lock().waiting.len()
    }

    /// How many requests reached the port.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> u64 {
        self.shared.lock().sent
    }
}

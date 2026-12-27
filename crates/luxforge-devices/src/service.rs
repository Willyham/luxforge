//! The port over a backend: one thread per device, which owns the device's session and runs its
//! requests in the order they were asked, and the rules every backend shares (the bounds of a
//! read, and a fetch that leaves no partial file and replaces nothing).
#![forbid(unsafe_code)]
use crate::{DeviceError, DeviceEvent, DeviceId, DeviceInfo, DevicePort, Listing, MAX_READ, QUEUE};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread,
};

/// What a platform, or a script, provides: the devices, and a session with each.
pub(crate) trait Backend: Send + Sync + 'static {
    fn supported(&self) -> bool;
    fn devices(&self) -> Vec<DeviceInfo>;
    fn subscribe(&self, events: SyncSender<DeviceEvent>);
    /// A session with the device, created on the device's thread, which is the only thread that
    /// ever uses it. It opens the device when first asked for something and again after the
    /// device has been away, and closes it when dropped.
    fn session(&self, device: &DeviceId) -> Box<dyn Session>;
}

/// What the port needs to know of a file before it reads it.
pub(crate) struct FileFacts {
    pub(crate) length: u64,
    pub(crate) part_reads: bool,
}

/// One device's session. Every call may reach the device and blocks until it has answered.
pub(crate) trait Session {
    fn list(&mut self) -> Result<Listing, DeviceError>;
    /// The file's length and whether the device answers part reads, from the listing, without
    /// asking the device for anything but the listing itself.
    fn facts(&mut self, path: &str) -> Result<FileFacts, DeviceError>;
    /// Exactly `length` bytes at `offset`; the range is within the file and within [`MAX_READ`].
    fn read(&mut self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>, DeviceError>;
    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError>;
    /// The whole file written to `to`, which does not exist, for a device without part reads.
    /// On failure the caller removes whatever was written.
    fn download(
        &mut self,
        path: &str,
        to: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), DeviceError>;
}

/// A fetch's progress: the bytes written so far and the file's length. It is called on the
/// device's thread after each range, so it only records or sends, and never waits.
pub type Progress = Box<dyn FnMut(u64, u64) + Send>;

/// Cancels one request. A request cancelled before the device's thread reaches it never reaches
/// the device; a fetch stops after the range it is reading and removes what it wrote; a read or
/// thumbnail already running completes. A cancelled request answers
/// [`DeviceError::Cancelled`] unless it had already finished.
#[derive(Clone, Debug, Default)]
pub struct Ticket(Arc<AtomicBool>);

impl Ticket {
    /// Cancel the request.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether the request was cancelled.
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A request's answer, when the device's thread has it. Dropping it cancels the request, since
/// nobody is left to read the answer.
#[derive(Debug)]
pub struct Pending<T> {
    ticket: Ticket,
    answer: Receiver<Result<T, DeviceError>>,
}

impl<T> Pending<T> {
    /// Wait for the answer.
    pub fn wait(self) -> Result<T, DeviceError> {
        self.answer.recv().unwrap_or_else(|_| Err(thread_ended()))
    }

    /// The answer if it has arrived, without waiting. An answer is given once.
    pub fn try_take(&self) -> Option<Result<T, DeviceError>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(thread_ended())),
        }
    }

    /// Cancel the request; see [`Ticket`]. The answer still arrives.
    pub fn cancel(&self) {
        self.ticket.cancel();
    }

    /// The request's ticket, to cancel it from elsewhere.
    pub fn ticket(&self) -> Ticket {
        self.ticket.clone()
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.ticket.cancel();
    }
}

fn thread_ended() -> DeviceError {
    DeviceError::failed("the device's thread has ended")
}

/// What the device's thread runs: the request with the session, or its refusal without one.
type Work = Box<dyn FnOnce(Result<&mut dyn Session, DeviceError>) + Send>;

struct Job {
    ticket: Ticket,
    work: Work,
}

struct Queue {
    jobs: SyncSender<Job>,
}

/// One device's request queue ([`DevicePort::open`]). Each request is sent to the device's one
/// thread over a bounded channel of [`QUEUE`] requests, which is all a caller ever waits on
/// here, and is answered in order: through a [`Pending`], or to a closure (`*_then`) that the
/// device's thread calls and that therefore only records or sends.
///
/// Clones share the queue and the thread, which ends when the last is dropped.
#[derive(Clone)]
pub struct Device {
    id: DeviceId,
    queue: Arc<Queue>,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device").field("id", &self.id).finish()
    }
}

impl Device {
    /// The device's identifier.
    pub fn id(&self) -> &DeviceId {
        &self.id
    }

    fn submit<T: Send + 'static>(
        &self,
        request: impl FnOnce(&mut dyn Session, &Ticket) -> Result<T, DeviceError> + Send + 'static,
        done: impl FnOnce(Result<T, DeviceError>) + Send + 'static,
    ) -> Ticket {
        let ticket = Ticket::default();
        let running = ticket.clone();
        let work: Work = Box::new(move |session| {
            done(session.and_then(|session| request(session, &running)));
        });
        let job = Job {
            ticket: ticket.clone(),
            work,
        };
        if let Err(refused) = self.queue.jobs.send(job) {
            (refused.0.work)(Err(thread_ended()));
        }
        ticket
    }

    fn pending<T: Send + 'static>(
        &self,
        request: impl FnOnce(&mut dyn Session, &Ticket) -> Result<T, DeviceError> + Send + 'static,
    ) -> Pending<T> {
        let (sender, answer) = sync_channel(1);
        let ticket = self.submit(request, move |result| {
            // Nobody waits when the `Pending` was dropped.
            let _ = sender.try_send(result);
        });
        Pending { ticket, answer }
    }

    /// List the device's files.
    pub fn list(&self) -> Pending<Listing> {
        self.pending(|session, _| session.list())
    }

    /// [`Device::list`], answered to `done` on the device's thread.
    pub fn list_then(
        &self,
        done: impl FnOnce(Result<Listing, DeviceError>) + Send + 'static,
    ) -> Ticket {
        self.submit(|session, _| session.list(), done)
    }

    /// Read `length` bytes of the file at `offset`: fewer where the file ends first, and none at
    /// or past its end or when `length` is zero, neither of which reaches the device. More than
    /// [`MAX_READ`] is refused ([`DeviceError::RangeTooLong`]), as is any read of a device
    /// without part reads ([`DeviceError::PartReadsUnsupported`]).
    pub fn read(&self, path: &str, offset: u64, length: usize) -> Pending<Vec<u8>> {
        let path = path.to_owned();
        self.pending(move |session, _| read(session, &path, offset, length))
    }

    /// [`Device::read`], answered to `done` on the device's thread.
    pub fn read_then(
        &self,
        path: &str,
        offset: u64,
        length: usize,
        done: impl FnOnce(Result<Vec<u8>, DeviceError>) + Send + 'static,
    ) -> Ticket {
        let path = path.to_owned();
        self.submit(move |session, _| read(session, &path, offset, length), done)
    }

    /// The file's thumbnail as the device stores it, an encoded picture (a small JPEG).
    pub fn thumbnail(&self, path: &str) -> Pending<Vec<u8>> {
        let path = path.to_owned();
        self.pending(move |session, _| session.thumbnail(&path))
    }

    /// [`Device::thumbnail`], answered to `done` on the device's thread.
    pub fn thumbnail_then(
        &self,
        path: &str,
        done: impl FnOnce(Result<Vec<u8>, DeviceError>) + Send + 'static,
    ) -> Ticket {
        let path = path.to_owned();
        self.submit(move |session, _| session.thumbnail(&path), done)
    }

    /// Copy the whole file to `destination`, whose folder exists, and answer its length. The
    /// bytes are written to a temporary file beside the destination and moved into place only
    /// when all of them have arrived, so a fetch that fails or is cancelled leaves nothing. A
    /// destination that exists is never replaced ([`DeviceError::DestinationExists`]). With
    /// part reads the file is read a range at a time, and cancelling stops it between ranges;
    /// without them the device hands the file over whole.
    ///
    /// The bytes are not flushed to the disk and not verified: the caller that keeps the file
    /// does both.
    pub fn fetch(
        &self,
        path: &str,
        destination: &Path,
        progress: Option<Progress>,
    ) -> Pending<u64> {
        let (path, destination) = (path.to_owned(), destination.to_owned());
        self.pending(move |session, ticket| fetch(session, &path, &destination, progress, ticket))
    }

    /// [`Device::fetch`], answered to `done` on the device's thread.
    pub fn fetch_then(
        &self,
        path: &str,
        destination: &Path,
        progress: Option<Progress>,
        done: impl FnOnce(Result<u64, DeviceError>) + Send + 'static,
    ) -> Ticket {
        let (path, destination) = (path.to_owned(), destination.to_owned());
        self.submit(
            move |session, ticket| fetch(session, &path, &destination, progress, ticket),
            done,
        )
    }
}

fn read(
    session: &mut dyn Session,
    path: &str,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, DeviceError> {
    if length > MAX_READ {
        return Err(DeviceError::RangeTooLong);
    }
    let facts = session.facts(path)?;
    if !facts.part_reads {
        return Err(DeviceError::PartReadsUnsupported);
    }
    let rest = facts.length.saturating_sub(offset);
    let length = usize::try_from(rest).map_or(length, |rest| rest.min(length));
    if length == 0 {
        return Ok(Vec::new());
    }
    exactly(session.read(path, offset, length)?, length)
}

/// A device that answers a range with another length has failed the read.
fn exactly(bytes: Vec<u8>, length: usize) -> Result<Vec<u8>, DeviceError> {
    if bytes.len() == length {
        Ok(bytes)
    } else {
        Err(DeviceError::failed(format!(
            "the device answered {} bytes of a {length}-byte range",
            bytes.len()
        )))
    }
}

fn io_error(error: io::Error) -> DeviceError {
    DeviceError::Io {
        kind: error.kind(),
        message: error.to_string(),
    }
}

/// A name beside `destination` that no other fetch of this process uses.
fn partial_path(destination: &Path) -> Result<PathBuf, DeviceError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = destination.file_name().ok_or_else(|| DeviceError::Io {
        kind: io::ErrorKind::InvalidInput,
        message: "the destination names no file".into(),
    })?;
    let mut partial = std::ffi::OsString::from(".");
    partial.push(name);
    partial.push(format!(
        ".{}-{}.luxforge-part",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(destination.with_file_name(partial))
}

fn fetch(
    session: &mut dyn Session,
    path: &str,
    destination: &Path,
    mut progress: Option<Progress>,
    ticket: &Ticket,
) -> Result<u64, DeviceError> {
    let facts = session.facts(path)?;
    if destination.symlink_metadata().is_ok() {
        return Err(DeviceError::DestinationExists);
    }
    let partial = partial_path(destination)?;
    let mut report = |done: u64, length: u64| {
        if let Some(progress) = progress.as_mut() {
            progress(done, length);
        }
    };
    let written = (|| {
        if facts.part_reads {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(io_error)?;
            let mut offset = 0;
            while offset < facts.length {
                if ticket.cancelled() {
                    return Err(DeviceError::Cancelled);
                }
                let length = usize::try_from(facts.length - offset)
                    .map_or(MAX_READ, |rest| rest.min(MAX_READ));
                let bytes = exactly(session.read(path, offset, length)?, length)?;
                file.write_all(&bytes).map_err(io_error)?;
                offset += length as u64;
                report(offset, facts.length);
            }
            file.flush().map_err(io_error)?;
        } else {
            session.download(path, &partial, &mut report, &|| ticket.cancelled())?;
            let length = fs::metadata(&partial).map_err(io_error)?.len();
            if length != facts.length {
                return Err(DeviceError::failed(format!(
                    "the device handed over {length} bytes of a {}-byte file",
                    facts.length
                )));
            }
        }
        if ticket.cancelled() {
            return Err(DeviceError::Cancelled);
        }
        place(&partial, destination)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map(|()| facts.length)
}

/// Give the finished file its name without replacing anything: a hard link fails where the name
/// is taken, and where the file system has no hard links (exFAT) the file is renamed after a
/// last look.
fn place(partial: &Path, destination: &Path) -> Result<(), DeviceError> {
    match fs::hard_link(partial, destination) {
        Ok(()) => {
            let _ = fs::remove_file(partial);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(DeviceError::DestinationExists)
        }
        Err(_) if destination.symlink_metadata().is_ok() => Err(DeviceError::DestinationExists),
        Err(_) => fs::rename(partial, destination).map_err(io_error),
    }
}

/// The port over a backend.
pub(crate) struct Service {
    backend: Arc<dyn Backend>,
    /// Each device's queue while anything holds it.
    queues: Mutex<HashMap<DeviceId, Weak<Queue>>>,
}

impl Service {
    pub(crate) fn new(backend: Arc<dyn Backend>) -> Arc<Self> {
        Arc::new(Self {
            backend,
            queues: Mutex::default(),
        })
    }

    /// Start the device's thread. It ends when its queue is dropped; were it not to start, the
    /// queue has no receiver and every request fails.
    fn start(&self, device: &DeviceId) -> Arc<Queue> {
        let (jobs, waiting) = sync_channel::<Job>(QUEUE);
        let (backend, id) = (self.backend.clone(), device.clone());
        let _ = thread::Builder::new()
            .name("luxforge-device".into())
            .spawn(move || {
                let mut session = backend.session(&id);
                for job in waiting {
                    if job.ticket.cancelled() {
                        (job.work)(Err(DeviceError::Cancelled));
                    } else {
                        (job.work)(Ok(&mut *session));
                    }
                }
            });
        Arc::new(Queue { jobs })
    }
}

impl DevicePort for Service {
    fn supported(&self) -> bool {
        self.backend.supported()
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        self.backend.devices()
    }

    fn subscribe(&self, events: SyncSender<DeviceEvent>) {
        self.backend.subscribe(events);
    }

    fn open(&self, device: &DeviceId) -> Device {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        queues.retain(|_, queue| queue.strong_count() > 0);
        let queue = queues
            .get(device)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let queue = self.start(device);
                queues.insert(device.clone(), Arc::downgrade(&queue));
                queue
            });
        Device {
            id: device.clone(),
            queue,
        }
    }
}

//! What every backend shares: the connected devices and their states, one thread per device
//! serving its queue, the handle callers make requests through, and event delivery.
#![forbid(unsafe_code)]

use crate::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, DeviceLink, DeviceState, DeviceStatus, Listing,
    ListingProgress, MAX_READ, Priority, TimedTransfer, Transfer,
    queue::{Job, Pending, Queue, Reply, Ticket, Work, pending},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// The most events held for a receiver that is not keeping up. Past it they are replaced by one
/// [`DeviceEvent::Resync`].
pub const EVENT_BACKLOG: usize = 64;

/// The least time between two [`DeviceEvent::Listing`] events that say one device's listing grew.
pub const GROWTH_INTERVAL: Duration = Duration::from_millis(500);

/// One device's session, driven by its thread, one call at a time. Every call may block that
/// thread; none is ever made on a caller's thread.
pub(crate) trait Session: Send + 'static {
    /// The link the device negotiated, asked once as its thread starts, before anything else, from
    /// what the platform knows without asking the device.
    fn link(&self) -> Option<DeviceLink>;
    /// The files the device has reported, waiting until it has reported one or its listing is
    /// complete. A backend whose listing grows also says so to [`Registry::grown`].
    fn list(&mut self) -> Result<Listing, DeviceError>;
    /// Whether the device answers part reads, as far as is known.
    fn part_reads(&self) -> bool;
    /// `length` bytes from `offset`, which the caller has checked lie within the file's listed
    /// length, and `length` is at most [`MAX_READ`].
    fn read(&mut self, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError>;
    /// The file's `total` bytes in ranges of `chunk`, with up to `in_flight` asked at once, handed
    /// to `take` in order. Only for measuring ([`Device::time_transfer`]), so `chunk` may be past
    /// [`MAX_READ`].
    fn read_ranges(
        &mut self,
        path: &str,
        total: u64,
        chunk: u64,
        in_flight: usize,
        take: &mut dyn FnMut(Vec<u8>),
    ) -> Result<(), DeviceError>;
    /// The thumbnail the device keeps for the file, as encoded bytes (usually a JPEG).
    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError>;
    /// Write the whole file to `to`, which does not exist, reporting bytes written to `ticket`
    /// and stopping with [`DeviceError::Cancelled`] when it is cancelled. Used only when the
    /// device does not answer part reads. The caller removes `to` on failure.
    fn download(&mut self, path: &str, to: &Path, ticket: &Ticket) -> Result<(), DeviceError>;
}

struct Entry {
    status: DeviceStatus,
    queue: Arc<Queue>,
    progress: Arc<Mutex<ListingProgress>>,
}

impl Entry {
    fn set_progress(&mut self, files: usize, complete: bool) {
        self.status.files = files;
        self.status.complete = complete;
        *lock(&self.progress) = ListingProgress { files, complete };
    }
}

/// What is still to be said of one device's growing listing.
struct Growth {
    /// Its count, when it changed since the last event.
    files: Option<usize>,
    /// When the next event may be sent.
    due: Instant,
}

#[derive(Default)]
struct Events {
    backlog: VecDeque<DeviceEvent>,
    /// The listings that are growing, one entry a device at most.
    growing: HashMap<DeviceId, Growth>,
    stopped: bool,
}

impl Events {
    /// The next event to send, or how long until a listing's growth may be said.
    fn next(&mut self, now: Instant) -> Result<DeviceEvent, Option<Duration>> {
        if let Some(event) = self.backlog.pop_front() {
            return Ok(event);
        }
        let next = self
            .growing
            .iter_mut()
            .filter(|(_, growth)| growth.files.is_some())
            .min_by_key(|(_, growth)| growth.due);
        let Some((id, growth)) = next else {
            return Err(None);
        };
        if growth.due > now {
            return Err(Some(growth.due - now));
        }
        growth.due = now + GROWTH_INTERVAL;
        let files = growth.files.take().unwrap_or_default();
        Ok(DeviceEvent::Listing {
            id: *id,
            files,
            complete: false,
        })
    }
}

/// The connected devices of one port. Every change of a device's state is said to the receiver while
/// `devices` is still held, so the events arrive in the order the states changed; `events` may be
/// locked under `devices`, never the other way round.
pub(crate) struct Registry {
    devices: Mutex<HashMap<DeviceId, Entry>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    events: Mutex<Events>,
    events_ready: Condvar,
    forwarder: Mutex<Option<JoinHandle<()>>>,
}

impl Registry {
    /// A registry whose events go to `sink`, through one forwarding thread, so a backend's
    /// callback never waits on the receiver.
    pub(crate) fn new(sink: SyncSender<DeviceEvent>) -> Arc<Self> {
        let registry = Arc::new(Self {
            devices: Mutex::new(HashMap::new()),
            threads: Mutex::new(Vec::new()),
            events: Mutex::new(Events::default()),
            events_ready: Condvar::new(),
            forwarder: Mutex::new(None),
        });
        let weak = Arc::downgrade(&registry);
        let forwarder = thread::Builder::new()
            .name("device-events".into())
            .spawn(move || {
                loop {
                    let Some(registry) = weak.upgrade() else {
                        return;
                    };
                    let event = {
                        let mut events = lock(&registry.events);
                        loop {
                            let wait = match events.next(Instant::now()) {
                                Ok(event) => break Some(event),
                                Err(wait) => wait,
                            };
                            if events.stopped {
                                break None;
                            }
                            events = match wait {
                                None => registry
                                    .events_ready
                                    .wait(events)
                                    .unwrap_or_else(PoisonError::into_inner),
                                Some(wait) => {
                                    registry
                                        .events_ready
                                        .wait_timeout(events, wait)
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .0
                                }
                            };
                        }
                    };
                    drop(registry);
                    let Some(event) = event else {
                        return;
                    };
                    if sink.send(event).is_err() {
                        return;
                    }
                }
            })
            .ok();
        *lock(&registry.forwarder) = forwarder;
        registry
    }

    fn emit(&self, event: DeviceEvent) {
        let mut events = lock(&self.events);
        if events.backlog.len() >= EVENT_BACKLOG {
            events.backlog.clear();
            events.backlog.push_back(DeviceEvent::Resync);
        }
        events.backlog.push_back(event);
        drop(events);
        self.events_ready.notify_one();
    }

    pub(crate) fn devices(&self) -> Vec<DeviceStatus> {
        let mut list: Vec<DeviceStatus> = lock(&self.devices)
            .values()
            .map(|e| e.status.clone())
            .collect();
        list.sort_by(|a, b| {
            a.info
                .name
                .cmp(&b.info.name)
                .then(a.info.id.cmp(&b.info.id))
        });
        list
    }

    pub(crate) fn device(&self, id: DeviceId) -> Option<Device> {
        lock(&self.devices).get(&id).map(|e| Device {
            info: e.status.info.clone(),
            queue: e.queue.clone(),
            progress: e.progress.clone(),
        })
    }

    pub(crate) fn status(&self, id: DeviceId) -> Option<DeviceStatus> {
        lock(&self.devices).get(&id).map(|e| e.status.clone())
    }

    /// Add a connected device and start its thread, which builds its session with `open` and
    /// serves its queue. A device already connected under `info.id` is disconnected first.
    pub(crate) fn connect(
        self: &Arc<Self>,
        info: DeviceInfo,
        locked: bool,
        open: impl FnOnce() -> Box<dyn Session> + Send + 'static,
    ) {
        if self.status(info.id).is_some() {
            self.disconnect(info.id);
        }
        let queue = Arc::new(Queue::new());
        let status = DeviceStatus {
            info: info.clone(),
            state: if locked {
                DeviceState::Locked
            } else {
                DeviceState::Opening
            },
            part_reads: None,
            files: 0,
            complete: false,
            link: None,
        };
        {
            let mut devices = lock(&self.devices);
            devices.insert(
                info.id,
                Entry {
                    status: status.clone(),
                    queue: queue.clone(),
                    progress: Arc::default(),
                },
            );
            self.emit(DeviceEvent::Connected(status));
        }
        let registry = Arc::downgrade(self);
        let id = info.id;
        let name = format!("device-{}", &id.to_hex()[..8]);
        let spawned = thread::Builder::new().name(name).spawn(move || {
            let mut worker = Worker {
                id,
                session: open(),
                registry,
                lengths: HashMap::new(),
                complete: false,
            };
            worker.run(&queue);
        });
        match spawned {
            Ok(handle) => {
                let mut threads = lock(&self.threads);
                threads.retain(|t| !t.is_finished());
                threads.push(handle);
            }
            Err(_) => self.disconnect(id),
        }
    }

    /// Remove a device: refuse its queued and later requests with
    /// [`DeviceError::Unavailable`], and tell the receiver.
    pub(crate) fn disconnect(&self, id: DeviceId) {
        let mut devices = lock(&self.devices);
        if let Some(entry) = devices.remove(&id) {
            entry.queue.close(DeviceError::Unavailable);
            lock(&self.events).growing.remove(&id);
            self.emit(DeviceEvent::Disconnected(id));
        }
    }

    /// Record that a device locked (`true`) or unlocked, and tell the receiver if it changed.
    pub(crate) fn set_locked(&self, id: DeviceId, locked: bool) {
        let queue = {
            let mut devices = lock(&self.devices);
            let Some(entry) = devices.get_mut(&id) else {
                return;
            };
            if (entry.status.state == DeviceState::Locked) == locked {
                return;
            }
            entry.set_progress(0, false);
            lock(&self.events).growing.remove(&id);
            if locked {
                entry.status.state = DeviceState::Locked;
                self.emit(DeviceEvent::Locked(id));
                return;
            }
            entry.status.state = DeviceState::Opening;
            self.emit(DeviceEvent::Unlocked(id));
            entry.queue.clone()
        };
        // List again, so the device reports ready without waiting for a request.
        queue.refresh();
    }

    /// Record the link a device negotiated, and tell the receiver.
    fn linked(&self, id: DeviceId, link: DeviceLink) {
        let mut devices = lock(&self.devices);
        if let Some(entry) = devices.get_mut(&id) {
            entry.status.link = Some(link);
            self.emit(DeviceEvent::Link { id, link });
        }
    }

    /// Record that a device has reported `files` files, all of them when `complete`, from any
    /// thread. The receiver hears of a ready device's growth at most every [`GROWTH_INTERVAL`] and
    /// of its completion at once; before it is ready only the count is kept. A complete listing
    /// does not grow.
    pub(crate) fn grown(&self, id: DeviceId, files: usize, complete: bool) {
        let mut devices = lock(&self.devices);
        let Some(entry) = devices.get_mut(&id) else {
            return;
        };
        let status = &entry.status;
        if status.state == DeviceState::Locked
            || status.complete
            || (status.files, status.complete) == (files, complete)
        {
            return;
        }
        entry.set_progress(files, complete);
        if entry.status.state != DeviceState::Ready {
            return;
        }
        if complete {
            return self.completed(id, files);
        }
        lock(&self.events)
            .growing
            .entry(id)
            .or_insert_with(|| Growth {
                files: None,
                due: Instant::now(),
            })
            .files = Some(files);
        self.events_ready.notify_one();
    }

    /// Say that a ready device's listing is complete.
    fn completed(&self, id: DeviceId, files: usize) {
        lock(&self.events).growing.remove(&id);
        self.emit(DeviceEvent::Listing {
            id,
            files,
            complete: true,
        });
    }

    /// Record what a device's thread listed, and tell the receiver when the device became ready,
    /// its part-read capability changed or its listing completed. A listing taken before the device
    /// locked says nothing: the device lists again once it is unlocked.
    fn listed(&self, id: DeviceId, part_reads: bool, files: usize, complete: bool) {
        let mut devices = lock(&self.devices);
        let Some(entry) = devices.get_mut(&id) else {
            return;
        };
        if entry.status.state == DeviceState::Locked {
            return;
        }
        let changed =
            entry.status.state != DeviceState::Ready || entry.status.part_reads != Some(part_reads);
        entry.status.state = DeviceState::Ready;
        entry.status.part_reads = Some(part_reads);
        let completed = complete && !entry.status.complete;
        if complete {
            entry.set_progress(files, true);
        } else if files > entry.status.files {
            // The listing may have grown since the thread took what it answers.
            let done = entry.status.complete;
            entry.set_progress(files, done);
        }
        if changed {
            self.emit(DeviceEvent::Ready { id, part_reads });
        } else if completed {
            self.completed(id, files);
        }
    }

    /// Disconnect every device, join their threads (with `join`; each ends after the call it is
    /// in) and stop delivering events.
    pub(crate) fn shut_down(&self, join: bool) {
        let ids: Vec<DeviceId> = lock(&self.devices).keys().copied().collect();
        for id in ids {
            self.disconnect(id);
        }
        let threads: Vec<JoinHandle<()>> = lock(&self.threads).drain(..).collect();
        if join {
            for thread in threads {
                let _ = thread.join();
            }
        }
        lock(&self.events).stopped = true;
        self.events_ready.notify_all();
        if let Some(forwarder) = lock(&self.forwarder).take() {
            // The forwarder may be waiting to send to a receiver no one drains: do not wait for
            // it. It holds the registry only weakly and ends at its next event or wake.
            drop(forwarder);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connected device: the handle requests are made through. Cloning it is cheap; every clone
/// queues to the same thread. Requests never wait: each returns a [`Pending`] answer at once, or
/// [`DeviceError::Busy`] when the device's queue is full, or [`DeviceError::Unavailable`] once
/// the device is gone.
#[derive(Clone)]
pub struct Device {
    info: DeviceInfo,
    queue: Arc<Queue>,
    progress: Arc<Mutex<ListingProgress>>,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device").field("info", &self.info).finish()
    }
}

impl Device {
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn submit<T>(
        &self,
        priority: Priority,
        work: impl FnOnce(Reply<T>) -> Work,
    ) -> Result<Pending<T>, DeviceError> {
        let (pending, reply, ticket) = pending();
        let job = Job {
            work: work(reply),
            ticket,
        };
        match self.queue.push(priority, job) {
            Ok(()) => Ok(pending),
            Err((_, error)) => Err(error),
        }
    }

    /// The files the device has reported: every file, read again from its catalog, once the
    /// listing is complete, else those reported so far.
    pub fn list(&self, priority: Priority) -> Result<Pending<Listing>, DeviceError> {
        self.submit(priority, Work::List)
    }

    /// How far the device's listing has come, as last reported: a look at shared state that asks
    /// the device nothing. [`DeviceError::Unavailable`] once the device is gone; a locked device's
    /// listing starts again from nothing.
    pub fn progress(&self) -> Result<ListingProgress, DeviceError> {
        match self.queue.closed() {
            Some(error) => Err(error),
            None => Ok(*lock(&self.progress)),
        }
    }

    /// Up to `length` bytes of the file at `path` (a [`DeviceFile::path`]) from `offset`. The
    /// answer is shorter only where the file ends; a read from the end itself answers no bytes,
    /// and one starting past it fails with [`DeviceError::OutOfRange`]. `length` is at most
    /// [`MAX_READ`].
    pub fn read(
        &self,
        path: &str,
        offset: u64,
        length: u64,
        priority: Priority,
    ) -> Result<Pending<Vec<u8>>, DeviceError> {
        if length > MAX_READ {
            return Err(DeviceError::TooLarge);
        }
        let path = path.to_owned();
        self.submit(priority, |reply| Work::Read {
            path,
            offset,
            length,
            reply,
        })
    }

    /// The thumbnail the device keeps for the file at `path`, as encoded bytes.
    pub fn thumbnail(
        &self,
        path: &str,
        priority: Priority,
    ) -> Result<Pending<Vec<u8>>, DeviceError> {
        let path = path.to_owned();
        self.submit(priority, |reply| Work::Thumbnail { path, reply })
    }

    /// Copy the whole file at `path` to `destination`, a path that must not exist, answering the
    /// bytes written. The bytes go to a temporary file beside `destination`, which is given
    /// `destination`'s name once complete, without replacing anything; on failure or cancellation
    /// the temporary file is removed, so no partial file remains. [`Pending::progress`] reports
    /// the bytes written so far, and [`Pending::cancel`] stops it before its next range.
    ///
    /// The copy is not flushed to disk: it suits a cache such as the spool. A copy that must be
    /// durable (Develop's copy of a pick) is written by its caller through the core's one flush,
    /// from ranged reads, as the caller also hashes it.
    pub fn fetch(
        &self,
        path: &str,
        destination: &Path,
        priority: Priority,
    ) -> Result<Pending<u64>, DeviceError> {
        let path = path.to_owned();
        let destination = destination.to_owned();
        self.submit(priority, |reply| Work::Fetch {
            path,
            destination,
            reply,
        })
    }

    /// Read the whole file at `path` the way `transfer` says, for a tool that measures the device
    /// (`cargo xtask device-probe --transfers`). It holds the device's thread until the file is
    /// read and its bytes in memory, so no feature uses it. A download is left at its path for the
    /// caller to delete.
    pub fn time_transfer(
        &self,
        path: &str,
        transfer: Transfer,
        priority: Priority,
    ) -> Result<Pending<TimedTransfer>, DeviceError> {
        let path = path.to_owned();
        self.submit(priority, |reply| Work::Time {
            path,
            transfer,
            reply,
        })
    }
}

/// A device's thread: takes one request at a time from its queue and serves it through the
/// session.
struct Worker {
    id: DeviceId,
    session: Box<dyn Session>,
    registry: std::sync::Weak<Registry>,
    /// Each file's length, from the last listing, and whether that one was complete.
    lengths: HashMap<String, u64>,
    complete: bool,
}

impl Worker {
    fn run(&mut self, queue: &Queue) {
        if let Some(link) = self.session.link()
            && let Some(registry) = self.registry.upgrade()
        {
            registry.linked(self.id, link);
        }
        // List at once, so the device reports ready as soon as it has reported its first files, and
        // whether it answers part reads, before anyone asks. A locked device answers once it is unlocked and asked again.
        let _ = self.list();
        loop {
            match queue.try_pop() {
                Err(_) => return,
                Ok(Some(job)) => self.serve(job),
                Ok(None) => queue.wait(),
            }
        }
    }

    fn list(&mut self) -> Result<Listing, DeviceError> {
        let listing = self.session.list()?;
        self.lengths = (listing.files.iter())
            .map(|f| (f.path(), f.length))
            .collect();
        self.complete = listing.complete;
        if let Some(registry) = self.registry.upgrade() {
            let files = listing.files.len();
            registry.listed(self.id, self.session.part_reads(), files, listing.complete);
        }
        Ok(listing)
    }

    /// The listed length of the file at `path`. One a partial listing lacks is looked for again
    /// only when the listing has moved on since.
    fn length(&mut self, path: &str) -> Result<u64, DeviceError> {
        if let Some(length) = self.lengths.get(path) {
            return Ok(*length);
        }
        let status = self.registry.upgrade().and_then(|r| r.status(self.id));
        let moved = status.is_some_and(|status| {
            status.complete || status.files != self.lengths.len() || status.files == 0
        });
        if !self.complete && moved {
            self.list()?;
        }
        match self.lengths.get(path) {
            Some(length) => Ok(*length),
            None if self.complete => Err(DeviceError::NotFound),
            None => Err(DeviceError::NotYetListed),
        }
    }

    fn serve(&mut self, job: Job) {
        let ticket = job.ticket;
        match job.work {
            Work::Refresh => {
                let _ = self.list();
            }
            Work::List(reply) => reply.send(self.list()),
            Work::Read {
                path,
                offset,
                length,
                reply,
            } => reply.send(self.read(&path, offset, length)),
            Work::Thumbnail { path, reply } => reply.send(
                self.length(&path)
                    .and_then(|_| self.session.thumbnail(&path)),
            ),
            Work::Fetch {
                path,
                destination,
                reply,
            } => reply.send(self.fetch(&path, &destination, &ticket)),
            Work::Time {
                path,
                transfer,
                reply,
            } => reply.send(self.time(&path, &transfer, &ticket)),
        }
    }

    fn read(&mut self, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let total = self.length(path)?;
        if offset > total {
            return Err(DeviceError::OutOfRange);
        }
        let length = length.min(total - offset);
        if length == 0 {
            return Ok(Vec::new());
        }
        if !self.session.part_reads() {
            return Err(DeviceError::NoPartReads);
        }
        let bytes = self.session.read(path, offset, length)?;
        if bytes.len() as u64 != length {
            return Err(DeviceError::Platform(format!(
                "a read answered {} bytes of {length}",
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    /// Read a whole file one way and time it. The digest is taken after the clock stops.
    fn time(
        &mut self,
        path: &str,
        transfer: &Transfer,
        ticket: &Ticket,
    ) -> Result<TimedTransfer, DeviceError> {
        let total = self.length(path)?;
        let mut hash = Sha256::new();
        let (bytes, elapsed) = match transfer {
            Transfer::Ranges { chunk, in_flight } => {
                let mut parts = Vec::new();
                let started = Instant::now();
                self.session.read_ranges(
                    path,
                    total,
                    (*chunk).max(1),
                    (*in_flight).max(1),
                    &mut |part| parts.push(part),
                )?;
                let elapsed = started.elapsed();
                for part in &parts {
                    hash.update(part);
                }
                (parts.iter().map(|part| part.len() as u64).sum(), elapsed)
            }
            Transfer::Download { to } => {
                if to.symlink_metadata().is_ok() {
                    return Err(DeviceError::Exists);
                }
                let started = Instant::now();
                self.session.download(path, to, ticket)?;
                let elapsed = started.elapsed();
                let bytes = std::io::copy(&mut fs::File::open(to)?, &mut hash)?;
                (bytes, elapsed)
            }
        };
        Ok(TimedTransfer {
            bytes,
            elapsed,
            sha256: format!("{:x}", hash.finalize()),
        })
    }

    fn fetch(
        &mut self,
        path: &str,
        destination: &Path,
        ticket: &Ticket,
    ) -> Result<u64, DeviceError> {
        let total = self.length(path)?;
        if ticket.cancelled() {
            return Err(DeviceError::Cancelled);
        }
        if destination.symlink_metadata().is_ok() {
            return Err(DeviceError::Exists);
        }
        let temporary = temporary_beside(destination)?;
        let written = self
            .fetch_to(path, total, &temporary, ticket)
            .and_then(|()| {
                // A fetch withdrawn while its last range was read is not placed either.
                if ticket.cancelled() {
                    return Err(DeviceError::Cancelled);
                }
                place(&temporary, destination)?;
                Ok(total)
            });
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    fn fetch_to(
        &mut self,
        path: &str,
        total: u64,
        temporary: &Path,
        ticket: &Ticket,
    ) -> Result<(), DeviceError> {
        if self.session.part_reads() {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(temporary)?;
            let mut offset = 0;
            while offset < total {
                if ticket.cancelled() {
                    return Err(DeviceError::Cancelled);
                }
                let length = MAX_READ.min(total - offset);
                let bytes = self.read(path, offset, length)?;
                file.write_all(&bytes)?;
                offset += length;
                ticket.set_progress(offset);
            }
        } else {
            self.session.download(path, temporary, ticket)?;
            let length = fs::metadata(temporary)?.len();
            if length != total {
                return Err(DeviceError::Platform(format!(
                    "a download wrote {length} bytes of {total}"
                )));
            }
            ticket.set_progress(total);
        }
        Ok(())
    }
}

/// A name beside `destination` that no one else uses: hidden, and marked as Luxforge's partial
/// copy.
fn temporary_beside(destination: &Path) -> Result<PathBuf, DeviceError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = destination
        .file_name()
        .ok_or(DeviceError::Io {
            kind: std::io::ErrorKind::InvalidInput,
            message: "the destination names no file".into(),
        })?
        .to_string_lossy();
    let parent = destination.parent().unwrap_or(Path::new("."));
    Ok(parent.join(format!(
        ".{name}.{}-{}.luxforge-partial",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

/// Give `temporary` the name `destination` without replacing anything there. A hard link fails
/// when the name is taken; a file system without hard links (FAT, exFAT) is renamed into place
/// after checking the name is free, which leaves only that check's window.
fn place(temporary: &Path, destination: &Path) -> Result<(), DeviceError> {
    match fs::hard_link(temporary, destination) {
        Ok(()) => {
            fs::remove_file(temporary)?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(DeviceError::Exists),
        Err(_) => {
            if destination.symlink_metadata().is_ok() {
                return Err(DeviceError::Exists);
            }
            fs::rename(temporary, destination)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceKind;
    use std::sync::mpsc::sync_channel;

    /// Its thread waits in its first listing until the test ends.
    struct Unlisted(std::sync::mpsc::Receiver<()>);

    impl Session for Unlisted {
        fn link(&self) -> Option<DeviceLink> {
            None
        }
        fn list(&mut self) -> Result<Listing, DeviceError> {
            let _ = self.0.recv();
            Err(DeviceError::Locked)
        }
        fn part_reads(&self) -> bool {
            true
        }
        fn read(&mut self, _: &str, _: u64, _: u64) -> Result<Vec<u8>, DeviceError> {
            unreachable!("nothing is read")
        }
        fn read_ranges(
            &mut self,
            _: &str,
            _: u64,
            _: u64,
            _: usize,
            _: &mut dyn FnMut(Vec<u8>),
        ) -> Result<(), DeviceError> {
            unreachable!("nothing is read")
        }
        fn thumbnail(&mut self, _: &str) -> Result<Vec<u8>, DeviceError> {
            unreachable!("nothing is read")
        }
        fn download(&mut self, _: &str, _: &Path, _: &Ticket) -> Result<(), DeviceError> {
            unreachable!("nothing is read")
        }
    }

    /// A listing the device's thread took before the lock was recorded does not make a locked
    /// device ready, so its unlocking is still said, and before it is ready.
    #[test]
    fn a_listing_that_ends_after_the_lock_leaves_the_device_locked() {
        let (events, receiver) = sync_channel(16);
        let registry = Registry::new(events);
        let (release, held) = sync_channel(0);
        let id = DeviceId::derive("test", "locked");
        let info = DeviceInfo {
            id,
            name: "X100VI".into(),
            kind: DeviceKind::Camera,
        };
        registry.connect(info, true, move || Box::new(Unlisted(held)));
        registry.listed(id, true, 2, true);
        assert_eq!(registry.status(id).unwrap().state, DeviceState::Locked);
        registry.set_locked(id, false);
        registry.listed(id, true, 2, true);
        let next = || receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(next(), DeviceEvent::Connected(_)));
        assert_eq!(next(), DeviceEvent::Unlocked(id));
        assert_eq!(
            next(),
            DeviceEvent::Ready {
                id,
                part_reads: true
            }
        );
        drop(release);
        registry.shut_down(true);
    }
}

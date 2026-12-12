//! What every backend shares: the connected devices and their states, one thread per device
//! serving its queue, the handle callers make requests through, and event delivery.
#![forbid(unsafe_code)]

use crate::{
    DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DeviceState, DeviceStatus,
    MAX_READ, Priority,
    queue::{Job, Pending, Queue, Reply, Ticket, Work, pending},
};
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
};

/// The most events held for a receiver that is not keeping up. Past it they are replaced by one
/// [`DeviceEvent::Resync`].
pub const EVENT_BACKLOG: usize = 64;

/// One device's session, driven by its thread, one call at a time. Every call may block that
/// thread; none is ever made on a caller's thread.
pub(crate) trait Session: Send + 'static {
    /// Every file on the device, once its listing is complete.
    fn list(&mut self) -> Result<Vec<DeviceFile>, DeviceError>;
    /// Whether the device answers part reads, as far as is known.
    fn part_reads(&self) -> bool;
    /// `length` bytes from `offset`, which the caller has checked lie within the file's listed
    /// length, and `length` is at most [`MAX_READ`].
    fn read(&mut self, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError>;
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
}

#[derive(Default)]
struct Events {
    backlog: VecDeque<DeviceEvent>,
    stopped: bool,
}

/// The connected devices of one port.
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
                            if let Some(event) = events.backlog.pop_front() {
                                break Some(event);
                            }
                            if events.stopped {
                                break None;
                            }
                            events = registry
                                .events_ready
                                .wait(events)
                                .unwrap_or_else(PoisonError::into_inner);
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
        };
        lock(&self.devices).insert(
            info.id,
            Entry {
                status: status.clone(),
                queue: queue.clone(),
            },
        );
        self.emit(DeviceEvent::Connected(status));
        let registry = Arc::downgrade(self);
        let id = info.id;
        let name = format!("device-{}", &id.to_hex()[..8]);
        let spawned = thread::Builder::new().name(name).spawn(move || {
            let mut worker = Worker {
                id,
                session: open(),
                registry,
                lengths: None,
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
        let removed = lock(&self.devices).remove(&id);
        if let Some(entry) = removed {
            entry.queue.close(DeviceError::Unavailable);
            self.emit(DeviceEvent::Disconnected(id));
        }
    }

    /// Record that a device locked (`true`) or unlocked, and tell the receiver if it changed.
    pub(crate) fn set_locked(&self, id: DeviceId, locked: bool) {
        let (changed, queue) = {
            let mut devices = lock(&self.devices);
            let Some(entry) = devices.get_mut(&id) else {
                return;
            };
            let was = entry.status.state == DeviceState::Locked;
            let changed = was != locked;
            if changed {
                entry.status.state = if locked {
                    DeviceState::Locked
                } else {
                    DeviceState::Opening
                };
            }
            (changed, entry.queue.clone())
        };
        if changed && !locked {
            // List again, so the device reports ready without waiting for a request.
            queue.refresh();
        }
        if changed {
            self.emit(if locked {
                DeviceEvent::Locked(id)
            } else {
                DeviceEvent::Unlocked(id)
            });
        }
    }

    /// Record a complete listing, and tell the receiver when the device became ready or its
    /// part-read capability changed.
    fn listed(&self, id: DeviceId, part_reads: bool) {
        let changed = {
            let mut devices = lock(&self.devices);
            let Some(entry) = devices.get_mut(&id) else {
                return;
            };
            let changed = entry.status.state != DeviceState::Ready
                || entry.status.part_reads != Some(part_reads);
            entry.status.state = DeviceState::Ready;
            entry.status.part_reads = Some(part_reads);
            changed
        };
        if changed {
            self.emit(DeviceEvent::Ready { id, part_reads });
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

    /// Every file on the device, read again from the device's catalog.
    pub fn list(&self, priority: Priority) -> Result<Pending<Vec<DeviceFile>>, DeviceError> {
        self.submit(priority, Work::List)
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
}

/// A device's thread: takes one request at a time from its queue and serves it through the
/// session.
struct Worker {
    id: DeviceId,
    session: Box<dyn Session>,
    registry: std::sync::Weak<Registry>,
    /// Each file's length, from the last complete listing.
    lengths: Option<HashMap<String, u64>>,
}

impl Worker {
    fn run(&mut self, queue: &Queue) {
        // List at once, so the device reports ready and whether it answers part reads before
        // anyone asks. A locked device answers once it is unlocked and asked again.
        let _ = self.list();
        loop {
            match queue.try_pop() {
                Err(_) => return,
                Ok(Some(job)) => self.serve(job),
                Ok(None) => queue.wait(),
            }
        }
    }

    fn list(&mut self) -> Result<Vec<DeviceFile>, DeviceError> {
        let files = self.session.list()?;
        self.lengths = Some(files.iter().map(|f| (f.path(), f.length)).collect());
        if let Some(registry) = self.registry.upgrade() {
            registry.listed(self.id, self.session.part_reads());
        }
        Ok(files)
    }

    fn length(&mut self, path: &str) -> Result<u64, DeviceError> {
        if self.lengths.is_none() {
            self.list()?;
        }
        self.lengths
            .as_ref()
            .and_then(|lengths| lengths.get(path).copied())
            .ok_or(DeviceError::NotFound)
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

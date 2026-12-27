//! Connected cameras and phones on the index lane (`docs/design/connected-cameras.md`, "Reading
//! from a device"): the port's notifications, and a device's listing as one `index-refresh` job.
//!
//! - **Only with a port.** The lane touches no device until the owner hands it the port
//!   ([`super::Work::Devices`]), which it does only while the `sources.devices` flag is on. Until
//!   then nothing here runs: no subscription, no thread and no call to the port.
//! - **Notifications are hints.** The port sends its events into a small channel that one thread,
//!   `luxforge-index-devices`, drains into a flag and a word to the coordinator. The coordinator
//!   then reads the port's device list, which waits on nothing, marks each device root offline or
//!   online in the index by it, and posts the list to the owner ([`LaneEvent::Devices`]), which
//!   answers `device.list` from the last one. A device is offline from the notification, never
//!   from a read that failed.
//! - **A listing.** The lane takes the device's read queue ([`DeviceReads::queue`]), which the
//!   preview lane shares and which stays open while the device is connected. It asks the port
//!   for the file list, writes a row per supported file from the listing alone and commits
//!   them, then reads the headers of the new and changed files, newest first, on the header
//!   workers ([`super::super::read::read_device_file`]), through the queue, where they wait
//!   behind the loupe's and the visible cells' reads and ahead of the background's.
//! - **By signature.** A file is unchanged when its locator, length and dates are what the index
//!   holds: its row is not written, so its [`FileId`], its picks and its previews stay, and its
//!   header is not read again unless it was still pending. Rows the listing did not see are
//!   dropped only when the listing completes.
//! - **Without part reads.** A device that does not read parts of files hands each file over
//!   whole into the spool, and its header is read from there, in the same order.
//! - **A device that leaves.** A read that fails because the device left, locked or errored ends
//!   the job with `source-unavailable` and what it committed. No row is marked unreadable for it.
use super::{HeaderTask, Input, LaneEvent, Run, Write};
use crate::{
    Error,
    catalog_types::{DeviceLocator, FileId, VolumeId},
    device_reads::{DeviceReads, Stop},
    editor::now_ms,
    index::{
        database::{self, DeviceRoot},
        exclude::kind_of,
        read::{DeviceTask, device_born_ns, device_pending, device_signature},
    },
};
use luxforge_devices::{DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DevicePort};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

/// Events of the port that may wait for the forwarding thread. Each is only a hint to read the
/// device list again, so one the channel refuses loses nothing.
const DEVICE_EVENTS: usize = 16;

/// One device a job lists: the port's identifier for it, its volume, and its name for the job's
/// messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DevicePlan {
    pub id: DeviceId,
    pub volume: VolumeId,
    pub name: String,
}

/// What the port reports now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DevicesNow {
    /// Whether this platform has a backend for connected devices.
    pub supported: bool,
    /// The devices connected, in the port's order.
    pub devices: Vec<DeviceInfo>,
}

/// What a listing learned of a device beyond its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeviceFacts {
    pub device: VolumeId,
    /// Whether the device reads parts of files.
    pub part_reads: bool,
    /// Supported files it lists.
    pub files: u32,
    /// Items it lists that the index does not: other kinds, and hidden files.
    pub hidden: u32,
}

/// The port, the read queues over it and the thread that forwards its notifications.
pub(super) struct Devices {
    pub(super) reads: Arc<DeviceReads>,
    port: Arc<dyn DevicePort>,
    /// Set by the forwarding thread when the port reported a change the coordinator has not read.
    changed: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    /// The channel the port sends into, kept to wake the forwarding thread as the lane stops.
    events: SyncSender<DeviceEvent>,
    forwarder: Option<JoinHandle<()>>,
}

impl Devices {
    /// Subscribe to `reads`' port and start the thread that tells the coordinator, through
    /// `inputs`, that the devices changed. The first report is owed at once.
    pub(super) fn watch(reads: Arc<DeviceReads>, inputs: SyncSender<Input>) -> Result<Self, Error> {
        let port = reads.port().clone();
        let (events, received) = sync_channel::<DeviceEvent>(DEVICE_EVENTS);
        let changed = Arc::new(AtomicBool::new(true));
        let stopping = Arc::new(AtomicBool::new(false));
        let forwarder = {
            let (changed, stopping) = (changed.clone(), stopping.clone());
            thread::Builder::new()
                .name("luxforge-index-devices".into())
                .spawn(move || {
                    while received.recv().is_ok() {
                        if stopping.load(Ordering::SeqCst) {
                            return;
                        }
                        changed.store(true, Ordering::SeqCst);
                        // A full channel refuses the word, but then the coordinator has inputs to
                        // take and looks at the flag after each.
                        let _ = inputs.try_send(Input::Wake);
                    }
                })
                .map_err(|error| {
                    Error::internal(format!("cannot watch connected devices: {error}"))
                })?
        };
        port.subscribe(events.clone());
        Ok(Self {
            reads,
            port,
            changed,
            stopping,
            events,
            forwarder: Some(forwarder),
        })
    }

    /// Whether the port reported a change since the list was last read.
    pub(super) fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }

    /// The devices now, as the port last heard: it waits on nothing.
    pub(super) fn now(&self) -> DevicesNow {
        DevicesNow {
            supported: self.port.supported(),
            devices: self.port.devices(),
        }
    }

    /// Stop the forwarding thread and wait for it. Its receiver drops with it, which ends the
    /// subscription.
    pub(super) fn stop(mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        // Any event wakes it; a full channel means it is about to look at the flag anyway.
        let _ = self
            .events
            .try_send(DeviceEvent::Disconnected(DeviceId::new("")));
        if let Some(forwarder) = self.forwarder.take() {
            let _ = forwarder.join();
        }
    }
}

/// A request's failure as the job reports it.
fn failed(name: &str, error: &DeviceError) -> Error {
    match error {
        DeviceError::Cancelled => Error::cancelled("the listing was cancelled"),
        DeviceError::Unsupported => {
            Error::not_ready("connected devices are not supported on this platform")
        }
        other => Error::source_unavailable(format!("{name} cannot be read: {other}")),
    }
}

/// A listed file the index takes: its place, its kind and what the device says of it.
struct Listed {
    locator: DeviceLocator,
    kind: crate::SourceTag,
    file: DeviceFile,
}

/// Whether the index lists the device file at `path`, and as what: a supported kind by its
/// extension, in no hidden folder and not hidden itself, as a walk of a card lists.
fn listed(device: &VolumeId, file: DeviceFile) -> Option<Listed> {
    if file.path.split('/').any(|part| part.starts_with('.')) {
        return None;
    }
    let kind = kind_of(OsStr::new(file.name()))?;
    let locator = DeviceLocator::new(device.clone(), &file.path).ok()?;
    Some(Listed {
        locator,
        kind,
        file,
    })
}

/// Put the files `unread` names, by their place in `files`, in the order their headers are asked
/// for: newest first, by the modification date or else the creation date, since what was just
/// shot is what a person looks at first; undated files last, and equal dates by path, last first,
/// as a camera numbers its frames. The two header workers each take the next, so the device is
/// asked in this order but for neighbours the workers reach it with at once.
fn newest_first(files: &[Listed], unread: &mut [usize]) {
    unread.sort_by(|a, b| {
        let (a, b) = (&files[*a], &files[*b]);
        let date = |file: &Listed| file.file.modified.or(file.file.created);
        date(b)
            .cmp(&date(a))
            .then_with(|| b.file.path.cmp(&a.file.path))
    });
}

impl Run<'_> {
    /// List the connected device `plan` names, through `reads`: the module documents the steps.
    pub(super) fn device(
        &mut self,
        plan: &DevicePlan,
        reads: &Arc<DeviceReads>,
    ) -> Result<(), Error> {
        self.checkpoint()?;
        self.report.device = Some(plan.volume.clone());
        self.control.set_phase("listing");
        self.control
            .set_progress(None, &format!("listing {}", plan.name));
        let queue = reads.queue(&plan.volume)?;
        let listing = queue
            .device()
            .list()
            .wait()
            .map_err(|error| failed(&plan.name, &error))?;
        queue.learn_part_reads(listing.part_reads);
        self.checkpoint()?;
        let total = listing.files.len();
        let files: Vec<Listed> = listing
            .files
            .into_iter()
            .filter_map(|file| listed(&plan.volume, file))
            .collect();
        let count = u32::try_from(files.len()).unwrap_or(u32::MAX);
        (self.config.post)(LaneEvent::DeviceListed(DeviceFacts {
            device: plan.volume.clone(),
            part_reads: listing.part_reads,
            files: count,
            hidden: u32::try_from(total - files.len()).unwrap_or(u32::MAX),
        }));
        // Rows from the listing alone, reconciled by signature against what the index holds.
        let known: HashMap<String, database::KnownDeviceFile> =
            database::device_files(self.connection, &plan.volume)?
                .into_iter()
                .map(|row| (row.locator.object().to_owned(), row))
                .collect();
        let earlier = database::device_root(self.connection, &plan.volume)?;
        let mut seen: HashSet<FileId> = HashSet::with_capacity(files.len());
        let mut unread = Vec::new();
        for (at, file) in files.iter().enumerate() {
            let signature = device_signature(&file.file);
            let born = device_born_ns(&file.file);
            let row = known.get(file.locator.object());
            if let Some(row) = row {
                seen.insert(row.id);
            }
            match row {
                Some(row) if row.signature == signature && row.born_ns == born => {
                    if row.pending {
                        unread.push(at);
                    }
                    continue;
                }
                Some(_) => self.report.changed += 1,
                None => self.report.added += 1,
            }
            self.batch.push(Write::File(Box::new(device_pending(
                &file.file,
                &file.locator,
                file.kind,
                self.stamp,
            ))));
            unread.push(at);
            if self.batch.due() {
                self.batch.commit(self.connection, &self.config.post)?;
            }
        }
        // The device is there and holds these files; its listing is complete only once the
        // headers are read, so the earlier listing's time stays until then.
        self.batch.push(Write::DeviceRoot(DeviceRoot {
            device: plan.volume.clone(),
            listed_ms: earlier.as_ref().and_then(|root| root.listed_ms),
            file_count: Some(count),
            offline: false,
        }));
        self.batch.commit(self.connection, &self.config.post)?;
        self.report.files += count;

        newest_first(&files, &mut unread);
        self.control.set_phase("reading headers");
        // A header read stops with the job or the lane, wherever it waits.
        let stop: Stop = {
            let (control, lane) = (self.control.clone(), self.stop.clone());
            Arc::new(move || control.is_cancelled() || lane.is_cancelled())
        };
        for at in unread {
            self.checkpoint()?;
            if self.lost.is_some() {
                break;
            }
            let file = &files[at];
            self.read(HeaderTask::Device(Box::new(DeviceTask {
                reads: reads.clone(),
                file: file.file.clone(),
                locator: file.locator.clone(),
                listed: device_pending(&file.file, &file.locator, file.kind, self.stamp),
                stop: stop.clone(),
            })))?;
            self.drain_ready()?;
        }
        self.settle()?;
        self.checkpoint()?;
        if let Some(lost) = self.lost.take() {
            return Err(Error::source_unavailable(format!(
                "{} cannot be read: {lost}",
                plan.name
            )));
        }
        let vanished: Vec<FileId> = known
            .values()
            .map(|row| row.id)
            .filter(|id| !seen.contains(id))
            .collect();
        self.report.removed += u32::try_from(vanished.len()).unwrap_or(u32::MAX);
        if !vanished.is_empty() {
            self.batch.push(Write::Vanished(vanished));
        }
        self.batch.push(Write::DeviceRoot(DeviceRoot {
            device: plan.volume.clone(),
            listed_ms: Some(now_ms()),
            file_count: Some(count),
            offline: false,
        }));
        self.batch.commit(self.connection, &self.config.post)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_types::device_volume;
    use luxforge_devices::ScriptedFile;
    use std::time::{Duration, SystemTime};

    /// Headers are asked for newest first: by the modification date, else the creation date,
    /// undated files last, and frames of one instant by path, last first.
    #[test]
    fn device_source_headers_are_asked_for_newest_first() {
        let at = |seconds: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let volume = device_volume("scripted:Z 6");
        let files: Vec<Listed> = [
            ScriptedFile::new("DCIM/100/A_0001.JPG", *b"a").modified(at(100)),
            ScriptedFile::new("DCIM/100/A_0004.JPG", *b"a"),
            ScriptedFile::new("DCIM/100/A_0003.JPG", *b"a").modified(at(300)),
            ScriptedFile::new("DCIM/100/A_0002.NEF", *b"a").created(at(200)),
            ScriptedFile::new("DCIM/101/A_0005.JPG", *b"a").modified(at(300)),
            ScriptedFile::new("DCIM/100/notes.txt", *b"a").modified(at(900)),
            ScriptedFile::new("DCIM/.trash/A_0009.JPG", *b"a").modified(at(900)),
        ]
        .iter()
        .filter_map(|file| listed(&volume, file.listed().clone()))
        .collect();
        assert_eq!(
            files.len(),
            5,
            "other kinds and hidden folders are not listed"
        );
        let mut order: Vec<usize> = (0..files.len()).collect();
        newest_first(&files, &mut order);
        assert_eq!(
            order
                .iter()
                .map(|at| files[*at].locator.name())
                .collect::<Vec<_>>(),
            [
                "A_0005.JPG",
                "A_0003.JPG",
                "A_0002.NEF",
                "A_0001.JPG",
                "A_0004.JPG"
            ]
        );
    }
}

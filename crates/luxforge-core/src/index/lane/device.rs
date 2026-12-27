//! A connected camera's or phone's listing on the index lane (`docs/design/connected-cameras.md`,
//! "Reading from a device"): one `index-refresh` job that lists the device through the port, writes
//! a row per supported file from the listing alone, then reads each header through ranged reads,
//! newest files first, at background priority.
//!
//! - **While the listing grows.** A device whose card the platform is still reading answers a
//!   partial listing. The job lists again as it grows ([`RELIST`]), each round writing the rows of
//!   what is new and then reading pending headers, newest first, until there is more to list. A
//!   partial round only adds: it drops no row, reports no removal and leaves the root's `listed_ms`
//!   and `file_count` as they were. So that other folders and cards are not kept waiting, a job
//!   whose listing has not completed ends when the owner asks for the lane ([`DeviceRefresh`]'s
//!   `wanted_elsewhere`) or after [`GROWING_JOB`], its report's `listing_complete` false, and the
//!   owner starts the next one.
//! - **Rows first.** Every supported file's row is written from what the device's listing says of
//!   it (name, folder, length, file dates), its header pending, in the lane's batches, before any
//!   header is read, so a view of the device fills at once.
//! - **Signature.** A device file's signature is its place, its length and its file dates (modified
//!   as `modified_ns`, created as `born_ns`). A file whose signature is unchanged keeps its row and
//!   its header: reconnecting reads no header of an unchanged file.
//! - **Headers.** Each new or changed file's header, and each still pending, is read by the header
//!   workers through [`crate::device_source::DeviceFileReader`] into the header reader the disk
//!   path uses, newest first. A device that answers no part reads leaves them pending and the
//!   report says why; a later task reads them from whole-file fetches.
//! - **Gone.** A device that leaves, locks or fails mid-listing ends the job `source-unavailable`
//!   with what it committed, as a cancelled listing keeps its own; its rows stay, its root is
//!   marked offline from the port's notification, not from the failed read, and the next complete
//!   listing drops what is no longer there.
use super::{HeaderTask, Run, Write};
use crate::{
    Error,
    catalog_types::{DeviceKey, DeviceLocator, FileId, FileSignature, IndexReport},
    device_source::device_gone,
    editor::now_ms,
    index::{database, exclude::kind_of, read::DeviceTask},
};
use luxforge_devices::{Device, DeviceError, DeviceFile, Listing, Priority};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How often the coordinator, waiting on a device's listing, looks at its job's cancel.
const LIST_POLL: Duration = Duration::from_millis(50);

/// The least time between two listings of a device whose listing grows: each reconciles every file
/// reported so far.
const RELIST: Duration = Duration::from_millis(500);

/// How often a job with nothing to read looks whether the device's listing has grown.
const GROWTH_POLL: Duration = Duration::from_millis(100);

/// How long one job follows a growing listing before it lets the lane's other work in.
const GROWING_JOB: Duration = Duration::from_secs(30);

/// A connected device's listing as the lane runs it.
pub(crate) struct DeviceRefresh {
    pub job_id: crate::JobId,
    pub control: Arc<crate::jobs::JobControl>,
    pub device: Device,
    pub key: DeviceKey,
    /// What the device calls itself, for its messages.
    pub label: String,
    /// Whether the device answers part reads, as the port last said; `None` before it said.
    pub part_reads: Option<bool>,
    /// Set by the owner while other work waits for the lane.
    pub wanted_elsewhere: Arc<AtomicBool>,
}

/// A row the index holds under the device's root.
struct Known {
    id: FileId,
    signature: FileSignature,
    born_ns: Option<i64>,
    pending: bool,
}

/// Why a device's headers are left pending when it answers no part reads.
pub(crate) const NO_PART_READS: &str =
    "the device does not answer part reads, so headers wait for whole files to be read";

impl Run<'_> {
    /// List the device of `refresh` and read the headers of what is new or changed.
    pub(super) fn device(&mut self, refresh: &DeviceRefresh) -> Result<IndexReport, Error> {
        let outcome = self.list_device(refresh);
        let settled = self.settle();
        let committed = self.batch.commit(self.connection, &self.config.post);
        let gone = self.unavailable.take();
        outcome.and(settled).and(committed)?;
        if let Some(reason) = gone {
            return Err(Error::source_unavailable(reason));
        }
        Ok(std::mem::take(&mut self.report))
    }

    fn list_device(&mut self, refresh: &DeviceRefresh) -> Result<(), Error> {
        self.checkpoint()?;
        let key = refresh.key;
        let earlier = database::device_root(self.connection, key)?;
        // The root first, online, so a view of the device finds it while it is listed.
        self.batch.push(Write::DeviceRoot {
            key,
            listed_ms: earlier.as_ref().and_then(|root| root.listed_ms),
            file_count: earlier.as_ref().and_then(|root| root.file_count),
        });
        self.control.set_phase("listing");
        self.control
            .set_progress(None, &format!("listing {}", refresh.label));
        let begun = Instant::now();
        let mut whole_files = refresh.part_reads == Some(false);
        loop {
            let listed = Instant::now();
            let listing = self.await_device(refresh.device.list(Priority::Background), refresh)?;
            // While it grows, the headers queued so far are not the job's extent.
            self.progress.listing = !listing.complete;
            // The headers read since the last round are written, so what is pending is known.
            self.settle()?;
            self.batch.commit(self.connection, &self.config.post)?;
            let grew = || {
                refresh.device.progress().map(|now| {
                    now.complete || (now.files != listing.files.len() && listed.elapsed() >= RELIST)
                })
            };
            self.round(refresh, &listing, &mut whole_files, &grew)?;
            if listing.complete || self.unavailable.is_some() {
                return Ok(());
            }
            // What this round read is there to see while the next is waited for.
            self.batch.commit(self.connection, &self.config.post)?;
            loop {
                self.checkpoint()?;
                if refresh.wanted_elsewhere.load(Ordering::Relaxed)
                    || begun.elapsed() >= GROWING_JOB
                {
                    self.report.listing_complete = Some(false);
                    return Ok(());
                }
                if grew().map_err(|error| device_refused(refresh, error))? {
                    break;
                }
                self.control.wait_cancelled(GROWTH_POLL);
            }
        }
    }

    /// One listing of the device: the rows of what is new or changed, then the headers still to be
    /// read, newest first, a partial listing's only until `grew` says there is more to list or the
    /// lane is wanted elsewhere. A complete one then drops the rows of files no longer there and
    /// records the root as listed.
    fn round(
        &mut self,
        refresh: &DeviceRefresh,
        listing: &Listing,
        whole_files: &mut bool,
        grew: &dyn Fn() -> Result<bool, DeviceError>,
    ) -> Result<(), Error> {
        let key = refresh.key;
        let volume_id = key.volume_id();
        let known = known_under(self.connection, &key.root())?;
        let mut seen: HashSet<FileId> = HashSet::with_capacity(known.len());
        let mut reads: Vec<DeviceTask> = Vec::new();
        let mut hidden = 0_u32;
        let mut supported = 0_usize;
        let stop = (self.control.clone(), self.stop.clone());
        let waiting = stop.clone();
        let cancelled: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || stop.0.is_cancelled() || stop.1.is_cancelled());
        let pause: Arc<dyn Fn(std::time::Duration) -> bool + Send + Sync> =
            Arc::new(move |pause| waiting.0.wait_cancelled(pause) || waiting.1.is_cancelled());
        for file in &listing.files {
            if file.name.starts_with('.') {
                continue;
            }
            let Some(kind) = kind_of(OsStr::new(&file.name)) else {
                hidden = hidden.saturating_add(1);
                continue;
            };
            let Ok(locator) = DeviceLocator::new(key, &file.path()) else {
                hidden = hidden.saturating_add(1);
                continue;
            };
            supported += 1;
            let (signature, born_ns) = signature_of(file);
            let task = DeviceTask {
                device: refresh.device.clone(),
                locator,
                kind,
                volume_id: volume_id.clone(),
                signature,
                born_ns,
                seen_ms: self.stamp,
                cancelled: cancelled.clone(),
                pause: pause.clone(),
            };
            match known.get(&task.locator.path) {
                Some(row) if row.signature == signature && row.born_ns == born_ns => {
                    seen.insert(row.id);
                    if row.pending {
                        reads.push(task);
                    }
                }
                Some(row) => {
                    seen.insert(row.id);
                    self.report.changed += 1;
                    self.batch.push(Write::File(Box::new(task.pending())));
                    reads.push(task);
                }
                None => {
                    self.report.added += 1;
                    self.batch.push(Write::File(Box::new(task.pending())));
                    reads.push(task);
                }
            }
            if self.batch.due() {
                self.batch.commit(self.connection, &self.config.post)?;
            }
        }
        let supported = u32::try_from(supported).unwrap_or(u32::MAX);
        if (self.report.files, self.report.hidden) != (supported, Some(hidden)) {
            (self.config.post)(super::LaneEvent::DeviceCounted {
                key,
                files: supported,
                hidden,
            });
        }
        self.report.files = supported;
        self.report.hidden = Some(hidden);
        if !listing.complete {
            self.control.set_progress(
                None,
                &format!(
                    "listing {}, {} files so far",
                    refresh.label,
                    super::count(supported as usize)
                ),
            );
        }
        // Every row the listing gave is written before any header is read.
        self.batch.commit(self.connection, &self.config.post)?;

        if *whole_files {
            if !reads.is_empty() {
                self.report.headers_pending = Some(NO_PART_READS.into());
            }
        } else {
            // Newest first: what was just shot is what a person looks for first.
            reads.sort_by(|a, b| {
                b.signature
                    .modified_ns
                    .cmp(&a.signature.modified_ns)
                    .then_with(|| a.locator.path.cmp(&b.locator.path))
            });
            if listing.complete {
                self.control.set_phase("reading headers");
            }
            for task in reads {
                if self.unavailable.is_some() || self.headers_deferred.is_some() {
                    break;
                }
                // What is not read stays pending, for the next round.
                if !listing.complete
                    && (refresh.wanted_elsewhere.load(Ordering::Relaxed) || grew().unwrap_or(true))
                {
                    break;
                }
                self.checkpoint()?;
                self.read(HeaderTask::Device(task))?;
                self.drain_ready()?;
            }
            self.settle()?;
            self.report.headers_pending = self.headers_deferred.take();
            *whole_files = self.report.headers_pending.as_deref() == Some(NO_PART_READS);
        }
        if self.unavailable.is_some() || !listing.complete {
            return Ok(());
        }
        // Complete: drop the rows of files no longer on the device, and record the listing.
        let vanished: Vec<FileId> = known
            .values()
            .map(|row| row.id)
            .filter(|id| !seen.contains(id))
            .collect();
        self.report.removed += vanished.len() as u32;
        if !vanished.is_empty() {
            self.batch.push(Write::Vanished(vanished));
        }
        self.batch.push(Write::DeviceRoot {
            key,
            listed_ms: Some(now_ms()),
            file_count: Some(supported),
        });
        Ok(())
    }

    /// Wait for a device's answer on the coordinator, checking the job's cancel, which withdraws
    /// it. A device that left or locked fails the listing `source-unavailable`.
    fn await_device<T>(
        &mut self,
        request: Result<luxforge_devices::Pending<T>, DeviceError>,
        refresh: &DeviceRefresh,
    ) -> Result<T, Error> {
        let unavailable = |error| device_refused(refresh, error);
        let pending = request.map_err(unavailable)?;
        loop {
            if let Some(answer) = pending.wait_timeout(LIST_POLL) {
                return answer.map_err(unavailable);
            }
            if let Err(error) = self.checkpoint() {
                pending.cancel();
                return Err(error);
            }
        }
    }
}

/// What a device's refusal to list means for its job.
fn device_refused(refresh: &DeviceRefresh, error: DeviceError) -> Error {
    if device_gone(&error) {
        Error::source_unavailable(format!("{} is not available: {error}", refresh.label))
    } else {
        Error::file_access(format!("{} could not be listed: {error}", refresh.label))
    }
}

/// A device file's signature and birth time from its listing: its length, its modification date
/// (else its creation date) in nanoseconds, and its creation date.
fn signature_of(file: &DeviceFile) -> (FileSignature, Option<i64>) {
    let ns = |time: Option<SystemTime>| {
        time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_nanos().min(i64::MAX as u128) as i64)
    };
    let born_ns = ns(file.created);
    (
        FileSignature {
            len: file.length,
            modified_ns: ns(file.modified).or(born_ns).unwrap_or(0),
            identity: None,
        },
        born_ns,
    )
}

/// The rows the index holds under the device's root, by their path on the device.
fn known_under(
    connection: &rusqlite::Connection,
    root: &DeviceLocator,
) -> Result<HashMap<String, Known>, Error> {
    let rows = database::files_under_place(connection, &root.to_stored())?;
    let prefix = format!("{}/", root.to_stored());
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let path = row.path.strip_prefix(&prefix)?.to_owned();
            Some((
                path,
                Known {
                    id: row.id,
                    signature: row.signature,
                    born_ns: row.born_ns,
                    pending: row.pending,
                },
            ))
        })
        .collect())
}

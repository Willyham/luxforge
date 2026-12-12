//! The device spool (`docs/design/connected-cameras.md`, "Reading from a device"): whole files of a
//! connected camera or phone fetched to disk for the work that needs one as a path, under
//! `<catalog>.index/devices/spool/`.
//!
//! - **What uses it.** The 100% check's development where a RAW's embedded preview is not full
//!   size, a RAW with no usable preview developed into its tiers, and, for a device that answers no
//!   part reads, every header and every embedded or loupe read. Once a file is here, the code that
//!   reads files on disk reads it at its spooled path; Develop's copy may take a file from here too
//!   ([`Spool::fetch`]).
//! - **Keyed** by the device, the object's path on it and the signature its listing gave (length
//!   and file dates), so a file changed on the device is fetched again, under a name nothing else
//!   uses: `<device id>-<path hash>-<length>-<modified>.<extension>`.
//! - **Bounded** at [`SPOOL_BUDGET_BYTES`] (2 GiB), least recently used first out, never a file in
//!   use (a [`SpoolLease`] holds it while a reader works from it) and never one being fetched. A
//!   file larger than the whole budget is refused `resource-limit`; a fetch the files in use leave
//!   no room for is `not-ready` and tried again later.
//! - **A cache.** Nothing in the catalog or the index names it. It is emptied the first time it is
//!   used after the preview lane starts, on the worker that uses it (never the owner), and losing
//!   it costs only time. Each fetch is the port's ([`Device::fetch`]): a hidden temporary file beside
//!   the name, linked into place only when whole, removed on failure, disconnect or cancellation, so
//!   a failed fetch leaves no partial file. It is not flushed.
//! - **Waiting.** A fetch waits on the device on the calling thread (a preview worker or the region
//!   worker), looking at its job's cancel every 50 ms, which withdraws the fetch before its next
//!   range. A second caller wanting a file another is fetching waits for that fetch, cancellably,
//!   rather than fetching it twice.
use super::device::{await_answer, device_failure, priority_wait};
use crate::{
    Error,
    catalog_types::{DeviceLocator, FileSignature},
    jobs::JobControl,
};
use luxforge_devices::{Device, Priority};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// The spool's bound: whole RAW files of a few tens of megabytes each.
pub(crate) const SPOOL_BUDGET_BYTES: u64 = 2 << 30;

/// The spool's folder inside the index's folder.
pub(crate) const SPOOL_DIR: &str = "devices/spool";

/// How often a caller waiting for another's fetch of the same file looks again.
const FETCHING_POLL: Duration = Duration::from_millis(50);

/// The spool: see the module documentation.
pub(crate) struct Spool {
    dir: PathBuf,
    budget: u64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Whether what an earlier process left has been removed.
    cleared: bool,
    entries: HashMap<String, Entry>,
    /// The bytes of every entry, those being fetched included.
    used: u64,
    /// Orders use: an entry's `last` is the clock when it was last let go.
    clock: u64,
}

struct Entry {
    bytes: u64,
    leases: usize,
    last: u64,
    /// The spooled file's own signature once it is whole; none while it is fetched.
    ready: Option<FileSignature>,
}

/// A spooled file in use: it is never evicted while a lease holds it.
pub(crate) struct SpoolLease {
    spool: Arc<Spool>,
    name: String,
    path: PathBuf,
    signature: FileSignature,
}

impl SpoolLease {
    /// The spooled file's path, for code that reads files on disk.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The spooled file's own signature on disk (not the device file's), which the region and the
    /// development hold the file to.
    pub(crate) fn signature(&self) -> FileSignature {
        self.signature
    }
}

impl std::fmt::Debug for SpoolLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoolLease")
            .field("path", &self.path)
            .finish()
    }
}

impl Drop for SpoolLease {
    fn drop(&mut self) {
        let mut state = self.spool.lock();
        state.clock += 1;
        let clock = state.clock;
        if let Some(entry) = state.entries.get_mut(&self.name) {
            entry.leases = entry.leases.saturating_sub(1);
            entry.last = clock;
        }
    }
}

impl Spool {
    /// The spool of the index at `index_dir`, bounded at [`SPOOL_BUDGET_BYTES`]. Nothing is read
    /// or removed until it is first used.
    pub(crate) fn new(index_dir: &Path) -> Arc<Self> {
        Self::with_budget(index_dir.join(SPOOL_DIR), SPOOL_BUDGET_BYTES)
    }

    /// A spool in `dir` bounded at `budget` bytes.
    pub(crate) fn with_budget(dir: PathBuf, budget: u64) -> Arc<Self> {
        Arc::new(Self {
            dir,
            budget,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state, with what an earlier process left removed on first use.
    fn ready(&self) -> MutexGuard<'_, State> {
        let mut state = self.lock();
        if !state.cleared {
            state.cleared = true;
            let _ = fs::remove_dir_all(&self.dir);
        }
        state
    }

    /// The bytes the spool holds now, files being fetched included.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        self.lock().used
    }

    /// The name `locator`'s file at `signature` is spooled under.
    fn name(locator: &DeviceLocator, signature: &FileSignature) -> String {
        let hash = Sha256::digest(locator.path.as_bytes());
        let hash: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let extension = locator
            .name()
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .filter(|extension| extension.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("bin");
        format!(
            "{}-{hash}-{}-{}.{}",
            locator.device,
            signature.len,
            signature.modified_ns,
            extension.to_ascii_lowercase()
        )
    }

    /// A lease on `locator`'s file at `signature` when the spool holds it whole now; nothing is
    /// fetched.
    pub(crate) fn cached(
        self: &Arc<Self>,
        locator: &DeviceLocator,
        signature: &FileSignature,
    ) -> Option<SpoolLease> {
        let name = Self::name(locator, signature);
        let mut state = self.ready();
        let entry = state.entries.get_mut(&name)?;
        let ready = entry.ready?;
        entry.leases += 1;
        drop(state);
        Some(self.lease(name, ready))
    }

    fn lease(self: &Arc<Self>, name: String, signature: FileSignature) -> SpoolLease {
        SpoolLease {
            spool: Arc::clone(self),
            path: self.dir.join(&name),
            name,
            signature,
        }
    }

    /// A lease on `locator`'s file at `signature` on `device`: the spooled file when it is here,
    /// else the whole file fetched at `priority` (waiting for another caller's fetch of it rather
    /// than fetching it twice), making room by evicting the least recently used files no one uses.
    /// `resource-limit` for a file larger than the spool's budget; `not-ready` when the files in
    /// use leave no room; `source-unavailable` when the device left, locked or no longer has the
    /// file; `cancelled` once `control` is, which withdraws the fetch and leaves no file.
    pub(crate) fn fetch(
        self: &Arc<Self>,
        device: &Device,
        locator: &DeviceLocator,
        signature: &FileSignature,
        priority: Priority,
        control: &JobControl,
    ) -> Result<SpoolLease, Error> {
        let name = Self::name(locator, signature);
        if signature.len > self.budget {
            return Err(Error::resource_limit(format!(
                "{} is {} bytes, more than the device spool's {} MiB",
                locator.name(),
                signature.len,
                self.budget >> 20
            )));
        }
        let victims = loop {
            control.checkpoint()?;
            let mut state = self.ready();
            match state.entries.get_mut(&name) {
                Some(entry) => {
                    if let Some(ready) = entry.ready {
                        entry.leases += 1;
                        drop(state);
                        return Ok(self.lease(name, ready));
                    }
                    // Another caller fetches it: wait for that fetch, cancellably.
                    drop(state);
                    if control.wait_cancelled(FETCHING_POLL) {
                        return Err(control.cancelled_error());
                    }
                }
                None => {
                    let victims = self.make_room(&mut state, signature.len, locator)?;
                    state.entries.insert(
                        name.clone(),
                        Entry {
                            bytes: signature.len,
                            leases: 1,
                            last: 0,
                            ready: None,
                        },
                    );
                    state.used += signature.len;
                    break victims;
                }
            }
        };
        for victim in victims {
            let _ = fs::remove_file(self.dir.join(victim));
        }
        let fetched = self.fetch_file(device, locator, &name, priority, control);
        let mut state = self.lock();
        match fetched {
            Ok(ready) => {
                if let Some(entry) = state.entries.get_mut(&name) {
                    entry.ready = Some(ready);
                }
                drop(state);
                Ok(self.lease(name, ready))
            }
            Err(error) => {
                if let Some(entry) = state.entries.remove(&name) {
                    state.used = state.used.saturating_sub(entry.bytes);
                }
                drop(state);
                let _ = fs::remove_file(self.dir.join(&name));
                Err(error)
            }
        }
    }

    /// Take the least recently used files no one uses out of the spool until `bytes` more fit;
    /// answers their names, whose files the caller removes once the lock is let go.
    fn make_room(
        &self,
        state: &mut State,
        bytes: u64,
        locator: &DeviceLocator,
    ) -> Result<Vec<String>, Error> {
        let mut victims = Vec::new();
        while state.used + bytes > self.budget {
            let oldest = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.leases == 0 && entry.ready.is_some())
                .min_by_key(|(name, entry)| (entry.last, (*name).clone()))
                .map(|(name, _)| name.clone());
            let Some(oldest) = oldest else {
                // Undo nothing: what was taken out stays out, its files removed by the caller.
                for name in &victims {
                    let _ = fs::remove_file(self.dir.join(name));
                }
                return Err(Error::not_ready(format!(
                    "{} waits for room in the device spool, which files in use fill",
                    locator.name()
                )));
            };
            if let Some(entry) = state.entries.remove(&oldest) {
                state.used = state.used.saturating_sub(entry.bytes);
            }
            victims.push(oldest);
        }
        Ok(victims)
    }

    /// Fetch the whole file to `name` in the spool through the port, which leaves no partial file;
    /// answers the spooled file's own signature.
    fn fetch_file(
        &self,
        device: &Device,
        locator: &DeviceLocator,
        name: &str,
        priority: Priority,
        control: &JobControl,
    ) -> Result<FileSignature, Error> {
        fs::create_dir_all(&self.dir)
            .map_err(|error| crate::atomic_file::file_error(self.dir.display(), error.kind()))?;
        let destination = self.dir.join(name);
        // A file of this name is one this process never recorded: a fetch whose record was lost.
        let _ = fs::remove_file(&destination);
        let pending = priority_wait(control, || {
            device.fetch(&locator.path, &destination, priority)
        })
        .and_then(|pending| await_answer(pending, control))
        .map_err(|error| device_failure(locator, error, control))?;
        let _ = pending;
        let metadata = fs::metadata(&destination)
            .map_err(|error| crate::atomic_file::file_error(destination.display(), error.kind()))?;
        Ok(FileSignature::of(&metadata))
    }

    /// Whether the spool holds a file of `locator` at `signature`, whole.
    #[cfg(test)]
    pub(crate) fn holds(&self, locator: &DeviceLocator, signature: &FileSignature) -> bool {
        self.lock()
            .entries
            .get(&Self::name(locator, signature))
            .is_some_and(|entry| entry.ready.is_some())
    }

    /// The files in the spool's folder now.
    #[cfg(test)]
    pub(crate) fn files_on_disk(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.dir)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    }
}

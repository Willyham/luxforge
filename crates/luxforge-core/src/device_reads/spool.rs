//! The spool: whole device files on disk, for the work that needs a file as a path
//! (`docs/design/connected-cameras.md`, "The spool").
//!
//! `<catalog>.index/devices/spool/` holds each file under a name made from its device, its place
//! and its signature, with the signature's modification time as the file's own, so the readers of
//! files on disk take a spooled file for the file the index recorded
//! ([`FileSignature::unchanged`]). It is a cache and nothing names it: not the catalog, not the
//! index.
//!
//! - **Bounded.** The files held and being filled never pass the spool's bytes
//!   ([`SPOOL_BYTES`]): a fill reserves the file's listed length first, removing the least
//!   recently used files nothing holds until it fits, and waits while the files that remain are
//!   all held. A file larger than the whole spool is refused `resource-limit`.
//! - **Held while read.** A [`Spooled`] keeps its file from eviction until it is dropped; a
//!   worker holds one file at a time and waits for room holding none, so the wait always ends.
//! - **Emptied on first use.** Whatever an earlier process left is removed by the first fill, on
//!   the worker that asks, never on the owner.
//! - **One fill a file.** A second caller for a file being filled waits for that fill.
use super::queue::Stop;
use crate::{
    Error,
    atomic_file::file_error,
    catalog_types::{DeviceLocator, FileSignature},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, UNIX_EPOCH},
};

/// The most bytes the spool holds.
pub(crate) const SPOOL_BYTES: u64 = 2 << 30;

/// The spool's place inside the index directory.
pub(crate) fn spool_dir(index_dir: &Path) -> PathBuf {
    index_dir.join("devices").join("spool")
}

struct Entry {
    bytes: u64,
    /// When it was last held, by the spool's own count.
    used: u64,
    /// How many [`Spooled`] hold it.
    holds: usize,
    /// Whether its file is whole; false while it is being filled.
    ready: bool,
}

#[derive(Default)]
struct State {
    emptied: bool,
    entries: HashMap<String, Entry>,
    /// The bytes of every entry, ready or being filled.
    bytes: u64,
    clock: u64,
    /// The most bytes ever held or reserved at once.
    #[cfg(test)]
    peak: u64,
    /// How many files were filled.
    #[cfg(test)]
    fills: u64,
}

/// The spool. See the module documentation.
pub(crate) struct Spool {
    dir: PathBuf,
    budget: u64,
    state: Mutex<State>,
    changed: Condvar,
}

/// A spooled file, held against eviction until this is dropped.
pub(crate) struct Spooled {
    spool: Arc<Spool>,
    name: String,
    path: PathBuf,
}

impl Spooled {
    /// The file: the device file's bytes, with its signature's length and modification time.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Spooled {
    fn drop(&mut self) {
        let mut state = self.spool.lock();
        if let Some(entry) = state.entries.get_mut(&self.name) {
            entry.holds = entry.holds.saturating_sub(1);
        }
        self.spool.changed.notify_all();
    }
}

impl Spool {
    pub(crate) fn new(dir: PathBuf, budget: u64) -> Arc<Self> {
        Arc::new(Self {
            dir,
            budget,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The name a device file is spooled under: its device, its place and its signature.
    pub(crate) fn name(locator: &DeviceLocator, signature: &FileSignature) -> String {
        let mut hash = Sha256::new();
        hash.update(locator.device().as_str().as_bytes());
        hash.update([0]);
        hash.update(locator.object().as_bytes());
        hash.update([0]);
        hash.update(signature.len.to_le_bytes());
        hash.update(signature.modified_ns.to_le_bytes());
        hash.finalize()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Where the file named `name` is spooled, whether or not it is there now.
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Wake every caller waiting for room or for another's fill, to look at its cancellation.
    pub(crate) fn wake(&self) {
        let _state = self.lock();
        self.changed.notify_all();
    }

    /// The file `name` of `signature`, held: the one spooled already, else filled by `fill`,
    /// which writes the whole file at the path it is given, where nothing is. A fill that fails
    /// leaves nothing and frees what it reserved.
    pub(crate) fn hold(
        self: &Arc<Self>,
        name: &str,
        signature: &FileSignature,
        stop: &Stop,
        fill: impl FnOnce(&Path) -> Result<(), Error>,
    ) -> Result<Spooled, Error> {
        let bytes = signature.len;
        if bytes > self.budget {
            return Err(Error::resource_limit(format!(
                "a file of {bytes} bytes is larger than the {} the spool for device files holds",
                self.budget
            )));
        }
        let path = self.path(name);
        let mut state = self.lock();
        loop {
            if stop() {
                return Err(Error::cancelled("the device read was cancelled"));
            }
            if !state.emptied {
                self.empty()?;
                state.emptied = true;
            }
            state.clock += 1;
            let now = state.clock;
            match state.entries.get_mut(name) {
                Some(entry) if entry.ready => {
                    entry.holds += 1;
                    entry.used = now;
                    return Ok(self.spooled(name, path));
                }
                // Another caller fills it: wait for that fill.
                Some(_) => {}
                None => {
                    self.evict(&mut state, bytes);
                    if state.bytes + bytes <= self.budget {
                        break;
                    }
                    // Everything left is held: wait for a holder to let go.
                }
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.bytes += bytes;
        #[cfg(test)]
        {
            state.peak = state.peak.max(state.bytes);
            state.fills += 1;
        }
        let used = state.clock;
        state.entries.insert(
            name.to_owned(),
            Entry {
                bytes,
                used,
                holds: 1,
                ready: false,
            },
        );
        drop(state);
        // A file left where this one goes is nobody's: the spool's entries are the truth.
        let _ = fs::remove_file(&path);
        let filled = fill(&path).and_then(|()| stamp(&path, signature));
        let mut state = self.lock();
        let result = match filled {
            Ok(()) => {
                if let Some(entry) = state.entries.get_mut(name) {
                    entry.ready = true;
                }
                Ok(self.spooled(name, path))
            }
            Err(error) => {
                let _ = fs::remove_file(&path);
                state.entries.remove(name);
                state.bytes -= bytes;
                Err(error)
            }
        };
        drop(state);
        self.changed.notify_all();
        result
    }

    fn spooled(self: &Arc<Self>, name: &str, path: PathBuf) -> Spooled {
        Spooled {
            spool: self.clone(),
            name: name.to_owned(),
            path,
        }
    }

    /// Remove what an earlier process left and make the directory.
    fn empty(&self) -> Result<(), Error> {
        match fs::remove_dir_all(&self.dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(file_error(self.dir.display(), error.kind())),
        }
        fs::create_dir_all(&self.dir).map_err(|error| file_error(self.dir.display(), error.kind()))
    }

    /// Remove the least recently used files nothing holds until `more` bytes fit, or none is
    /// left to remove.
    fn evict(&self, state: &mut State, more: u64) {
        while state.bytes + more > self.budget {
            let Some(oldest) = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.ready && entry.holds == 0)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(name, _)| name.clone())
            else {
                return;
            };
            if let Some(entry) = state.entries.remove(&oldest) {
                state.bytes -= entry.bytes;
            }
            let _ = fs::remove_file(self.path(&oldest));
        }
    }

    /// The bytes held or reserved now, the most there ever were, and how many files were filled.
    #[cfg(test)]
    pub(crate) fn usage(&self) -> (u64, u64, u64) {
        let state = self.lock();
        (state.bytes, state.peak, state.fills)
    }
}

/// Check the spooled file at `path` holds the bytes `signature` counts and give it the
/// signature's modification time, so it is the file the index recorded to whoever stats it.
fn stamp(path: &Path, signature: &FileSignature) -> Result<(), Error> {
    let failed = |error: std::io::Error| file_error(path.display(), error.kind());
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(failed)?;
    let length = file.metadata().map_err(failed)?.len();
    if length != signature.len {
        return Err(Error::source_unavailable(format!(
            "the device handed over {length} bytes of a file it listed as {}",
            signature.len
        )));
    }
    let ns = signature.modified_ns;
    let since = Duration::from_nanos(ns.unsigned_abs());
    let modified = if ns >= 0 {
        UNIX_EPOCH.checked_add(since)
    } else {
        UNIX_EPOCH.checked_sub(since)
    }
    .unwrap_or(UNIX_EPOCH);
    file.set_modified(modified).map_err(failed)?;
    // A file system that keeps coarser times would make the file look changed to its readers.
    let kept = FileSignature::of(&file.metadata().map_err(failed)?);
    if kept.modified_ns != ns {
        return Err(Error::file_access(format!(
            "{}: the file system does not keep the modification time {modified:?}",
            path.display()
        )));
    }
    Ok(())
}

//! Copy all to folder… ([connected cameras](../../../../docs/design/connected-cameras.md#copying-everything-to-a-folder)):
//! what Select's title bar offers for the connected camera or phone it shows, what it says while a
//! `device.sync` job copies, and the notice the job's end leaves. The owner does all of the copying
//! and counting; this words its job's progress and its report.
use super::{
    long_work::LongWorkState,
    select::{ReadSource, SelectState, device_read, file_name, shown_path, thousands},
};
use luxforge_core::catalog_types::{DeviceKey, SyncReport, ViewSource};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The button's label, in the title bar and in the connection notice.
pub(crate) const COPY_ALL: &str = "Copy all to folder\u{2026}";
/// A folder's name longer than this is cut short in the title bar and the notices.
const MAX_FOLDER_CHARS: usize = 28;

/// A copy this desktop asked for and has not heard the end of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyAll {
    /// The device's name.
    pub(crate) name: String,
    pub(crate) folder: PathBuf,
    /// Its `device.sync` job, once the request is answered.
    pub(crate) job: Option<String>,
}

/// The title bar's place for copying everything: the button, or the copy that runs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CopyAllModel {
    Offer {
        device_id: DeviceKey,
        name: String,
    },
    Running {
        /// "Copying 120 of 2,587 to Backup".
        label: String,
        /// The device and the whole folder.
        tooltip: String,
        /// What Cancel stops, once the request is answered.
        job: Option<String>,
    },
}

/// What a finished, cancelled or refused copy says over Select's centre until it is dismissed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopiedNotice {
    pub(crate) title: String,
    pub(crate) body: String,
    /// Something was not copied.
    pub(crate) error: bool,
}

/// The title bar's copy: the shown device's, running or offered while the device can be read;
/// over any other source, a copy that runs.
pub(crate) fn derive(state: &SelectState, work: &LongWorkState) -> Option<CopyAllModel> {
    let shown = match &state.reading {
        Some(ReadSource::Device { device_id, .. }) => Some(*device_id),
        Some(_) => None,
        None => match state.query.as_ref().map(|query| &query.source) {
            Some(ViewSource::Device { device_id }) => Some(*device_id),
            _ => None,
        },
    };
    if let Some(id) = shown {
        if let Some(copy) = state.copying.get(&id) {
            return Some(running(copy, state, work));
        }
        if let Some(ReadSource::Device { device_id, name }) =
            state.connected_device(id).and_then(device_read)
        {
            return Some(CopyAllModel::Offer { device_id, name });
        }
    }
    state
        .copying
        .values()
        .next()
        .map(|copy| running(copy, state, work))
}

fn running(copy: &CopyAll, state: &SelectState, work: &LongWorkState) -> CopyAllModel {
    let entry = copy
        .job
        .as_deref()
        .and_then(|job| work.job(job))
        .map(|job| &job.entry);
    // Its own words, "Copying 120 of 2,587", once it counts; it lists the device first.
    let count = entry
        .filter(|entry| entry.phase.as_deref() == Some("copying"))
        .and_then(|entry| entry.progress.as_ref())
        .and_then(|progress| progress.message.as_deref());
    CopyAllModel::Running {
        label: format!(
            "{} to {}",
            count.unwrap_or("Copying"),
            folder_name(&copy.folder)
        ),
        tooltip: format!(
            "{} to {}",
            copy.name,
            shown_path(&copy.folder, state.home.as_deref())
        ),
        job: copy.job.clone(),
    }
}

/// The folder as a sentence names it: its last component, cut short when long.
fn folder_name(folder: &Path) -> String {
    let name = file_name(folder);
    if name.chars().count() <= MAX_FOLDER_CHARS {
        return name;
    }
    let mut short: String = name.chars().take(MAX_FOLDER_CHARS - 1).collect();
    short.push('\u{2026}');
    short
}

/// "2,587 files copied to Backup", or that everything was there already: the notice's title and
/// the status bar's sentence.
pub(crate) fn copied_sentence(report: &SyncReport) -> String {
    let folder = folder_name(&report.folder);
    if report.copied == 0 && report.not_copied == 0 && report.skipped > 0 {
        return format!("Everything is already in {folder}");
    }
    let noun = if report.copied == 1 { "file" } else { "files" };
    format!("{} {noun} copied to {folder}", thousands(report.copied))
}

/// A request the owner refused.
pub(crate) fn refused(copy: &CopyAll, error: &str) -> CopiedNotice {
    CopiedNotice {
        title: format!("Could not copy to {}", folder_name(&copy.folder)),
        body: sentence(error),
        error: true,
    }
}

/// A copy's end, from its job's record.
pub(crate) fn ended(copy: &CopyAll, result: &Result<Value, String>) -> CopiedNotice {
    let record = match result {
        Ok(record) => record,
        Err(error) => return refused(copy, error),
    };
    match record["status"].as_str() {
        Some("ready") => match serde_json::from_value::<SyncReport>(record["result"].clone()) {
            Ok(report) => copied(&report),
            Err(error) => refused(copy, &format!("its result was not understood: {error}")),
        },
        Some("cancelled") => CopiedNotice {
            title: format!("Copying to {} cancelled", folder_name(&copy.folder)),
            body: "The files already copied stay there. Copying again skips them.".to_owned(),
            error: false,
        },
        _ => refused(
            copy,
            record["error"]["message"]
                .as_str()
                .unwrap_or("the copy failed"),
        ),
    }
}

fn copied(report: &SyncReport) -> CopiedNotice {
    let mut counts = Vec::new();
    if report.skipped > 0 {
        counts.push(format!("{} already there", thousands(report.skipped)));
    }
    if report.not_copied > 0 {
        counts.push(format!("{} not copied", thousands(report.not_copied)));
    }
    let mut parts = Vec::new();
    if !counts.is_empty() {
        parts.push(format!("{}.", counts.join(" \u{b7} ")));
    }
    if let Some(stopped) = &report.stopped {
        parts.push(sentence(stopped));
    }
    if let Some(first) = report.conflicts.first() {
        parts.push(format!(
            "A different file is already at {first}{}; left as it was.",
            others(report.conflict_count)
        ));
    }
    if let Some(first) = report.failed.first() {
        parts.push(sentence(&format!(
            "{}{}: {}",
            first.path,
            others(report.failed_count),
            first.error
        )));
    }
    if parts.is_empty() {
        parts.push("Nothing was added to the catalog.".to_owned());
    }
    CopiedNotice {
        title: copied_sentence(report),
        body: parts.join(" "),
        error: report.not_copied > 0,
    }
}

/// " and 2 others" after the first of `count`.
fn others(count: u32) -> String {
    match count.saturating_sub(1) {
        0 => String::new(),
        1 => " and 1 other".to_owned(),
        more => format!(" and {} others", thousands(more)),
    }
}

/// `text` begun with a capital and ended with a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim_end_matches('.');
    let mut chars = text.chars();
    let first = chars.next().map(char::to_uppercase);
    let mut said: String = first.into_iter().flatten().chain(chars).collect();
    said.push('.');
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(copied: u32, skipped: u32) -> SyncReport {
        serde_json::from_value(serde_json::json!({
            "device_id": DeviceKey(luxforge_devices::DeviceId::derive("test", "X100VI")), "folder": "/Volumes/Backup", "files": copied + skipped,
            "copied": copied, "skipped": skipped, "not_copied": 0, "conflict_count": 0,
            "conflicts": [], "failed_count": 0, "failed": [], "bytes": 0
        }))
        .unwrap()
    }

    #[test]
    fn copy_all_words_its_report() {
        let all = copied(&report(2587, 0));
        assert_eq!(all.title, "2,587 files copied to Backup");
        assert_eq!(all.body, "Nothing was added to the catalog.");
        assert!(!all.error);
        assert_eq!(
            copied(&report(0, 12)).title,
            "Everything is already in Backup"
        );
        let mut part = report(1, 12);
        part.not_copied = 3;
        part.stopped = Some("X100VI was disconnected".into());
        part.conflict_count = 2;
        part.conflicts = vec!["DCIM/100_FUJI/DSCF0001.RAF".into()];
        let part = copied(&part);
        assert_eq!(part.title, "1 file copied to Backup");
        assert_eq!(
            part.body,
            "12 already there \u{b7} 3 not copied. X100VI was disconnected. A different file is \
             already at DCIM/100_FUJI/DSCF0001.RAF and 1 other; left as it was."
        );
        assert!(part.error);
    }
}

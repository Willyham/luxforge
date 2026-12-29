//! The facts of the last large sources read, kept compactly on the owner so a changed filter, sort
//! or grouping and the facet counts beside it stop reading the catalog and the index again (P13,
//! performance rule 14).
//!
//! One table of photographs and one of files are held at most, each of a source of
//! [`WORTH_KEEPING`] to [`MOST_KEPT`] items, in about 80 bytes an item and its name (and, for a
//! file, its path): bodies, folders, lenses, places, positions and exposures are stored once each
//! by index. A table answers only for exactly what it was read from:
//!
//! - photographs, for the statement and parameters that read them while nothing has written the
//!   catalog since ([`written`]: any row changed through the owner's connection, or any commit
//!   through another);
//! - files, for the same scopes at the same index revision, the stamp every view of files is
//!   stale by. Their picks, developed originals and availability are the catalog's and the
//!   roots', and are never held here.
//!
//! A table that no longer answers is dropped before its replacement is read, and losing one costs
//! only the reading.

use super::candidates::{Candidates, Extra, Names};
use crate::{
    Error, SourceTag,
    catalog_types::{
        AssetRowId, BodyIndex, Exposure, FileAvailability, FileId, FolderIndex, FrameFacts,
        GeoPosition, LocalDay, ViewItem,
    },
};
use rusqlite::Connection;
use std::collections::HashMap;

/// A smaller source is read in a few milliseconds, and does not displace a large one's table. Every
/// source is held in the unit tests, so each comparison with their model is of held facts too.
const WORTH_KEEPING: usize = if cfg!(test) { 1 } else { 1_000 };
/// The most items a table holds, about 25 MB of photographs or 50 MB of files with their paths; a larger source is read each time.
const MOST_KEPT: usize = 250_000;
/// An index that names nothing.
const NONE: u32 = u32::MAX;

/// How far the database behind `connection` has been written: the rows this connection has changed
/// and the counter SQLite moves for every other connection's commit.
pub(super) fn written(connection: &Connection) -> Result<(u64, i64), Error> {
    let others = connection
        .prepare_cached("PRAGMA data_version")?
        .query_row([], |row| row.get(0))?;
    Ok((connection.total_changes(), others))
}

/// What a table was read from; an equal key reads the same rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key {
    /// The statements and their parameters.
    pub read: Vec<(String, Vec<String>)>,
    /// How far what they read had been written: [`written`], or the index's revision.
    pub at: (u64, i64),
}

/// The tables held: the last large source of photographs and of files.
#[derive(Default)]
pub(super) struct Held {
    photos: Option<(Key, Table)>,
    files: Option<(Key, Table)>,
}

impl Held {
    fn slot(&mut self, over_files: bool) -> &mut Option<(Key, Table)> {
        if over_files {
            &mut self.files
        } else {
            &mut self.photos
        }
    }

    /// The items read under `key`, and each file's path; none, with a table of an earlier writing
    /// dropped, when they are not held.
    pub fn get(&mut self, over_files: bool, key: &Key) -> Option<(Candidates, Vec<Box<str>>)> {
        let slot = self.slot(over_files);
        match slot {
            Some((held, table)) if held == key => Some(table.unpack(over_files)),
            Some((held, _)) if held.at != key.at => {
                *slot = None;
                None
            }
            _ => None,
        }
    }

    /// Hold what was read under `key` when it is worth it. `paths` are the files', in order, and
    /// empty for photographs.
    pub fn keep(&mut self, key: Key, read: &Candidates, paths: &[Box<str>]) {
        if (WORTH_KEEPING..=MOST_KEPT).contains(&read.facts.len()) {
            let slot = self.slot(read.over_files);
            *slot = None;
            *slot = Some((key, Table::pack(read, paths)));
        }
    }
}

/// One item.
struct Packed {
    row: i64,
    instant_ms: i64,
    developed_ms: i64,
    last_edited_ms: i64,
    /// Where its name, and its path when it has one, end in [`Table::text`]; each starts where the
    /// one before it ends.
    name_end: u32,
    path_end: u32,
    folder: FolderIndex,
    body: BodyIndex,
    day: i32,
    position: u32,
    exposure: u32,
    lens: u32,
    place: u32,
    kind: SourceTag,
    availability: FileAvailability,
    dated: bool,
    dayed: bool,
    merged: bool,
    in_catalog: bool,
    edited: bool,
}

/// A source's items, packed.
struct Table {
    rows: Vec<Packed>,
    text: String,
    /// Files' lengths, in order; empty for photographs.
    lens: Vec<u64>,
    positions: Vec<GeoPosition>,
    exposures: Vec<Exposure>,
    names: Names,
}

/// An exposure's bits, so equal ones are stored once.
fn exposure_key(exposure: &Exposure) -> [Option<u32>; 6] {
    [
        exposure.time_s.map(f32::to_bits),
        exposure.f_number.map(f32::to_bits),
        exposure.iso,
        exposure.bias_ev.map(f32::to_bits),
        exposure.focal_mm.map(f32::to_bits),
        exposure.focal_35mm_mm.map(f32::to_bits),
    ]
}

impl Table {
    /// Pack items as they were read: `facts` in the order of the items, nothing picked or decided.
    fn pack(read: &Candidates, paths: &[Box<str>]) -> Self {
        let mut table = Self {
            rows: Vec::with_capacity(read.facts.len()),
            text: String::new(),
            lens: Vec::with_capacity(paths.len()),
            positions: Vec::new(),
            exposures: Vec::new(),
            names: read.names.clone(),
        };
        let mut exposures = HashMap::new();
        for (at, (fact, extra)) in read.facts.iter().zip(read.extras()).enumerate() {
            let row = match fact.item {
                ViewItem::File(file) => file.0,
                ViewItem::Photo(row) => row.0,
                ViewItem::Input(_) => unreachable!("a source holds files or photographs"),
            };
            table.text.push_str(&fact.name);
            let name_end = table.text.len() as u32;
            if let Some(path) = paths.get(at) {
                table.text.push_str(path);
                table.lens.push(extra.len.unwrap_or(0));
            }
            let position = fact.position.as_ref().map_or(NONE, |position| {
                table.positions.push(*position);
                table.positions.len() as u32 - 1
            });
            let exposure = *exposures
                .entry(exposure_key(&fact.exposure))
                .or_insert_with(|| {
                    table.exposures.push(fact.exposure);
                    table.exposures.len() as u32 - 1
                });
            table.rows.push(Packed {
                row,
                instant_ms: fact.instant_ms.unwrap_or(0),
                developed_ms: extra.developed_ms,
                last_edited_ms: extra.last_edited_ms,
                name_end,
                path_end: table.text.len() as u32,
                folder: fact.folder,
                body: fact.body,
                day: fact.local_day.map_or(0, |day| day.0),
                position,
                exposure,
                lens: extra.lens.unwrap_or(NONE),
                place: extra.place.unwrap_or(NONE),
                kind: extra.kind,
                availability: extra.availability,
                dated: fact.instant_ms.is_some(),
                dayed: fact.local_day.is_some(),
                merged: fact.merged,
                in_catalog: extra.in_catalog,
                edited: extra.edited,
            });
        }
        table.text.shrink_to_fit();
        table.positions.shrink_to_fit();
        table
    }

    /// The items as they were read, and each file's path.
    fn unpack(&self, over_files: bool) -> (Candidates, Vec<Box<str>>) {
        let count = self.rows.len();
        let mut read = Candidates::new(over_files, self.names.clone(), count);
        let mut paths = Vec::with_capacity(self.lens.len());
        let named = |index: u32| (index != NONE).then_some(index);
        let mut start = 0;
        for (at, row) in self.rows.iter().enumerate() {
            let (name_end, path_end) = (row.name_end as usize, row.path_end as usize);
            let name: Box<str> = self.text[start..name_end].into();
            let len = self.lens.get(at).copied();
            if len.is_some() {
                paths.push(self.text[name_end..path_end].into());
            }
            start = path_end;
            read.push(
                FrameFacts {
                    merged: row.merged,
                    item: if over_files {
                        ViewItem::File(FileId(row.row))
                    } else {
                        ViewItem::Photo(AssetRowId(row.row))
                    },
                    folder: row.folder,
                    name,
                    instant_ms: row.dated.then_some(row.instant_ms),
                    local_day: row.dayed.then_some(LocalDay(row.day)),
                    position: named(row.position).map(|index| self.positions[index as usize]),
                    body: row.body,
                    exposure: self.exposures[row.exposure as usize],
                },
                Extra {
                    kind: row.kind,
                    len,
                    lens: named(row.lens),
                    place: named(row.place),
                    picked: false,
                    in_catalog: row.in_catalog,
                    edited: row.edited,
                    developed_ms: row.developed_ms,
                    last_edited_ms: row.last_edited_ms,
                    availability: row.availability,
                    decided: false,
                },
            );
        }
        (read, paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_types::Exposure;

    fn read(over_files: bool, count: i64) -> (Candidates, Vec<Box<str>>) {
        let mut read = Candidates::new(over_files, Names::default(), 0);
        let mut paths = Vec::new();
        for row in 0..count {
            // Every optional fact is present on some items and absent on others.
            let some = |every: i64| row % every == 0;
            read.push(
                FrameFacts {
                    merged: some(7),
                    item: if over_files {
                        ViewItem::File(FileId(row * 3))
                    } else {
                        ViewItem::Photo(AssetRowId(row * 3))
                    },
                    folder: FolderIndex(row as u32 % 4),
                    name: format!("Ä{}.NEF", "x".repeat(row as usize % 5)).into(),
                    instant_ms: some(2).then_some(row - 5),
                    local_day: some(2).then_some(LocalDay(-(row as i32))),
                    position: some(3).then_some(GeoPosition {
                        lat: row as f64,
                        lon: -1.5,
                        alt_m: some(6).then_some(2.0),
                    }),
                    body: BodyIndex(row as u32 % 2),
                    exposure: Exposure {
                        iso: some(4).then_some(100 + row as u32 % 8),
                        bias_ev: some(5).then_some(-0.0),
                        ..Exposure::default()
                    },
                },
                Extra {
                    kind: if some(2) {
                        SourceTag::Raw
                    } else {
                        SourceTag::Jpeg
                    },
                    len: over_files.then_some(row as u64 * 1_000),
                    lens: some(3).then_some(row as u32),
                    place: some(4).then_some(0),
                    picked: false,
                    in_catalog: !over_files,
                    edited: some(5),
                    developed_ms: row * 10,
                    last_edited_ms: row * 11,
                    availability: if some(3) {
                        FileAvailability::Missing
                    } else {
                        FileAvailability::Available
                    },
                    decided: false,
                },
            );
            if over_files {
                paths.push(format!("/a/{row}.NEF").into());
            }
        }
        (read, paths)
    }

    fn key(read: &str, at: u64) -> Key {
        Key {
            read: vec![(read.to_owned(), Vec::new())],
            at: (at, 0),
        }
    }

    /// Held facts are the ones read, item for item and field for field, for each kind of source.
    #[test]
    fn browse_held_facts_are_the_ones_read() {
        for over_files in [false, true] {
            let mut held = Held::default();
            let (read, paths) = read(over_files, 60);
            held.keep(key("all", 1), &read, &paths);
            let (again, again_paths) = held.get(over_files, &key("all", 1)).expect("held");
            assert_eq!(again.facts, read.facts);
            assert_eq!(
                format!("{:?}", again.extras()),
                format!("{:?}", read.extras())
            );
            assert_eq!(again_paths, paths);
            assert!(held.get(!over_files, &key("all", 1)).is_none());
        }
    }

    /// A table answers for its own source at its own writing alone; a later writing drops it, and
    /// another source at the same one does not.
    #[test]
    fn browse_held_facts_answer_only_what_they_were_read_from() {
        let mut held = Held::default();
        held.keep(key("all", 1), &read(false, 5).0, &[]);
        assert!(held.get(false, &key("missing", 1)).is_none());
        assert!(held.get(false, &key("all", 1)).is_some());
        assert!(held.get(false, &key("all", 2)).is_none());
        assert!(held.photos.is_none(), "a table past answering is let go");
    }

    /// Any write to the database moves the stamp: this connection's rows and another's commit.
    #[test]
    fn browse_a_write_through_any_connection_moves_the_stamp() {
        let path = luxforge_testbase::paths::temp_dir("browse-written").join("written.sqlite");
        let ours = Connection::open(&path).unwrap();
        ours.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);")
            .unwrap();
        let first = written(&ours).unwrap();
        assert_eq!(written(&ours).unwrap(), first);
        ours.execute("UPDATE t SET a = 2", []).unwrap();
        let second = written(&ours).unwrap();
        assert_ne!(second, first);
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE t SET a = 3", [])
            .unwrap();
        assert_ne!(written(&ours).unwrap(), second);
    }
}

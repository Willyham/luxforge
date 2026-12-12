//! Files on a camera or card whose copy is a photograph in the catalog
//! (`docs/design/connected-cameras.md`, "In the catalog"). A Develop that copies a pick into the
//! originals folder points its photograph at the copy, so the file on the card is no photograph's
//! original; it is still shown as in the catalog when a photograph has its name (ignoring case),
//! its length and its capture time. The catalog records nothing more for it, and nothing is read
//! from the card or the copy. A copy that took a suffixed name beside another file is not matched.
//!
//! A file on a connected camera or phone is matched the same way, from its index row alone: the
//! device is asked for nothing.
//!
//! Only files on a removable volume the catalog records, and files on a device, are looked up, in
//! one indexed statement (`assets_by_file_name`), so a view of a folder on a fixed disk reads
//! nothing here.
use super::{json_list, within};
use crate::{Error, catalog_types::DEVICE_SCHEME};
use rusqlite::Connection;
use std::collections::HashMap;

/// What a card file and its copy's photograph share: the name in ASCII lower case, the length and
/// the capture instant, none when the file records none.
type Key = (String, u64, Option<i64>);

/// The removable volumes the catalog records, by mount point. A connected device's volume has no
/// mount point and holds no path, so it is not among them: its files are known by their stored
/// form instead.
pub(super) struct Removable(Vec<String>);

impl Removable {
    /// One statement over the catalog's few volumes.
    pub(super) fn read(catalog: &Connection) -> Result<Self, Error> {
        let mounts = catalog
            .prepare_cached(
                "SELECT mount_point FROM volumes WHERE removable = 1 AND mount_point != ''",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Self(mounts))
    }

    /// Whether the file the index stores as `path` is on one of them, or on a device.
    pub(super) fn holds(&self, path: &str) -> bool {
        path.starts_with(DEVICE_SCHEME) || self.0.iter().any(|mount| within(path, mount))
    }
}

/// The photographs that are copies of some files, by what they share.
pub(super) struct Copies(HashMap<Key, String>);

impl Copies {
    /// The photographs in the catalog, not removed, named as one of `files` is (`name`, length,
    /// capture instant), each a candidate copy: one statement, whatever the count.
    pub(super) fn of<'a>(
        catalog: &Connection,
        files: impl Iterator<Item = (&'a str, u64, Option<i64>)>,
    ) -> Result<Self, Error> {
        let wanted: HashMap<Key, ()> = files
            .map(|(name, len, capture)| ((name.to_ascii_lowercase(), len, capture), ()))
            .collect();
        if wanted.is_empty() {
            return Ok(Self(HashMap::new()));
        }
        let mut names: Vec<&str> = wanted.keys().map(|(name, ..)| name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let mut found = HashMap::new();
        let mut statement = catalog.prepare_cached(
            "SELECT a.file_name, a.byte_len, c.capture_ms, a.id FROM assets a
             LEFT JOIN capture c ON c.asset_row = a.row_id
             WHERE a.file_name COLLATE NOCASE IN (SELECT value FROM json_each(?1))
                 AND a.removed_ms IS NULL
             ORDER BY a.row_id",
        )?;
        let mut rows = statement.query([json_list(&names)?])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let key = (
                name.to_ascii_lowercase(),
                row.get::<_, i64>(1)?.max(0) as u64,
                row.get(2)?,
            );
            if wanted.contains_key(&key) {
                // The first photograph developed with these facts stands for the file.
                found.entry(key).or_insert(row.get(3)?);
            }
        }
        Ok(Self(found))
    }

    /// The photograph that is a copy of the file with these facts.
    pub(super) fn photograph(&self, name: &str, len: u64, capture: Option<i64>) -> Option<&str> {
        self.0
            .get(&(name.to_ascii_lowercase(), len, capture))
            .map(String::as_str)
    }
}

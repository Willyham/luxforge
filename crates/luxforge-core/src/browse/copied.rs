//! A card's or a connected device's files whose copy is a photograph
//! (`docs/design/connected-cameras.md`, "In the catalog"): a Develop that copied a card's or a
//! device's pick into the originals folder made the photograph of the copy, so no photograph names
//! the card's or device's file. Such a file is "In the catalog" when a photograph not in Removed
//! has its file name (ignoring case), its length and its capture instant (both undated, or the same
//! instant), read from columns the catalog already has (`assets`' `file_name` and `byte_len`,
//! `capture`'s `capture_ms`), without reading the card or the device.
//!
//! Only files under a card or device root of the index are matched this way, and only when no
//! photograph names the file itself; one indexed lookup a distinct name (`assets_by_file_name`),
//! never a query a file.
use super::json_list;
use crate::Error;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

/// A file as a copy of it is matched: its name lowercased, its length and its capture instant.
pub(super) type CopyKey = (String, u64, Option<i64>);

/// The key of a file named `name` of `len` bytes captured at `capture_ms`.
pub(super) fn key(name: &str, len: u64, capture_ms: Option<i64>) -> CopyKey {
    (name.to_lowercase(), len, capture_ms)
}

/// The folders of the index's card and device roots: the files under them are a card's or a
/// connected device's.
pub(super) fn card_roots(index: &Connection) -> Result<Vec<String>, Error> {
    Ok(index
        .prepare_cached("SELECT path FROM roots WHERE kind IN ('card', 'device')")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The photograph not in Removed that each of `wanted` is a copy of, by its key: the first by
/// catalog row when several match. One statement over the distinct names.
pub(super) fn photographs(
    catalog: &Connection,
    wanted: &[CopyKey],
) -> Result<HashMap<CopyKey, String>, Error> {
    let mut found = HashMap::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let keys: HashSet<&CopyKey> = wanted.iter().collect();
    let mut names: Vec<&str> = wanted.iter().map(|(name, ..)| name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let mut statement = catalog.prepare_cached(
        "SELECT a.id, a.file_name, a.byte_len, c.capture_ms
         FROM json_each(?1) AS wanted
         JOIN assets AS a ON a.file_name = wanted.value COLLATE NOCASE
         LEFT JOIN capture AS c ON c.asset_row = a.row_id
         WHERE a.removed_ms IS NULL
         ORDER BY a.row_id",
    )?;
    let mut rows = statement.query([json_list(&names)?])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let candidate = key(&name, row.get::<_, i64>(2)?.max(0) as u64, row.get(3)?);
        if keys.contains(&candidate) {
            found.entry(candidate).or_insert(row.get(0)?);
        }
    }
    Ok(found)
}

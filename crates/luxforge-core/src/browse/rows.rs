//! Windows of a view by position (`browse.rows`): the window's items come from the held list with
//! no query, and their rows are read in a fixed number of statements whatever the window's size —
//! for files the index's rows and preview records, the offline roots, and the catalog's picks and
//! developed originals among the window's paths; for photographs the catalog's rows, their
//! collections and the index's rendered previews. An expanded HDR
//! stack's provenance rows are read an original at a time, at most nine a stack, and every stacked
//! row carries the badge the view was arranged with, and every RAW+JPEG pair's RAW row its JPEG.

use super::{
    View,
    candidates::{exposure, position},
    copied, json_list, places,
    previews::GridStates,
    stacks, within,
};
use crate::{
    AssetId, EditorService, Error, SourceTag,
    catalog_types::{
        AssetRowId, CameraBody, CatalogFolderId, CollectionId, Dimensions, ExifOrientation,
        Exposure, FileAvailability, FileId, Moment, MomentRef, PreviewState, RowItem,
        StackInputKey, ViewItem, ViewRow,
    },
};
use rusqlite::Row;
use std::collections::HashMap;

/// Rows `from..from + count` of `view`, fewer at its end. Refused with `validation` when `from` is
/// past the end, and with `conflict` when an item of the window is no longer in the index or the
/// catalog, which only a stale view can hold.
pub(crate) fn rows(
    service: &EditorService,
    view: &View,
    from: u32,
    count: u32,
    grid: GridStates<'_>,
) -> Result<Vec<ViewRow>, Error> {
    let start = from as usize;
    if start > view.items.len() {
        return Err(Error::validation(format!(
            "row {from} is past the view's {} items",
            view.items.len()
        )));
    }
    let end = start.saturating_add(count as usize).min(view.items.len());
    let window = &view.items[start..end];
    // A view of files holds HDR results among its files, and an expanded stack provenance rows:
    // each kind is read in its own fixed statements, then put back in the window's order.
    let (mut files, mut photos, mut inputs) = (Vec::new(), Vec::new(), Vec::new());
    for (offset, item) in window.iter().enumerate() {
        let position = from + offset as u32;
        match *item {
            ViewItem::File(file) => files.push((position, file)),
            ViewItem::Photo(row) => photos.push((position, row)),
            ViewItem::Input(key) => inputs.push((position, key)),
        }
    }
    let moments = &view.layout.moments;
    let mut answer = Vec::with_capacity(window.len());
    if !files.is_empty() {
        answer.extend(file_rows(service, &files, moments, grid)?);
    }
    if !photos.is_empty() {
        answer.extend(photo_rows(service, &photos, moments, grid)?);
    }
    if !inputs.is_empty() {
        answer.extend(input_rows(service, &inputs, moments, grid)?);
    }
    answer.sort_unstable_by_key(|row| row.position);
    for row in &mut answer {
        let item = &window[(row.position - from) as usize];
        row.stack = view.badges.get(item).cloned();
        row.pair = view.pairs.get(item).cloned();
        row.copies = view.copies.get(item).cloned().unwrap_or_default();
    }
    Ok(answer)
}

/// Where `position` sits in its moment, if one covers it. Moments are disjoint and in view order.
pub(super) fn moment_of(moments: &[Moment], position: u32) -> Option<MomentRef> {
    let at = moments.partition_point(|moment| moment.start + moment.len <= position);
    let moment = moments.get(at)?;
    (moment.start <= position).then(|| MomentRef {
        index: at as u32,
        frame: position - moment.start,
    })
}

fn gone(position: u32) -> Error {
    Error::conflict(format!(
        "the view is stale: its item at {position} is gone; evaluate it again"
    ))
}

/// What one `files` row gives a view row.
struct FileFacts {
    path: String,
    name: String,
    kind: SourceTag,
    dimensions: Option<Dimensions>,
    orientation: Option<ExifOrientation>,
    capture: Option<String>,
    place: Option<String>,
    camera: Option<String>,
    lens: Option<String>,
    exposure: Exposure,
    folder: String,
    byte_len: u64,
    capture_ms: Option<i64>,
}

fn camera_label(row: &Row<'_>, first: usize) -> Result<Option<String>, Error> {
    let make: Option<String> = row.get(first)?;
    let model: Option<String> = row.get(first + 1)?;
    Ok(make.zip(model).map(|(make, model)| {
        CameraBody {
            make,
            model,
            serial: None,
        }
        .label()
    }))
}

fn dimensions(row: &Row<'_>, first: usize) -> Result<Option<Dimensions>, Error> {
    let width: Option<u32> = row.get(first)?;
    let height: Option<u32> = row.get(first + 1)?;
    Ok(width
        .zip(height)
        .map(|(width, height)| Dimensions { width, height }))
}

fn file_rows(
    service: &EditorService,
    window: &[(u32, FileId)],
    moments: &[Moment],
    grid: GridStates<'_>,
) -> Result<Vec<ViewRow>, Error> {
    let ids: Vec<FileId> = window.iter().map(|(_, file)| *file).collect();
    let items: Vec<ViewItem> = ids.iter().map(|file| ViewItem::File(*file)).collect();
    let index = service.index()?;
    let connection = index.connection();
    let mut statement = connection.prepare_cached(
        "SELECT id, path, name, kind, width, height, orientation, local_text, latitude, longitude,
             altitude_m, make, model, lens, exposure_time_s, f_number, iso, exposure_bias_ev,
             focal_mm, focal_35mm_mm, folder, byte_len, capture_ms
         FROM files WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    let raw: Vec<i64> = ids.iter().map(|file| file.0).collect();
    let mut rows = statement.query([json_list(&raw)?])?;
    let places = places();
    let mut found: HashMap<i64, FileFacts> = HashMap::with_capacity(ids.len());
    while let Some(row) = rows.next()? {
        let kind: String = row.get(3)?;
        let facts = FileFacts {
            path: row.get(1)?,
            name: row.get(2)?,
            kind: SourceTag::parse(&kind).ok_or_else(|| {
                Error::incompatible(format!("index file row: unknown kind {kind}"))
            })?,
            dimensions: dimensions(row, 4)?,
            orientation: row.get::<_, Option<u8>>(6)?.and_then(ExifOrientation::new),
            capture: row.get(7)?,
            place: position(row, 8)?.and_then(|position| places.nearest(&position)),
            camera: camera_label(row, 11)?,
            lens: row.get(13)?,
            exposure: exposure(row, 14)?,
            folder: row.get(20)?,
            byte_len: row.get::<_, i64>(21)?.max(0) as u64,
            capture_ms: row.get(22)?,
        };
        found.insert(row.get(0)?, facts);
    }
    drop(rows);
    drop(statement);
    let offline: Vec<String> = connection
        .prepare_cached("SELECT path FROM roots WHERE offline = 1")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let cards = copied::card_roots(connection)?;
    drop(index);
    let previews = grid(&items)?;
    let paths: Vec<&str> = found.values().map(|facts| facts.path.as_str()).collect();
    let paths = json_list(&paths)?;
    let picked: std::collections::HashSet<String> = service
        .connection
        .prepare_cached("SELECT path FROM picks WHERE path IN (SELECT value FROM json_each(?1))")?
        .query_map([&paths], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let developed: HashMap<String, String> = service
        .connection
        .prepare_cached(
            "SELECT canonical_locator, id FROM assets
             WHERE canonical_locator IN (SELECT value FROM json_each(?1)) AND removed_ms IS NULL",
        )?
        .query_map([&paths], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    // A card's files no photograph names, by the photographs made of their copies.
    let on_card = |facts: &FileFacts| cards.iter().any(|root| within(&facts.folder, root));
    let wanted: Vec<copied::CopyKey> = found
        .values()
        .filter(|facts| !developed.contains_key(&facts.path) && on_card(facts))
        .map(|facts| copied::key(&facts.name, facts.byte_len, facts.capture_ms))
        .collect();
    let copies = copied::photographs(&service.connection, &wanted)?;
    let mut answer = Vec::with_capacity(ids.len());
    for (&(position, file), preview) in window.iter().zip(previews) {
        let facts = found.remove(&file.0).ok_or_else(|| gone(position))?;
        let availability = if offline.iter().any(|root| within(&facts.folder, root)) {
            FileAvailability::Offline
        } else {
            FileAvailability::Available
        };
        answer.push(ViewRow {
            position,
            item: RowItem::File { file_id: file },
            picked: picked.contains(&facts.path),
            developed_as: developed
                .get(&facts.path)
                .or_else(|| {
                    on_card(&facts)
                        .then(|| {
                            copies.get(&copied::key(&facts.name, facts.byte_len, facts.capture_ms))
                        })
                        .flatten()
                })
                .map(|id| AssetId::parse(id.as_str()))
                .transpose()?,
            path: facts.path.into(),
            file_name: facts.name,
            kind: facts.kind,
            dimensions: facts.dimensions,
            orientation: facts.orientation,
            capture: facts.capture,
            place: facts.place,
            camera: facts.camera,
            lens: facts.lens,
            exposure: facts.exposure,
            moment: moment_of(moments, position),
            edited: false,
            folder_id: None,
            collections: Vec::new(),
            availability,
            preview,
            stack: None,
            reason: None,
            pair: None,
            copies: Vec::new(),
        });
    }
    Ok(answer)
}

/// What one photograph's rows give a view row.
struct PhotoFacts {
    row: ViewRow,
}

fn photo_rows(
    service: &EditorService,
    window: &[(u32, AssetRowId)],
    moments: &[Moment],
    grid: GridStates<'_>,
) -> Result<Vec<ViewRow>, Error> {
    let rows_ids: Vec<i64> = window.iter().map(|(_, row)| row.0).collect();
    let mut statement = service.connection.prepare_cached(
        "SELECT a.row_id, a.id, a.locator, a.file_name, a.source_kind, a.width, a.height,
             a.availability, NULL, c.local_text, c.place, c.make, c.model, c.lens,
             c.exposure_time_s, c.f_number, c.iso, c.exposure_bias_ev, c.focal_mm,
             c.focal_35mm_mm, c.width, c.height, c.orientation,
             EXISTS(SELECT 1 FROM entries e WHERE e.asset_id = a.id AND e.sequence > 0),
             a.catalog_folder_id
         FROM assets a LEFT JOIN capture c ON c.asset_row = a.row_id
         WHERE a.row_id IN (SELECT value FROM json_each(?1))",
    )?;
    let window_rows = json_list(&rows_ids)?;
    let mut rows = statement.query([&window_rows])?;
    let mut found: HashMap<i64, PhotoFacts> = HashMap::with_capacity(rows_ids.len());
    while let Some(row) = rows.next()? {
        let asset_id = AssetId::parse(row.get::<_, String>(1)?)?;
        let kind: String = row.get(4)?;
        let availability: String = row.get(7)?;
        let interpreted = dimensions(row, 5)?;
        let row_facts = ViewRow {
            position: 0,
            item: RowItem::Photo {
                asset_id: asset_id.clone(),
            },
            path: row.get::<_, String>(2)?.into(),
            file_name: row.get(3)?,
            kind: SourceTag::parse(&kind)
                .ok_or_else(|| Error::incompatible(format!("photograph: unknown kind {kind}")))?,
            dimensions: dimensions(row, 20)?.or(interpreted),
            orientation: row.get::<_, Option<u8>>(22)?.and_then(ExifOrientation::new),
            capture: row.get(9)?,
            place: row.get(10)?,
            camera: camera_label(row, 11)?,
            lens: row.get(13)?,
            exposure: exposure(row, 14)?,
            moment: None,
            picked: false,
            developed_as: None,
            edited: row.get(23)?,
            folder_id: Some(CatalogFolderId::parse(row.get::<_, String>(24)?)?),
            collections: Vec::new(),
            availability: FileAvailability::parse(&availability).ok_or_else(|| {
                Error::incompatible(format!("photograph: unknown availability {availability}"))
            })?,
            preview: PreviewState::Pending,
            stack: None,
            reason: None,
            pair: None,
            copies: Vec::new(),
        };
        found.insert(row.get(0)?, PhotoFacts { row: row_facts });
    }
    drop(rows);
    drop(statement);
    // The window's memberships in one statement, each photograph's in collection order.
    let mut members = service.connection.prepare_cached(
        "SELECT asset_row, collection_id FROM collection_members
         WHERE asset_row IN (SELECT value FROM json_each(?1))
         ORDER BY asset_row, collection_id",
    )?;
    let mut memberships = members.query([&window_rows])?;
    while let Some(member) = memberships.next()? {
        if let Some(facts) = found.get_mut(&member.get::<_, i64>(0)?) {
            facts
                .row
                .collections
                .push(CollectionId::parse(member.get::<_, String>(1)?)?);
        }
    }
    drop(memberships);
    drop(members);
    let mut answer = Vec::with_capacity(rows_ids.len());
    for &(position, row_id) in window {
        let facts = found.remove(&row_id.0).ok_or_else(|| gone(position))?;
        answer.push(ViewRow {
            position,
            moment: moment_of(moments, position),
            ..facts.row
        });
    }
    let items: Vec<ViewItem> = window
        .iter()
        .map(|(_, row)| ViewItem::Photo(*row))
        .collect();
    for (row, preview) in answer.iter_mut().zip(grid(&items)?) {
        row.preview = preview;
    }
    Ok(answer)
}

/// Provenance rows: an expanded stack's originals that no item of the view's source is, each named
/// by its merge and ordinal, with its path, whether it is where the merge read it and why not, its
/// pick and developed photograph, and the grid preview of its file when the index lists it. A few
/// indexed reads per original, the window bounding them.
fn input_rows(
    service: &EditorService,
    window: &[(u32, StackInputKey)],
    moments: &[Moment],
    grid: GridStates<'_>,
) -> Result<Vec<ViewRow>, Error> {
    let mut answer = Vec::with_capacity(window.len());
    let mut listed = Vec::new();
    for &(position, key) in window {
        let (merge_id, path, asset) =
            stacks::input_of(&service.connection, key)?.ok_or_else(|| gone(position))?;
        let found = stacks::original(service, &path, asset.as_ref())?;
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = path
            .file_name()
            .and_then(crate::index::exclude::kind_of)
            .unwrap_or(SourceTag::Raw);
        if let Some(file) = found.file_id {
            listed.push((answer.len(), ViewItem::File(file)));
        }
        answer.push(ViewRow {
            position,
            item: RowItem::Input {
                merge_id,
                ordinal: key.ordinal(),
                file_id: found.file_id,
            },
            path: path.into(),
            file_name,
            kind,
            dimensions: None,
            orientation: None,
            capture: None,
            place: None,
            camera: None,
            lens: None,
            exposure: Exposure::default(),
            moment: moment_of(moments, position),
            picked: found.picked,
            developed_as: found.asset_id,
            edited: false,
            folder_id: None,
            collections: Vec::new(),
            availability: found.availability,
            preview: PreviewState::Unavailable,
            stack: None,
            reason: found.reason,
            pair: None,
            copies: Vec::new(),
        });
    }
    if !listed.is_empty() {
        let items: Vec<ViewItem> = listed.iter().map(|(_, item)| *item).collect();
        for ((at, _), preview) in listed.iter().zip(grid(&items)?) {
            answer[*at].preview = preview;
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_types::MomentKind;

    #[test]
    fn browse_a_position_finds_its_moment_and_frame() {
        let moment = |start, len| Moment {
            kind: MomentKind::Burst,
            evidence: None,
            steps_ev: vec![],
            span_ms: 0,
            start,
            len,
            picked: 0,
        };
        let moments = [moment(2, 3), moment(5, 2), moment(10, 4)];
        let at = |position| moment_of(&moments, position).map(|found| (found.index, found.frame));
        assert_eq!(at(0), None);
        assert_eq!(at(2), Some((0, 0)));
        assert_eq!(at(4), Some((0, 2)));
        assert_eq!(at(5), Some((1, 0)));
        assert_eq!(at(7), None);
        assert_eq!(at(13), Some((2, 3)));
        assert_eq!(at(14), None);
        assert_eq!(moment_of(&[], 0), None);
    }
}

//! Committing a batch of developed picks, on the owner: what each file becomes, decided against
//! the catalog, and the one library change that records the batch.
//!
//! - **Linked**: its bytes are already a photograph's. The file is that photograph's original
//!   (the same path or file identity), or a photograph with its fingerprint has its original
//!   available; or no photograph with its fingerprint can take it (below). Nothing is added.
//! - **Relinked**: a photograph with its fingerprint, file name and length whose original is not
//!   where the catalog looks for it (missing, offline or changed) now points at it, as Locate
//!   points a photograph at a file (`asset-source`); so does a photograph whose original this very
//!   file is, by its file identity and bytes, moved within its volume, as a check finds it again.
//!   Its catalog folder, collections and history stay as they are.
//! - **Created**: a new photograph in the batch's catalog folder, with its fingerprint, its
//!   interpretation, its Original entry, its capture row and the folder on disk it came from.
//!
//! A linked or relinked photograph that is in Removed is put back in the same change
//! (`asset-removal`), so developing its file again brings it back and undoing the Develop returns
//! it to Removed.
//!
//! A file that is another photograph's original with other bytes is refused (`conflict`, naming
//! that photograph): its original changed since it was developed, and two photographs are never
//! made of one file. Identical bytes are never added twice, within a batch too.
//!
//! A file system may give a deleted original's file identity to the next file created (Linux's
//! reuse inodes). A file that only has a photograph's identity, with other bytes, and was born
//! after that photograph was developed is not its original, so it is matched as any other file is.
//! An identity is one photograph's alone, so the same change gives the photograph whose original is
//! gone a stand-in that no file has (`asset-source`), and undoing the Develop gives it back.
use super::{
    Developed,
    filing::{Destination, Filer},
};
use crate::{
    AssetId, AssetRecord, EditorService, Error,
    catalog_types::{
        AssetSourceValue, AvailabilityRow, CaptureTime, CatalogFolderId, DevelopOutcome,
        DevelopedPick, FileAvailability, FilePlace, ItemFailure, LibraryItem, LocalDay, born_ns,
    },
    editor::{
        NewAsset, NewPhotograph, ReadOriginal, insert_photograph, library_rows, source_signature,
        upsert_volume,
    },
    library::{
        availability,
        journal::{self, Desired, Outcome, Request},
        locate,
    },
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;
use std::{collections::HashMap, path::Path};

/// What one developed file becomes.
#[derive(Debug)]
pub(crate) enum Becomes {
    Created(Box<NewPhotograph>),
    Linked(AssetId),
    Relinked {
        asset: AssetId,
        source: AssetSourceValue,
    },
}

/// One developed file with what it becomes.
#[derive(Debug)]
pub(crate) struct Decided {
    pub developed: Developed,
    pub becomes: Becomes,
    /// The photograph that records the file's identity though the file was never its original.
    displaced: Option<AssetId>,
}

impl Decided {
    /// The photograph the file became, or was linked or relinked to.
    pub(crate) fn asset_id(&self) -> &AssetId {
        match &self.becomes {
            Becomes::Created(photograph) => &photograph.asset.id,
            Becomes::Linked(asset) | Becomes::Relinked { asset, .. } => asset,
        }
    }

    /// The file as a Develop's report lists it, its photograph in the catalog folder `folder_id`
    /// under the folder its choice named, `chosen_folder_id`.
    pub(crate) fn reported(
        &self,
        folder_id: CatalogFolderId,
        chosen_folder_id: CatalogFolderId,
    ) -> DevelopedPick {
        let outcome = match &self.becomes {
            Becomes::Created(_) => DevelopOutcome::Created,
            Becomes::Linked(_) => DevelopOutcome::Linked,
            Becomes::Relinked { .. } => DevelopOutcome::Relinked,
        };
        DevelopedPick {
            path: self.developed.pick.clone(),
            used: self.developed.used.clone(),
            copied_to: self.developed.copied_to.clone(),
            asset_id: self.asset_id().clone(),
            outcome,
            folder_id,
            chosen_folder_id,
        }
    }

    /// The folder `destination` named for its photograph, now in `folder`: a new photograph's
    /// place or existing folder over the day folder it was filed in, else `folder`, as a linked or
    /// relinked photograph keeps its own.
    pub(crate) fn chosen(
        &self,
        catalog: &Connection,
        destination: &Destination,
        folder: &CatalogFolderId,
    ) -> Result<CatalogFolderId, Error> {
        match self.becomes {
            Becomes::Created(_) => destination.named(catalog, folder, self.day()),
            Becomes::Linked(_) | Becomes::Relinked { .. } => Ok(folder.clone()),
        }
    }

    /// The camera-local day its file was captured on, as its header records it: what a new
    /// photograph is filed by.
    fn day(&self) -> Option<LocalDay> {
        let capture = self.developed.file.header.capture.as_ref();
        capture.map(CaptureTime::local_day)
    }

    /// What its Develop kept of its file ([`ReadFile::kept`](super::ReadFile::kept)), taken as
    /// what was read of its photograph's file, for the service to keep for the preparation that
    /// follows once the batch is committed ([`EditorService::keep_read`]).
    pub(crate) fn take_read(&mut self) -> Option<ReadOriginal> {
        let content = self.developed.file.kept.take()?;
        let file = &self.developed.file;
        Some(ReadOriginal {
            asset_id: self.asset_id().clone(),
            path: file.path.clone(),
            signature: file.signature.clone(),
            fingerprint: file.fingerprint.clone(),
            content,
        })
    }
}

/// Decide what each file of a batch becomes, on the owner, reading the catalog and one stat per
/// candidate original: each file must still be the file that was read, then it is linked,
/// relinked or created (the module's rules). A new photograph's Original is made and admitted here,
/// outside the transaction that writes it. Answers the decided files, in order, and the ones
/// refused.
pub(crate) fn decide(
    service: &EditorService,
    files: Vec<Developed>,
    now_ms: i64,
) -> Result<(Vec<Decided>, Vec<Refused>), Error> {
    let catalog = &service.connection;
    let mut decided = Vec::with_capacity(files.len());
    let mut failed = Vec::new();
    // What this batch has already made of each fingerprint, and the photographs it relinked.
    let mut made: HashMap<String, AssetId> = HashMap::new();
    let mut relinked: Vec<AssetId> = Vec::new();
    for developed in files {
        let file = &developed.file;
        if !locate::unchanged(&file.path, &file.signature) {
            failed.push(Refused {
                pick: developed.pick,
                asset: None,
                error: Error::conflict(format!(
                    "{} changed after it was read",
                    file.path.display()
                )),
            });
            continue;
        }
        let mut displaced = None;
        let becomes = match made.get(&file.fingerprint) {
            Some(asset) => Becomes::Linked(asset.clone()),
            None => match matching(catalog, file, &relinked, &mut displaced)? {
                Match::Named { asset, same_bytes } if same_bytes => Becomes::Linked(asset),
                Match::Named { asset, .. } => {
                    let error = Error::conflict(format!(
                        "{} is already the original of photo {asset}, which was developed \
                         from other bytes",
                        file.path.display()
                    ))
                    .with_data(json!({"asset_id": asset}));
                    failed.push(Refused {
                        pick: developed.pick,
                        asset: Some(asset),
                        error,
                    });
                    continue;
                }
                Match::Available(asset) | Match::Unavailable(asset) => Becomes::Linked(asset),
                Match::Moved(asset) | Match::Relink(asset) => {
                    relinked.push(asset.clone());
                    Becomes::Relinked {
                        asset,
                        source: locate::source_value(
                            &file.path,
                            file.volume.id.clone(),
                            file.signature.file_identity(),
                        ),
                    }
                }
                Match::None => {
                    let record = AssetRecord {
                        id: AssetId::new(),
                        source_root: super::plan::parent(&file.path).to_path_buf(),
                        locator: file.path.clone(),
                        fingerprint: file.fingerprint.clone(),
                        file_identity: file.signature.file_identity().to_owned(),
                        byte_len: file.signature.byte_len(),
                        width: file.width,
                        height: file.height,
                        source: file.source.clone(),
                    };
                    match service.new_photograph(record, &file.header, now_ms) {
                        Ok(photograph) => {
                            made.insert(file.fingerprint.clone(), photograph.asset.id.clone());
                            Becomes::Created(Box::new(photograph))
                        }
                        Err(error) => {
                            failed.push(Refused {
                                pick: developed.pick,
                                asset: None,
                                error,
                            });
                            continue;
                        }
                    }
                }
            },
        };
        // A linked file writes no identity, so it takes none.
        let displaced = displaced.filter(|_| !matches!(becomes, Becomes::Linked(_)));
        decided.push(Decided {
            developed,
            becomes,
            displaced,
        });
    }
    Ok((decided, failed))
}

/// What the catalog holds of a file's bytes.
enum Match {
    /// A photograph whose original is this very file (its path or its file identity), with the
    /// same bytes or not.
    Named {
        asset: AssetId,
        same_bytes: bool,
    },
    /// A photograph whose original this file is — its file identity and bytes — moved within its
    /// volume from where the catalog looks for it, which is found again as a check finds it.
    Moved(AssetId),
    /// A photograph with its fingerprint whose original is where the catalog looks for it.
    Available(AssetId),
    /// A photograph with its fingerprint, name and length whose original is not.
    Relink(AssetId),
    /// A photograph with its fingerprint whose original is not there and whose name or length
    /// differs: a relink needs both to match, so the file is linked and the photograph stays as
    /// it is.
    Unavailable(AssetId),
    None,
}

/// What the catalog holds of `file`'s bytes, in the order the module states; `relinked` are
/// photographs this batch already relinked, whose originals count as available. `displaced` is set
/// to a photograph whose recorded file identity the file was given after its original was deleted.
fn matching(
    catalog: &Connection,
    file: &super::ReadFile,
    relinked: &[AssetId],
    displaced: &mut Option<AssetId>,
) -> Result<Match, Error> {
    let named: Option<(String, String, String, String, i64, i64)> = catalog
        .prepare_cached(
            "SELECT id, fingerprint, locator, file_identity, byte_len, developed_ms FROM assets
             WHERE canonical_locator = ?1 OR file_identity = ?2
             ORDER BY canonical_locator = ?1 DESC LIMIT 1",
        )?
        .query_row(
            params![file.path.to_string_lossy(), file.signature.file_identity()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    if let Some((asset, fingerprint, locator, identity, byte_len, developed_ms)) = named {
        let asset = AssetId::parse(asset)?;
        let same_bytes = fingerprint == file.fingerprint;
        let elsewhere = Path::new(&locator) != file.path;
        if same_bytes
            && elsewhere
            && !relinked.contains(&asset)
            && !original_available(Path::new(&locator), &identity, byte_len as u64)
        {
            return Ok(Match::Moved(asset));
        }
        if same_bytes
            || !elsewhere
            || original_available(Path::new(&locator), &identity, byte_len as u64)
            || !born_after(&file.path, developed_ms)
        {
            return Ok(Match::Named { asset, same_bytes });
        }
        *displaced = Some(asset);
    }
    let same: Vec<(String, String, String, i64, String)> = catalog
        .prepare_cached(
            "SELECT id, locator, file_identity, byte_len, file_name FROM assets
             WHERE fingerprint = ?1 ORDER BY row_id",
        )?
        .query_map([&file.fingerprint], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut candidates = Vec::with_capacity(same.len());
    for (asset, locator, identity, byte_len, name) in same {
        let asset = AssetId::parse(asset)?;
        let available = relinked.contains(&asset)
            || original_available(Path::new(&locator), &identity, byte_len as u64);
        if available {
            return Ok(Match::Available(asset));
        }
        candidates.push((asset, byte_len as u64, name));
    }
    let file_name = file
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some((asset, ..)) = candidates.iter().find(|(_, byte_len, name)| {
        *byte_len == file.signature.byte_len() && name.eq_ignore_ascii_case(&file_name)
    }) {
        return Ok(Match::Relink(asset.clone()));
    }
    Ok(candidates
        .into_iter()
        .next()
        .map_or(Match::None, |(asset, ..)| Match::Unavailable(asset)))
}

/// Whether a photograph's recorded original is at `locator`: the file there has its identity and
/// length. One stat.
fn original_available(locator: &Path, identity: &str, byte_len: u64) -> bool {
    locator.metadata().is_ok_and(|metadata| {
        let signature = source_signature(locator, &metadata);
        metadata.is_file()
            && signature.file_identity() == identity
            && signature.byte_len() == byte_len
    })
}

/// Whether the file at `path` was created after `ms`, by its birth time, which a rename, a move and
/// a rewrite keep. A file system that records none proves nothing.
fn born_after(path: &Path, ms: i64) -> bool {
    path.metadata()
        .ok()
        .and_then(|metadata| born_ns(&metadata))
        .is_some_and(|born| born / 1_000_000 > ms)
}

/// Give `asset`, whose original is gone and whose file identity another file now has, a stand-in
/// identity no file has, and answer the change to record: it still looks for its original where it
/// did, and finds it there or by Locate by its fingerprint.
fn displace(tx: &Transaction<'_>, asset: &AssetId) -> Result<(LibraryItem, Desired), Error> {
    let source = library_rows::asset_source(tx, asset)?
        .ok_or_else(|| Error::internal(format!("photo {asset} has no source")))?;
    let before = Some(locate::encode_source(&source)?);
    let stand_in = AssetSourceValue {
        file_identity: format!("reused:{asset}"),
        ..source
    };
    library_rows::set_asset_source(tx, asset, &stand_in)?;
    let item = LibraryItem::AssetSource {
        asset_id: asset.clone(),
    };
    Ok((item, Desired::Written { before }))
}

/// Record a batch in the owner's transaction, as one part of the Develop's request: the catalog
/// folders the batch is the first to put a photograph in, parents first (a year, a place, a day:
/// [`Filer`]), each new photograph filed by its own capture day as its header records it, then
/// each new photograph's rows, each relinked photograph's source, a linked or relinked photograph
/// put back from Removed, and each file's pick cleared, in that order per file, so the change's
/// undo — which writes its rows back in reverse — re-picks each file before sending its photograph
/// back or returning it to Removed, and deletes the folders last, children first. A new photograph
/// and the folders are written here and recorded as written (`developed-asset`,
/// `catalog-folder`); a relinked photograph's original is recorded available.
pub(crate) fn write(
    tx: &Transaction<'_>,
    request: Request<'_>,
    artifact_root: &Path,
    destination: &Destination,
    decided: &[Decided],
    now_ms: i64,
) -> Result<Outcome, Error> {
    // Each new photograph's folder, by its own capture day, the folders it needs made first.
    let mut filer = Filer::new(destination, now_ms);
    let mut filed = Vec::with_capacity(decided.len());
    for decided in decided {
        filed.push(match decided.becomes {
            Becomes::Created(_) => Some(filer.folder(tx, decided.day())?),
            Becomes::Linked(_) | Becomes::Relinked { .. } => None,
        });
    }
    let mut changes = filer.changes;
    changes.reserve(2 * decided.len());
    // Before any row takes their identities, and so given back last by an undo.
    let displaced: Vec<&AssetId> = decided
        .iter()
        .filter_map(|one| one.displaced.as_ref())
        .collect();
    for asset in &displaced {
        changes.push(displace(tx, asset)?);
    }
    let mut relinked = Vec::new();
    // The photographs this batch has put back already: two identical files link to one.
    let mut put_back: Vec<&AssetId> = Vec::new();
    for (decided, folder_id) in decided.iter().zip(&filed) {
        let file = &decided.developed.file;
        match &decided.becomes {
            Becomes::Created(photograph) => {
                let folder_id = folder_id.as_ref().expect("a new photo is filed");
                upsert_volume(tx, &file.volume)?;
                let canonical = file.path.to_string_lossy();
                let file_name = file
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                insert_photograph(
                    tx,
                    artifact_root,
                    &photograph.original,
                    &NewAsset {
                        record: &photograph.asset,
                        canonical_locator: &canonical,
                        catalog_folder_id: folder_id,
                        source_folder: super::plan::parent(&file.path),
                        volume_id: &file.volume.id,
                        file_name: &file_name,
                        developed_ms: now_ms,
                        removed_ms: None,
                        availability: FileAvailability::Available,
                        checked_ms: now_ms,
                        develop_moment: decided.developed.moment.as_ref(),
                    },
                    &file.header,
                    file.place.as_deref(),
                )?;
                changes.push((
                    LibraryItem::DevelopedAsset {
                        asset_id: photograph.asset.id.clone(),
                    },
                    Desired::Written { before: None },
                ));
            }
            Becomes::Relinked { asset, source } => {
                upsert_volume(tx, &file.volume)?;
                if displaced.contains(&asset) {
                    // Its change is recorded already, and reads what is written here.
                    library_rows::set_asset_source(tx, asset, source)?;
                } else {
                    changes.push((
                        LibraryItem::AssetSource {
                            asset_id: asset.clone(),
                        },
                        Desired::Value(Some(locate::encode_source(source)?)),
                    ));
                }
                relinked.push(AvailabilityRow {
                    asset_id: asset.clone(),
                    availability: FileAvailability::Available,
                    checked_ms: now_ms,
                });
            }
            Becomes::Linked(_) => {}
        }
        // A photograph in Removed whose file is developed again is put back; one that is not
        // removed already has this value, and the journal leaves the item out.
        if let Becomes::Linked(asset) | Becomes::Relinked { asset, .. } = &decided.becomes
            && !put_back.contains(&asset)
        {
            put_back.push(asset);
            changes.push((
                LibraryItem::AssetRemoval {
                    asset_id: asset.clone(),
                },
                Desired::Value(None),
            ));
        }
        changes.push((
            LibraryItem::Pick {
                path: decided.developed.pick.clone(),
            },
            Desired::Value(None),
        ));
    }
    let label = label(decided);
    let outcome = journal::apply_part(tx, request, changes, |_| label)?;
    availability::record(tx, &relinked)?;
    Ok(outcome)
}

/// A batch's label: "Developed DSC_0412.NEF", "Developed 17".
fn label(decided: &[Decided]) -> String {
    match decided {
        [one] => format!(
            "Developed {}",
            one.developed.pick.file_name().unwrap_or_else(|| one
                .developed
                .pick
                .display()
                .to_string())
        ),
        many => format!("Developed {}", many.len()),
    }
}

/// A developed file the owner refused to commit, with why.
#[derive(Debug)]
pub(crate) struct Refused {
    pub pick: FilePlace,
    pub asset: Option<AssetId>,
    pub error: Error,
}

impl Refused {
    /// The refusal as a Develop's report lists it.
    pub(crate) fn failure(&self) -> ItemFailure {
        failure(&self.pick, self.asset.as_ref(), &self.error)
    }
}

/// A pick a Develop did not bring in, as its report lists it.
pub(crate) fn failure(pick: &FilePlace, asset: Option<&AssetId>, error: &Error) -> ItemFailure {
    ItemFailure {
        path: pick.clone(),
        asset_id: asset.cloned(),
        code: error.kind.code().to_owned(),
        message: error.detail.clone(),
    }
}

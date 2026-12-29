//! The Select workspace ([catalog design](../../../../docs/design/catalog.md#workspaces)): the
//! workspace switch, the sources, the grouped virtualized grid over the owner's view, keyboard
//! navigation and selection, and the Info panel.
//!
//! The desktop holds no catalog logic: every gesture sends the request its API equivalent sends,
//! the owner holds the view and the selection, and this seam keeps only what it last read, what is
//! in flight, and the grid's own layout, scroll and viewport.
//!
//! - `browse.view` (with the session read after it), `browse.facets` and
//!   `browse.rows` are owner tasks, off the gesture path. Each answer names what it answers — the
//!   evaluation's number, the view revision a window of rows belongs to — and an overtaken one is
//!   dropped. Rows are read in aligned blocks near the screen, one request in flight, into a bounded
//!   cache ([`crate::state::select::RowCache`]), so a 10,000-file view reads only what is near what
//!   is shown.
//! - `browse.select` is session-only and cheap on the owner, so a click or an arrow key calls it
//!   synchronously in its own update ([performance rule 12](../../../../docs/engineering/performance-rules.md#rules)):
//!   the grid draws the session's selection and active item in the frame after the key, as the
//!   owner reports them.
//! - The owner's wake for another client's change asks for `session.state` while Select is shown;
//!   a view the session reports stale — a library change or an index revision since it was
//!   evaluated — is evaluated again, keeping its scroll, moved as little as keeps the active item
//!   in view when it was on screen.
//! - A library change — `P` and the Info panel's Pick (`pick.set` of the selection), a bracket's
//!   Pick all (`pick.set` of its files), and `Cmd+Z` and `Shift+Cmd+Z` (`library.undo` and
//!   `library.redo`) — is sent synchronously in the update of its key or press, as this desktop's
//!   actor: the journal records the gestures in the order they were made, and a pick of the
//!   selection names the selection on screen, which the next arrow key's synchronous
//!   `browse.select` would otherwise overtake. The owner's work is one catalog transaction. What
//!   the change leaves is read as another client's change is: the view evaluated again, the
//!   catalog's counts read again, and the change's label from the journal said in
//!   the status bar, as owner tasks.
//! - The sources panel reads the cards and volumes (`card.list`, `volume.list`) and the catalog's
//!   counts (`catalog.info`) each time Select is shown, the counts again after a library change,
//!   and a volume's or folder's subfolders (`disk.folders`) when it is opened On disk. A card or a
//!   folder is read by the index lane (`index.refresh`) before it is viewed. The indexed folders
//!   (`index.folders`) are read with the cards and volumes, and all three again when a listing of
//!   the index lane's begins or ends on the activity board, so a card connected meanwhile is
//!   offered by its notice.
//! - Add a folder… (the title bar, `Cmd+O`, On disk's `+`, or a folder dropped on the window) sends
//!   `index.add-folder` in an owner task, since the core resolves its path on the disk, and follows
//!   its listing through the activity board to its end; Remove from indexed folders… asks first and
//!   sends `index.remove-folder` synchronously. Both are library changes `Cmd+Z` undoes.
//!
//! Which workspace is shown, the panels, the collapsed bursts, the size slider and the selection's
//! anchor are this desktop's own view state, like the developer gallery page: no other client sees
//! them.
use crate::app::select_catalog::SelectCatalog;
use crate::app::select_previews::{GridWindow, Item, SelectPreviewMessage, SelectPreviews};
use crate::app::{
    Before, Editor,
    gesture::Starting,
    message::{
        Message,
        select::{SelectMessage, Step},
    },
    outcome::Outcome,
    tasks::{CallError, call, call_detailed, owner_task, request},
};
use crate::coalesce::Coalesce;
use crate::state::select::{
    self as model, Block, Connected, GridContent, LibraryGesture, ReadSource, RowsRequest,
    SelectGesture, SelectPanel, SelectState, SelectionModel, Shown,
};
use crate::state::select_copy_all::CopyAllModel;
use iced::{Size, Task};
use luxforge_core::{
    ClientId, ClientSession, OwnerHandle,
    catalog_types::{
        Cards, CatalogCounts, CatalogInfo, ConnectedState, DeviceList, DiskFolders, Facets,
        IndexFolderAnswer, IndexFolders, ItemRef, LibraryAnswer, LibraryChange, LibraryJournal,
        MergeKind, RowItem, Targets, ViewQuery, ViewRows, ViewSource, ViewSummary, Volumes,
    },
};
use luxforge_ui::{
    GridBlock, GridContext, GridDirection, GridHeading, GridLayout, GridMetrics, GridPress,
    HeaderAction, MomentHeader, MomentKind, PendingRow,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, ops::Range, path::PathBuf};

/// The Select workspace's own state in the editor: its view-model state, the grid's layout, scroll
/// and viewport, and what is in flight.
#[derive(Debug)]
pub(crate) struct Select {
    /// What the model reads.
    pub(crate) state: SelectState,
    /// The grid's geometry, laid out again only when the view's group layout, a collapsed burst,
    /// the width or the cell size changes.
    pub(crate) layout: GridLayout,
    /// The grid's scroll offset, as the widget last published it or a key revealed an item.
    pub(crate) scroll: f32,
    /// The grid's size as the widget last reported it; zero until it has.
    pub(crate) viewport: Size,
    /// Where a Shift extension starts: the item of the last click or arrow key.
    pub(crate) anchor: Option<u32>,
    /// The newest evaluation's number; an answer for any other is dropped.
    pub(crate) serial: u64,
    /// When the newest evaluation was asked for, for its answer's event.
    pub(crate) asked_at: Option<std::time::Instant>,
    /// A plain click on a cell made while the view was being read again: the items the cell
    /// showed, by identity, which are selected over the view that lands ([`Editor::replay_click`]).
    /// The owner, already holding the next evaluation, would refuse a selection naming the view on
    /// screen, and the click would be lost; its position may name another item in the new view.
    pub(crate) held_click: Option<Vec<ItemRef>>,
    /// The staleness check after a wake: one in flight, one waiting.
    pub(crate) check: Coalesce<()>,
    /// The owner woke the desktop while Develop was shown, so showing Select checks once.
    pub(crate) check_on_show: bool,
    /// The evaluation whose facets have answered, successfully or not.
    pub(crate) facets_answered: u64,
    /// An evidence step that waits for the view to be evaluated again: the revision it must pass.
    pub(crate) evidence_after: Option<u64>,
    /// An evidence step records the owner's own `index.folders` when it settles.
    pub(crate) evidence_indexed: bool,
    /// Why the evaluation in flight was asked for, which the status bar says when it lands.
    pub(crate) reread: Reread,
    /// The card or folder being read before it is viewed: `index.refresh` lists it and reads its
    /// headers.
    pub(crate) reading: Option<Reading>,
    /// The view on screen went stale while the card or folder being read waited to replace it: it
    /// is read again, quietly, only if the reading ends without replacing it.
    pub(crate) stale_while_reading: bool,
    /// The last reading's job whose end Select put in words, cancelled or failed: long work leaves
    /// it no sentence of its own, so the status bar says it once, whichever hears of it first.
    pub(crate) worded: Option<String>,
    /// `card.list`, `volume.list` and `index.folders` (and `device.list`): one read in flight, one
    /// waiting.
    pub(crate) disks: Coalesce<()>,
    /// The desktop asks for cameras and phones connected by cable (`device.list`): the
    /// `sources.devices` flag is on for this launch and the platform has a device backend, or an
    /// evidence launch handed its host a scripted one. Decided once, at launch.
    pub(crate) devices: bool,
    /// A folder this desktop is adding: its `index.add-folder` in flight, then its first listing
    /// until it ends.
    pub(crate) adding: Option<Adding>,
    /// `catalog.info`: one read in flight, one waiting.
    pub(crate) counts: Coalesce<()>,
    /// The volumes and folders On disk whose `disk.folders` is in flight.
    pub(crate) listing: BTreeSet<PathBuf>,
    /// This desktop's newest library change and the gesture that made it: its label is read from
    /// the journal for the status bar.
    pub(crate) change: Option<(u64, LibraryGesture)>,
    /// The newest library change this desktop recorded, by any gesture — a pick, an undo, a
    /// relink, a Locate: a view read again at that change was not changed elsewhere.
    pub(crate) own_change: Option<u64>,
    /// The change whose label is being read.
    pub(crate) label: Option<u64>,
    /// The last library request this desktop sent and what the owner answered, for evidence.
    pub(crate) library: Option<Value>,
    /// The grid's decoded previews: each cell's handle, made once and held under the byte budget.
    pub(crate) previews: SelectPreviews,
    /// The Info panel's preview of the one photograph selected, at the panel's size.
    pub(crate) focused: SelectPreviews,
    /// The loupe's decoded frames and focus check (`app/loupe.rs`).
    pub(crate) loupe: crate::app::loupe::Loupe,
    /// The catalog's reads in flight: its folders and collections, a total and a selection's rows.
    pub(crate) catalog: SelectCatalog,
    /// The newest `merge.plan` the menu asked for; an answer for any other is dropped.
    pub(crate) merge_plans: u64,
    /// The newest owner task the preview sheet asked for, numbered.
    pub(crate) merge_serial: u64,
    /// The preview sheet's picture, decoded, and the revision's picture being decoded.
    pub(crate) merge_picture: Option<crate::app::select_merge::SheetPicture>,
    pub(crate) merge_picture_wanted: Option<PathBuf>,
    /// The newest record of the preview's job, and the newest `merge.preview-close` sent, for
    /// evidence.
    pub(crate) preview_record: Option<Value>,
    pub(crate) preview_closed: Option<Value>,
    /// The requests the newest merge's start sent, in order, for evidence.
    pub(crate) merge_sent: Option<Value>,
    /// The newest record of the running merge's job, for evidence.
    pub(crate) merge_record: Option<Value>,
    /// The held click is a merge's result: once it is selected, the grid scrolls to show it.
    pub(crate) reveal_held: bool,
    /// The newest `stack.set-expanded` parameters sent, for evidence.
    pub(crate) stack_sent: Option<Value>,
    /// The `merge.plan` parameters the newest menu sent, one a kind it offers, for evidence.
    pub(crate) plan_sent: Vec<Value>,
    /// The answers to the newest menu's plans, in the order they came, each with its kind: the
    /// plan or the error. The menu's plans are in flight while it has fewer than it sent.
    pub(crate) plan_answers: Vec<Value>,
    /// The newest `merge.inspect` parameters the Info panel sent, for evidence.
    pub(crate) inspect_sent: Option<Value>,
}

/// A card or a folder on disk whose listing and headers the index lane is reading.
#[derive(Clone, Debug)]
pub(crate) struct Reading {
    pub(crate) source: ReadSource,
    /// The `index.refresh` job, once the owner has answered with it.
    pub(crate) job: Option<String>,
}

/// A folder this desktop is adding to the indexed folders.
#[derive(Clone, Debug, Default)]
pub(crate) struct Adding {
    /// The `index.add-folder` parameters sent, as an agent writes them.
    pub(crate) request: Value,
    /// The `index.refresh` job that lists it, once `index.add-folder` has answered with it; none
    /// while that request is in flight.
    pub(crate) job: Option<String>,
}

/// Why a view is being evaluated, which the status bar says once it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Reread {
    /// A source, filter, sort or grouping was chosen: the status bar names the view.
    #[default]
    Asked,
    /// A wake's staleness check found it stale: another client's library change, which the status
    /// bar says, or the index alone moving, which it does not.
    Elsewhere,
    /// This desktop's own library change made it stale; the status bar says that change.
    Own,
    /// It went stale while the index lane read a card or folder for this desktop, whose batches
    /// are the likeliest change: the status bar keeps saying how far the reading has got.
    Quiet,
}

impl Default for Select {
    fn default() -> Self {
        let state = SelectState {
            home: std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from),
            ..SelectState::default()
        };
        let layout = GridLayout::new(Vec::new(), metrics(&state), 0.0);
        Self {
            state,
            layout,
            scroll: 0.0,
            viewport: Size::ZERO,
            anchor: None,
            serial: 0,
            check: Coalesce::default(),
            check_on_show: false,
            facets_answered: 0,
            evidence_after: None,
            evidence_indexed: false,
            asked_at: None,
            held_click: None,
            reread: Reread::Asked,
            reading: None,
            stale_while_reading: false,
            worded: None,
            disks: Coalesce::default(),
            devices: false,
            adding: None,
            counts: Coalesce::default(),
            listing: BTreeSet::new(),
            change: None,
            own_change: None,
            label: None,
            library: None,
            previews: SelectPreviews::default(),
            focused: SelectPreviews::with_budget(crate::app::select_previews::FOCUSED_BUDGET_BYTES),
            loupe: crate::app::loupe::Loupe::default(),
            catalog: SelectCatalog::default(),
            merge_plans: 0,
            merge_serial: 0,
            merge_picture: None,
            merge_picture_wanted: None,
            preview_record: None,
            preview_closed: None,
            merge_sent: None,
            merge_record: None,
            reveal_held: false,
            stack_sent: None,
            plan_sent: Vec::new(),
            plan_answers: Vec::new(),
            inspect_sent: None,
        }
    }
}

/// The grid's metrics for the preset the view is drawn with, at the size slider's width.
fn metrics(state: &SelectState) -> GridMetrics {
    if state.over_catalog() {
        GridMetrics::catalog(state.cell_width())
    } else {
        GridMetrics::select(state.cell_width())
    }
}

/// The grid widget's blocks for the view model's.
pub(crate) fn grid_blocks(content: &GridContent) -> Vec<GridBlock> {
    content
        .blocks
        .iter()
        .map(|block| match block {
            Block::Day { title, detail } => GridBlock::Day(GridHeading {
                title: title.clone(),
                detail: detail.clone(),
            }),
            Block::Camera { title, detail } => GridBlock::Camera(GridHeading {
                title: title.clone(),
                detail: detail.clone(),
            }),
            Block::Moment {
                kind,
                title,
                detail,
                evidence,
                picked,
                actions,
                frames,
                collapsed,
                ..
            } => GridBlock::Moment {
                header: MomentHeader {
                    kind: match kind {
                        luxforge_core::catalog_types::MomentKind::Bracket => MomentKind::Bracket,
                        luxforge_core::catalog_types::MomentKind::Panorama => MomentKind::Panorama,
                        luxforge_core::catalog_types::MomentKind::Burst
                        | luxforge_core::catalog_types::MomentKind::Single => MomentKind::Burst,
                    },
                    title: title.clone(),
                    detail: detail.clone(),
                    evidence: evidence.clone(),
                    picked: picked.clone(),
                    actions: actions
                        .iter()
                        .map(|action| HeaderAction {
                            label: action.label(),
                            primary: action.primary(),
                        })
                        .collect(),
                },
                frames: *frames,
                collapsed: *collapsed,
            },
            Block::Stack {
                kind,
                title,
                detail,
                frames,
                action,
                ..
            } => GridBlock::Moment {
                header: MomentHeader {
                    kind: match kind {
                        MergeKind::Hdr => MomentKind::HdrStack,
                        MergeKind::Panorama => MomentKind::PanoramaStack,
                    },
                    title: title.clone(),
                    detail: detail.clone(),
                    evidence: None,
                    picked: None,
                    actions: vec![HeaderAction::new(action.label())],
                },
                frames: *frames,
                collapsed: false,
            },
            Block::Singles(count) => GridBlock::Singles(*count),
            Block::Pending {
                kind,
                title,
                detail,
                progress,
                action,
                failed,
            } => GridBlock::Pending(PendingRow {
                icon: crate::view::select_merge::icon(
                    crate::state::select_merge::words(*kind).icon,
                ),
                title: title.clone(),
                detail: detail.clone(),
                progress: *progress,
                action: Some(action.clone()),
                failed: *failed,
            }),
        })
        .collect()
}

fn direction(step: Step) -> GridDirection {
    match step {
        Step::Left => GridDirection::Left,
        Step::Right => GridDirection::Right,
        Step::Up => GridDirection::Up,
        Step::Down => GridDirection::Down,
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

// -- The owner calls, each the body of one owner task (or, for `browse.select`, the one synchronous
// call), so a test runs exactly what a task would against a real owner. --

/// `browse.view` with the whole query, then `session.state` for the selection the owner carried
/// over to the new evaluation.
pub(crate) fn evaluate_now(
    owner: &OwnerHandle,
    client: ClientId,
    query: &ViewQuery,
) -> Result<Box<(ViewSummary, ClientSession)>, String> {
    let (summary, _) = call(owner, client, "browse.view", model::view_params(query))?;
    let summary = parse::<ViewSummary>(summary)?;
    Ok(Box::new((summary, session_now(owner, client)?)))
}

/// `browse.facets` for the chips' menus.
pub(crate) fn facets_now(
    owner: &OwnerHandle,
    client: ClientId,
    query: &ViewQuery,
) -> Result<Facets, String> {
    let (counts, _) = call(owner, client, "browse.facets", model::facets_params(query))?;
    parse(counts)
}

/// `browse.rows` for one block.
pub(crate) fn rows_now(
    owner: &OwnerHandle,
    client: ClientId,
    request: &RowsRequest,
) -> Result<ViewRows, String> {
    let (rows, _) = call(owner, client, "browse.rows", model::rows_params(request))?;
    parse(rows)
}

/// `session.state`: the session, whose `browse` says whether the view went stale.
pub(crate) fn session_now(owner: &OwnerHandle, client: ClientId) -> Result<ClientSession, String> {
    let (session, _) = call(owner, client, "session.state", json!({}))?;
    parse(session)
}

/// `index.refresh` of a card, or of a folder on disk with its subfolders: the job that lists it.
pub(crate) fn refresh_now(
    owner: &OwnerHandle,
    client: ClientId,
    source: &ReadSource,
) -> Result<String, String> {
    let (started, _) = call(owner, client, "index.refresh", source.refresh_params())?;
    started["job_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("index.refresh answered no job: {started}"))
}

/// `job.read` for one job.
pub(crate) fn job_now(owner: &OwnerHandle, client: ClientId, job: &str) -> Result<Value, String> {
    let (record, _) = call(
        owner,
        client,
        luxforge_core::jobs::JOB_READ,
        json!({ "job_id": job }),
    )?;
    Ok(record)
}

/// What the sources panel's Cameras and cards and On disk are read from.
#[derive(Clone, Debug)]
pub(crate) struct Disks {
    pub(crate) cards: Cards,
    pub(crate) volumes: Volumes,
    pub(crate) indexed: IndexFolders,
    /// `device.list`'s answer, when the desktop asks for devices.
    pub(crate) devices: Option<DeviceList>,
}

/// `card.list`, `volume.list` and `index.folders`, for the sources panel's Cameras and cards and
/// On disk, and `device.list` with them when `devices` says the desktop asks for devices: the
/// `sources.devices` flag is on for this launch and the platform has a device backend (or the
/// launch's host was handed a scripted one). Otherwise `device.list` is never sent.
pub(crate) fn disks_now(
    owner: &OwnerHandle,
    client: ClientId,
    devices: bool,
) -> Result<Box<Disks>, String> {
    let (cards, _) = call(owner, client, "card.list", json!({}))?;
    let (volumes, _) = call(owner, client, "volume.list", json!({}))?;
    let (indexed, _) = call(owner, client, "index.folders", json!({}))?;
    let devices = if devices {
        let (devices, _) = call(owner, client, "device.list", json!({}))?;
        Some(parse(devices)?)
    } else {
        None
    };
    Ok(Box::new(Disks {
        cards: parse(cards)?,
        volumes: parse(volumes)?,
        indexed: parse(indexed)?,
        devices,
    }))
}

/// `index.add-folder` of a folder, as this desktop's actor: the body of its owner task. The core
/// resolves the path on the index lane's query thread, so it is never sent from the update loop.
pub(crate) fn add_folder_now(
    owner: &OwnerHandle,
    client: ClientId,
    params: Value,
) -> Result<Value, CallError> {
    call_detailed(owner, client, "index.add-folder", params)
}

/// `disk.folders` for a volume or folder opened On disk.
pub(crate) fn folders_now(
    owner: &OwnerHandle,
    client: ClientId,
    path: &std::path::Path,
) -> Result<DiskFolders, String> {
    let (folders, _) = call(owner, client, "disk.folders", json!({ "path": path }))?;
    parse(folders)
}

/// `catalog.info`'s counts, behind the Catalog sources.
pub(crate) fn counts_now(owner: &OwnerHandle, client: ClientId) -> Result<CatalogCounts, String> {
    let (info, _) = call(owner, client, "catalog.info", json!({}))?;
    parse::<CatalogInfo>(info).map(|info| info.counts)
}

/// `library.journal` for the one change `sequence`, whose label the status bar says.
pub(crate) fn label_now(
    owner: &OwnerHandle,
    client: ClientId,
    sequence: u64,
) -> Result<Option<LibraryChange>, String> {
    let (page, _) = call(
        owner,
        client,
        "library.journal",
        model::journal_params(sequence),
    )?;
    let page = parse::<LibraryJournal>(page)?;
    Ok(page
        .changes
        .into_iter()
        .find(|change| change.sequence.0 == sequence))
}

/// One library change of this desktop's — `pick.set`, `library.undo` or `library.redo` — sent
/// synchronously, answered with what it recorded or its refusal with its data.
pub(crate) fn library_call(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<LibraryAnswer, CallError> {
    let answer = call_detailed(owner, client, method, params)?;
    serde_json::from_value(answer).map_err(|error| CallError {
        code: "internal".into(),
        message: format!("{method} answered unexpectedly: {error}"),
        data: None,
        job_id: None,
    })
}

/// `browse.select`, answered with the session.
pub(crate) fn select_call(
    owner: &OwnerHandle,
    client: ClientId,
    params: Value,
) -> Result<ClientSession, String> {
    let (session, _) = call(owner, client, "browse.select", params)?;
    parse(session)
}

impl Editor {
    /// One Select message.
    pub(crate) fn select_update(&mut self, message: SelectMessage) -> Task<Message> {
        match message {
            SelectMessage::Switch(shown) => return self.switch_workspace(shown),
            SelectMessage::Source(source) => {
                self.usage_interaction(luxforge_core::usage::Feature::BrowseView, false);
                self.select.state.menu = None;
                self.select.state.catalog.close();
                // Another view chosen while a card or folder is being read: the reading goes on
                // as the status bar's job, and its end leaves the view as it is.
                self.select.reading = None;
                self.select.stale_while_reading = false;
                return self.evaluate(model::source_query(source));
            }
            SelectMessage::BrowseFolder => {
                if self.view_state.picker_open || self.evidence.is_some() {
                    return Task::none();
                }
                self.view_state.picker_open = true;
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .pick_folder()
                            .await
                            .map(|folder| folder.path().to_path_buf())
                    },
                    |path| Message::Select(SelectMessage::FolderPicked(path)),
                );
            }
            SelectMessage::FolderPicked(path) => {
                self.view_state.picker_open = false;
                if let Some(path) = path {
                    return self.read_source(ReadSource::Folder(path));
                }
            }
            SelectMessage::Read(source) => return self.read_source(source),
            SelectMessage::Reading(result) => match result {
                Ok(job) => {
                    if let Some(source) = self.growing_source() {
                        // The camera's card is still being read, for minutes: what it has so far
                        // is shown now, and its listing's batches bring the rest.
                        self.select.reading = None;
                        self.select.stale_while_reading = false;
                        return self.evaluate(model::source_query(source));
                    }
                    if let Some(reading) = &mut self.select.reading {
                        reading.job = Some(job);
                    }
                }
                Err(error) => {
                    if let Some(reading) = &self.select.reading {
                        self.status.text = format!(
                            "Could not read {}: {error}",
                            reading.source.name(self.select.state.home.as_deref())
                        );
                        return self.reading_ended();
                    }
                }
            },
            SelectMessage::ReadWatched { job, result } => {
                if self
                    .select
                    .reading
                    .as_ref()
                    .and_then(|reading| reading.job.as_ref())
                    != Some(&job)
                {
                    return Task::none();
                }
                return self.reading_answered(result);
            }
            SelectMessage::Toggle(path) => return self.toggle_disk(path),
            SelectMessage::ToggleOnDisk => {
                self.select.state.on_disk_open = !self.select.state.on_disk_open;
            }
            SelectMessage::Listed { path, result } => {
                self.select.listing.remove(&path);
                match result {
                    Ok(folders) => {
                        self.select.state.disk.insert(path, folders);
                    }
                    Err(error) => {
                        self.status.text = format!(
                            "Could not list {}: {error}",
                            model::shown_path(&path, self.select.state.home.as_deref())
                        );
                        self.select.state.open.remove(&path);
                    }
                }
            }
            SelectMessage::Disks(result) => {
                self.select.disks.answered();
                match result {
                    Ok(answer) => {
                        let Disks {
                            cards,
                            volumes,
                            indexed,
                            devices,
                        } = *answer;
                        self.select.state.take_cards(cards);
                        self.select.state.take_devices(devices);
                        self.select.state.volumes = Some(volumes);
                        self.select.state.indexed = Some(indexed);
                    }
                    Err(error) => self.status.text = format!("Volumes unavailable: {error}"),
                }
                return self.start_disks();
            }
            SelectMessage::Counted(result) => {
                self.select.counts.answered();
                match result {
                    Ok(counts) => self.select.state.counts = Some(counts),
                    Err(error) => self.status.text = format!("Catalog counts unavailable: {error}"),
                }
                return self.start_counts();
            }
            SelectMessage::AddFolder => {
                if self.view_state.picker_open || self.evidence.is_some() {
                    return Task::none();
                }
                self.view_state.picker_open = true;
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Add a folder to the indexed folders")
                            .pick_folder()
                            .await
                            .map(|folder| folder.path().to_path_buf())
                    },
                    |path| Message::Select(SelectMessage::AddFolderPicked(path)),
                );
            }
            SelectMessage::AddFolderPicked(path) => {
                self.view_state.picker_open = false;
                if let Some(path) = path {
                    return self.add_folder(path);
                }
            }
            SelectMessage::FolderAdded { params, result } => {
                return self.folder_added(params, result);
            }
            SelectMessage::AddListed { job, result } => return self.add_listed(&job, result),
            SelectMessage::Dropped(path) => {
                if self.select_shown() {
                    return self.add_folder(path);
                }
                // In Develop a dropped file opens, as Open does.
                if self.view_state.picker_open || self.busy || self.evidence.is_some() {
                    return Task::none();
                }
                return self.open(path);
            }
            SelectMessage::IndexedMenu(menu) => {
                self.select.state.menu = None;
                self.select.state.catalog.close();
                self.select.state.forget = None;
                self.select.state.indexed_menu = menu;
            }
            SelectMessage::AskForget(path) => {
                self.select.state.menu = None;
                self.select.state.catalog.close();
                self.select.state.indexed_menu = None;
                self.select.state.forget = path;
            }
            SelectMessage::Forget => {
                let Some(path) = self.select.state.forget.take() else {
                    return Task::none();
                };
                let params = model::folder_params(&path, &request());
                return self.library_now(LibraryGesture::RemoveFolder, params);
            }
            SelectMessage::CopyAll {
                source,
                name,
                narrowed,
            } => {
                return self.choose_copy_folder(source, name, narrowed);
            }
            SelectMessage::CopyAllPicked {
                source,
                name,
                narrowed,
                folder,
            } => {
                self.view_state.picker_open = false;
                if let Some(folder) = folder {
                    return self.copy_all(source, name, narrowed, folder);
                }
            }
            SelectMessage::CopyAllStarted { source, result } => {
                self.copy_all_started(source, result);
            }
            SelectMessage::CopyAllEnded { job, result } => self.copy_all_ended(&job, result),
            SelectMessage::DismissCopied => self.select.state.copied = None,
            SelectMessage::DismissCard => self.select.state.card_notice = None,
            SelectMessage::PickToastExpired(number) => {
                let state = &mut self.select.state;
                if state
                    .pick_toast
                    .as_ref()
                    .is_some_and(|(shown, _)| *shown == number)
                {
                    state.pick_toast = None;
                }
            }
            SelectMessage::Context(context) => return self.context_menu(context),
            SelectMessage::Pick => return self.pick_selection(),
            SelectMessage::PickAll(number) => return self.pick_all(number),
            SelectMessage::Merge(message) => return self.merge_update(message),
            SelectMessage::Undo | SelectMessage::Redo => {
                // The folder being added is the change an undo would name once it is recorded.
                if self
                    .select
                    .adding
                    .as_ref()
                    .is_some_and(|adding| adding.job.is_none())
                {
                    self.status.text = "Waiting for the folder being added".into();
                    return Task::none();
                }
                let gesture = if matches!(message, SelectMessage::Undo) {
                    LibraryGesture::Undo
                } else {
                    LibraryGesture::Redo
                };
                return self.library_now(gesture, model::library_params(&request()));
            }
            SelectMessage::Labelled { sequence, result } => self.labelled(sequence, result),
            SelectMessage::Change(change) => {
                self.select.state.menu = None;
                if let Some(query) = &self.select.state.query {
                    let query = model::changed(query, &change);
                    self.usage_interaction(luxforge_core::usage::Feature::BrowseView, false);
                    return self.evaluate(query);
                }
            }
            SelectMessage::Menu(menu) => {
                self.select.state.menu = menu;
                self.select.state.catalog.close();
                self.select.state.indexed_menu = None;
                self.select.state.forget = None;
            }
            SelectMessage::Viewed { serial, result } => return self.viewed(serial, result),
            SelectMessage::Faceted { serial, result } => {
                if serial == self.select.serial {
                    // A failure leaves the menus saying the counts are unavailable.
                    self.select.state.facets = result.ok();
                    self.select.facets_answered = serial;
                }
            }
            SelectMessage::Rows {
                revision,
                from,
                result,
            } => match result {
                // Rows of another revision or window than asked are no answer to this request.
                Ok(rows) if rows.revision == revision && rows.from == from => {
                    let wanted = self.wanted_items();
                    self.select
                        .state
                        .rows
                        .answered(revision, from, rows.rows, wanted);
                }
                Ok(_) => self.select.state.rows.failed(revision, from),
                Err(error) => {
                    if revision == self.select.state.rows.revision() {
                        self.status.text = format!("Rows unavailable: {error}");
                    }
                    self.select.state.rows.failed(revision, from);
                }
            },
            SelectMessage::Scrolled(offset) => {
                self.select.scroll = self
                    .select
                    .layout
                    .clamp_scroll(offset, self.select.viewport.height);
                // The update whose redraw draws the grid at this offset, for timing evidence.
                self.event("select_scrolled", || json!({"scroll": self.select.scroll}));
            }
            SelectMessage::Viewport(size) => {
                let relayout = (self.select.layout.width() - size.width).abs() >= 0.5;
                self.select.viewport = size;
                if relayout {
                    self.select
                        .layout
                        .relayout(metrics(&self.select.state), size.width);
                }
                self.select.scroll = self
                    .select
                    .layout
                    .clamp_scroll(self.select.scroll, size.height);
            }
            SelectMessage::Press(press) => {
                // A double-click on a photograph of a catalog view opens it in Develop, with the
                // photograph's own catalog folder as the Develop folder.
                let open = (press.double && self.select.state.over_catalog()).then_some(press.item);
                self.press(press);
                if let Some(position) = open {
                    return self.develop_update(
                        crate::app::message::develop::DevelopMessage::OpenAt(position),
                    );
                }
            }
            SelectMessage::Move { step, extend } => self.move_active(step, extend),
            SelectMessage::SelectAll => {
                self.select_now(SelectGesture::All);
            }
            SelectMessage::SelectNone => {
                self.select_now(SelectGesture::Nothing);
            }
            SelectMessage::Collapse => return self.collapse(),
            SelectMessage::CellWidth(width) => {
                self.select.state.set_cell_width(width);
                let width = self.select.layout.width();
                self.select
                    .layout
                    .relayout(metrics(&self.select.state), width);
                self.select.scroll = self.near_active(self.select.scroll);
            }
            SelectMessage::TogglePanel(panel) => {
                self.usage_interaction(
                    match panel {
                        SelectPanel::Sources => luxforge_core::usage::Feature::PanelToggle,
                        SelectPanel::Info => luxforge_core::usage::Feature::InformationPanel,
                    },
                    false,
                );
                let state = &mut self.select.state;
                match panel {
                    SelectPanel::Sources => state.sources_panel = !state.sources_panel,
                    SelectPanel::Info => state.info_panel = !state.info_panel,
                }
            }
            SelectMessage::TogglePanels => {
                self.usage_interaction(luxforge_core::usage::Feature::PanelToggle, false);
                let state = &mut self.select.state;
                let show = !(state.sources_panel || state.info_panel);
                state.sources_panel = show;
                state.info_panel = show;
            }
            SelectMessage::Checked(result) => return self.checked(result),
            SelectMessage::Loupe(message) => return self.loupe_update(message),
            SelectMessage::Missing(message) => return self.missing_update(message),
            SelectMessage::Catalog(message) => return self.catalog_update(message),
            SelectMessage::Previews(message) => {
                let select = &mut self.select;
                let mut tasks = Vec::with_capacity(2);
                // Both caches' decodes and the owner's one wake arrive as this signal.
                if matches!(message, SelectPreviewMessage::Woken) {
                    select.focused.woken_with(&select.previews);
                    tasks.push(
                        select
                            .focused
                            .update(&self.owner, self.client, SelectPreviewMessage::Woken)
                            .map(focused_message),
                    );
                }
                tasks.push(
                    select
                        .previews
                        .update(&self.owner, self.client, message)
                        .map(previews_message),
                );
                return Task::batch(tasks);
            }
            SelectMessage::Focused(message) => {
                return self
                    .select
                    .focused
                    .update(&self.owner, self.client, message)
                    .map(focused_message);
            }
        }
        Task::none()
    }

    /// Nothing Select asked the owner for is in flight or still wanted, and the cells on screen have
    /// their previews or nothing to wait for: what an evidence step settles on.
    pub(crate) fn select_quiet(&self) -> bool {
        self.select_reads_quiet()
            && self.select.previews.settled()
            && self.select.focused.settled()
            && self.loupe_settled()
    }

    /// Nothing Select asked the owner for is in flight or still wanted: the view and its facets, a staleness check and the rows near the screen have all answered.
    pub(crate) fn select_reads_quiet(&self) -> bool {
        let select = &self.select;
        select.reading.is_none()
            && !select.state.loading
            && select.check.idle()
            && select.disks.idle()
            && select.adding.is_none()
            && select.counts.idle()
            && select.listing.is_empty()
            && select.label.is_none()
            && (select.state.query.is_none() || select.facets_answered == select.serial)
            && select.state.rows.in_flight().is_none()
            && (select.state.summary.is_none() || !select.state.rows.wants(self.wanted_items()))
            && self.missing_quiet()
            && self.catalog_quiet()
    }

    /// The Select workspace is on screen.
    pub(crate) fn select_shown(&self) -> bool {
        self.select.state.shown == Shown::Select
    }

    /// The panel at the window's left edge is on screen: the sources panel in Select, the state
    /// panel in Develop. The Performance section is pinned at its foot in both.
    pub(crate) fn left_panel_shown(&self) -> bool {
        if self.select_shown() {
            self.select.state.sources_panel
        } else {
            self.session.workspace.state_panel
        }
    }

    /// The owner woke the desktop for another client's change: while Select is shown, read the
    /// session to see whether the view went stale; otherwise do so once Select is shown again.
    pub(crate) fn select_woken(&mut self) {
        if self.select_shown() {
            self.select.check.offer(());
        } else {
            self.select.check_on_show = true;
        }
    }

    /// With no file requested at launch, an empty catalog starts in Select. Use the same counts
    /// and workspace entry path as the Catalog sources and the workspace switch. Such a launch
    /// lands where Develop was left once the launch's read finds it
    /// ([`Editor::develop_place_remembered`]).
    pub(super) fn startup_workspace(&mut self) -> Task<Message> {
        self.develop.remembered.restore = true;
        match counts_now(&self.owner, self.client) {
            Ok(counts) if counts.photographs == 0 => {
                // Keep any launch diagnostic already in the status line.
                let status = self.status.text.clone();
                let task = self.switch_workspace(Shown::Select);
                self.status.text = status;
                self.select.state.counts = Some(counts);
                task
            }
            Ok(_) => Task::none(),
            Err(reason) => {
                self.status.text = format!("Could not read catalog counts: {reason}");
                Task::none()
            }
        }
    }

    /// Switch workspaces. Nothing is committed, discarded or paused, and each keeps its state;
    /// Select is refused while a Develop draft is open, through the one start refusal.
    fn switch_workspace(&mut self, shown: Shown) -> Task<Message> {
        if self.select.state.shown == shown {
            return Task::none();
        }
        if shown == Shown::Develop {
            return self.enter_develop();
        }
        // The candidate Remove shows gives way; the frame read back after its cancel is the
        // photograph as committed, and what it asks for next runs unless this start replaces it.
        let yielded = self.yield_candidate();
        if let Some(reason) = self.gesture_refusal(Starting::Workspace) {
            self.status.text = reason;
            return yielded;
        }
        self.palette.open = false;
        self.view_state.menu = None;
        self.select.state.shown = Shown::Select;
        self.usage_workspace(luxforge_core::usage::Workspace::Select);
        self.controls.ui.analysis_reports.clear();
        self.status.text = "Showing Select".into();
        if std::mem::take(&mut self.select.check_on_show) {
            self.select.check.offer(());
        }
        // The cards and volumes, and the catalog's counts, as they are now.
        Task::batch([yielded, self.read_disks(), self.read_counts()])
    }

    pub(crate) fn show_develop_workspace(&mut self) -> Task<Message> {
        self.select.state.menu = None;
        self.select.state.catalog.close();
        if self.select.state.shown == Shown::Select {
            self.usage_workspace(luxforge_core::usage::Workspace::Develop);
        }
        self.introduction_left();
        self.select.state.shown = Shown::Develop;
        self.select.previews.release();
        self.select.focused.release();
        self.loupe_leave()
    }

    /// Browse a card or a folder on disk: the index lane lists it, a folder with its subfolders,
    /// and reads each file's header (`index.refresh`, a job), and it is viewed once the job has
    /// ended. The status bar says it is reading until then, and a first look that takes a while
    /// shows its progress sheet (long-running work). The job's progress and end reach the desktop
    /// through the activity board ([`Editor::reading_followed`]); its authoritative `job.wait`
    /// reader adopts the final result independently of presentation visibility.
    pub(crate) fn read_source(&mut self, source: ReadSource) -> Task<Message> {
        if let ReadSource::Folder(path) = &source
            && luxforge_core::catalog_types::disk::broad_folder(
                path,
                self.select.state.home.as_deref(),
            )
        {
            self.status.text = "Choose a specific subfolder to browse photos".into();
            if self.select.state.open.contains(path) {
                return Task::none();
            }
            return self.toggle_disk(path.clone());
        }
        match &source {
            ReadSource::Folder(path) => self.select.state.folder = Some(path.clone()),
            // Browsing the card or device its notice offers answers the notice.
            ReadSource::Card { volume_id, .. } => {
                if matches!(&self.select.state.card_notice, Some(Connected::Card(held)) if held == volume_id)
                {
                    self.select.state.card_notice = None;
                }
            }
            ReadSource::Device { device_id, .. } => {
                if self.select.state.card_notice == Some(Connected::Device(*device_id)) {
                    self.select.state.card_notice = None;
                }
            }
        }
        self.select.state.menu = None;
        self.status.text = format!(
            "Reading {}\u{2026}",
            source.name(self.select.state.home.as_deref())
        );
        self.select.reading = Some(Reading {
            source: source.clone(),
            job: None,
        });
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || refresh_now(&owner, client, &source),
            |result| Message::Select(SelectMessage::Reading(result)),
        )
    }

    /// Open a volume or folder On disk, reading its subfolders (`disk.folders`), or close it.
    fn toggle_disk(&mut self, path: PathBuf) -> Task<Message> {
        if self.select.state.open.remove(&path) {
            return Task::none();
        }
        self.select.state.open.insert(path.clone());
        if !self.select.listing.insert(path.clone()) {
            return Task::none();
        }
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || {
                let result = folders_now(&owner, client, &path);
                (path, result)
            },
            |(path, result)| Message::Select(SelectMessage::Listed { path, result }),
        )
    }

    /// Ask `card.list`, `volume.list` and `index.folders` again.
    pub(crate) fn read_disks(&mut self) -> Task<Message> {
        self.select.disks.offer(());
        self.start_disks()
    }

    fn start_disks(&mut self) -> Task<Message> {
        if self.select.disks.start().is_none() {
            return Task::none();
        }
        let (owner, client, devices) = (self.owner.clone(), self.client, self.select.devices);
        owner_task(
            move || disks_now(&owner, client, devices),
            |result| Message::Select(SelectMessage::Disks(result)),
        )
    }

    /// Ask `catalog.info` again for the Catalog sources' counts, and the catalog's folders and
    /// collections with them ([`crate::app::select_catalog`]).
    pub(crate) fn read_counts(&mut self) -> Task<Message> {
        self.select.counts.offer(());
        self.select.catalog.lists.offer(());
        self.start_counts()
    }

    fn start_counts(&mut self) -> Task<Message> {
        if self.select.counts.start().is_none() {
            return Task::none();
        }
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || counts_now(&owner, client),
            |result| Message::Select(SelectMessage::Counted(result)),
        )
    }

    /// The board supplies visible status progress. Final adoption is owned by the job reader,
    /// which waits for the authoritative record after its result has been published.
    pub(crate) fn reading_followed(&mut self) -> Task<Message> {
        let Some(reading) = &self.select.reading else {
            return Task::none();
        };
        let Some(job) = reading.job.as_deref() else {
            return Task::none();
        };
        match self.long_work.state.job(job) {
            Some(running) => {
                // Sent to the background, the job is the status bar's job: the line is left free.
                if self.long_work.state.background.as_deref() == Some(job) {
                    return Task::none();
                }
                let name = reading.source.name(self.select.state.home.as_deref());
                if let Some(progress) = running
                    .entry
                    .progress
                    .as_ref()
                    .and_then(|progress| progress.message.as_deref())
                {
                    self.status.text = format!("Reading {name} \u{b7} {progress}");
                }
                Task::none()
            }
            None => Task::none(),
        }
    }

    /// The device being read for this desktop, when it was being listed as last heard: its listing
    /// or its headers can take minutes, and the view fills meanwhile.
    fn growing_source(&self) -> Option<ViewSource> {
        let reading = self.select.reading.as_ref()?;
        let ReadSource::Device { device_id, .. } = reading.source else {
            return None;
        };
        self.select
            .state
            .connected_device(device_id)
            .is_some_and(|device| device.state == ConnectedState::Listing)
            .then_some(ViewSource::Device { device_id })
    }

    /// The reading source's job answered: still running, it says how far it has got; ended, the
    /// card or folder is viewed; failed or cancelled, the status bar says so and nothing is viewed.
    fn reading_answered(&mut self, result: Result<Value, String>) -> Task<Message> {
        let Some(reading) = self.select.reading.clone() else {
            return Task::none();
        };
        let name = reading.source.name(self.select.state.home.as_deref());
        let record = match result {
            Ok(record) => record,
            Err(error) => {
                self.status.text = format!("Could not read {name}: {error}");
                return self.reading_ended();
            }
        };
        match record["status"].as_str() {
            Some("queued" | "running") => {
                self.status.text = match record["progress"]["message"].as_str() {
                    Some(progress) => format!("Reading {name} \u{b7} {progress}"),
                    None => format!("Reading {name}\u{2026}"),
                };
                Task::none()
            }
            Some("ready") => {
                self.select.reading = None;
                self.select.stale_while_reading = false;
                let source = match reading.source {
                    // The folder as the index listed it — its canonical path, which a symbolic
                    // link in the chosen one resolves to — is the one its files are indexed under.
                    ReadSource::Folder(chosen) => {
                        let path = record["result"]["roots"][0]
                            .as_str()
                            .map_or(chosen, PathBuf::from);
                        self.select.state.folder = Some(path.clone());
                        ViewSource::Folder {
                            path,
                            subfolders: true,
                        }
                    }
                    ReadSource::Card { volume_id, .. } => ViewSource::Card { volume_id },
                    ReadSource::Device { device_id, .. } => ViewSource::Device { device_id },
                };
                // A listed card or device now says how many files it holds.
                let disks = if matches!(source, ViewSource::Card { .. } | ViewSource::Device { .. })
                {
                    self.read_disks()
                } else {
                    Task::none()
                };
                Task::batch([disks, self.evaluate(model::source_query(source))])
            }
            Some("cancelled") => {
                self.status.text = format!("Cancelled reading {name}");
                self.select.worded = reading.job.clone();
                self.reading_ended()
            }
            other => {
                self.select.worded = reading.job.clone();
                let reason = record["error"]["message"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("the listing ended {}", other.unwrap_or("unknown")));
                self.status.text = format!("Could not read {name}: {reason}");
                self.reading_ended()
            }
        }
    }

    /// Evaluate `query` into this client's one view: `browse.view` with the whole query and nothing
    /// else, then the session it left, in one owner task; and the chips' `browse.facets` beside it.
    pub(crate) fn evaluate(&mut self, query: ViewQuery) -> Task<Message> {
        self.remember_develop_folder(&query);
        let changed_source = self
            .select
            .state
            .query
            .as_ref()
            .is_none_or(|held| held.source != query.source);
        // A source change can clear the owner's active frame. Show the new grid rather than leaving
        // an empty loupe over the frames the person needs to choose from.
        let grid = if changed_source {
            self.loupe_close()
        } else {
            Task::none()
        };
        let state = &mut self.select.state;
        if changed_source {
            state.facets = None;
        }
        self.select.serial += 1;
        self.select.asked_at = Some(std::time::Instant::now());
        self.select.reread = Reread::Asked;
        // Whatever made the view stale, it is being read now.
        self.select.stale_while_reading = false;
        let serial = self.select.serial;
        state.query = Some(query.clone());
        state.loading = true;
        state.view_error = None;
        let (owner, client) = (self.owner.clone(), self.client);
        let counted_query = query.clone();
        let evaluated = owner_task(
            move || evaluate_now(&owner, client, &query),
            move |result| Message::Select(SelectMessage::Viewed { serial, result }),
        );
        let owner = self.owner.clone();
        let counted = owner_task(
            move || facets_now(&owner, client, &counted_query),
            move |result| Message::Select(SelectMessage::Faceted { serial, result }),
        );
        Task::batch([grid, evaluated, counted])
    }

    /// Adopt an evaluation that is still the newest: its summary, the session it left, the grid laid
    /// out from its group layout, and a scroll that stays near the active item for the same source
    /// and starts at the top for a new one.
    fn viewed(
        &mut self,
        serial: u64,
        result: Result<Box<(ViewSummary, ClientSession)>, String>,
    ) -> Task<Message> {
        if serial != self.select.serial {
            return Task::none();
        }
        self.select.state.loading = false;
        match result {
            Ok(answer) => {
                let (summary, session) = *answer;
                let asked_ms = self
                    .select
                    .asked_at
                    .map(|asked| asked.elapsed().as_secs_f64() * 1000.0);
                self.event("select_viewed", || {
                    json!({
                        "serial": serial,
                        "answered_ms": asked_ms,
                        "count": summary.count,
                        "moments": summary.groups.moments.len(),
                        "index_revision": summary.index_revision,
                    })
                });
                // Whether the active item was on screen, which decides whether the scroll follows
                // it or stays where the person left it.
                let active_shown = self.active_on_screen();
                let was_active = self.session.browse.selection.active;
                self.adopt(session);
                let now_active = self.session.browse.selection.active;
                self.remember_develop_folder(&summary.query);
                let state = &mut self.select.state;
                let previous = state.summary.take();
                let same_source = previous
                    .as_ref()
                    .is_some_and(|held| held.query.source == summary.query.source);
                // Whether a library change was recorded since the view on screen was read, and
                // was not this desktop's own newest: only that is a change made elsewhere.
                let library_moved = previous
                    .as_ref()
                    .is_none_or(|held| held.library_sequence != summary.library_sequence)
                    && self.select.own_change != Some(summary.library_sequence.0);
                if previous
                    .as_ref()
                    .is_none_or(|held| held.query != summary.query)
                {
                    state.collapsed.clear();
                }
                if let luxforge_core::catalog_types::ViewSource::Folder { path, .. } =
                    &summary.query.source
                {
                    state.folder = Some(path.clone());
                }
                // The same source read again keeps the active item's row, and its neighbours' when
                // they kept their places, until the new revision's rows arrive: the loupe's frame
                // never goes without one.
                let carried = if same_source {
                    model::carried_rows(&state.rows, was_active, now_active, summary.count)
                } else {
                    Vec::new()
                };
                state
                    .rows
                    .reset_carrying(summary.revision, summary.count, carried);
                state.query = Some(summary.query.clone());
                let count = model::thousands(summary.count);
                state.summary = Some(summary);
                state.view_error = None;
                let name = model::title(state).name;
                match std::mem::take(&mut self.select.reread) {
                    Reread::Asked => self.status.text = format!("{name} \u{b7} {count} in view"),
                    Reread::Elsewhere if library_moved => {
                        self.status.text = format!(
                            "{name} changed elsewhere and was read again \u{b7} {count} in view"
                        );
                    }
                    // The status bar says the change itself, from its label, or the reading's
                    // progress; and the index alone moving — a card or folder being read, grid
                    // previews' fingerprints landing, a folder's files changing on disk — reads
                    // the view again without a word.
                    Reread::Elsewhere | Reread::Own | Reread::Quiet => {}
                }
                self.rebuild_grid();
                if same_source {
                    // The same source read again keeps its scroll, moved as little as keeps the
                    // active item in view when it was: scrolled away from it, to a bracket's Pick
                    // all say, the grid stays where it is.
                    self.select.scroll = if active_shown {
                        self.near_active(self.select.scroll)
                    } else {
                        let height = self.select.viewport.height;
                        self.select.layout.clamp_scroll(self.select.scroll, height)
                    };
                } else {
                    self.select.scroll = 0.0;
                    self.select.anchor = None;
                }
                self.loupe_replay_held(true);
                self.replay_click();
            }
            Err(error) => {
                self.loupe_replay_held(false);
                self.select.held_click = None;
                let state = &mut self.select.state;
                state.summary = None;
                state.rows.reset(0, 0);
                let error = format!("View unavailable: {error}");
                self.status.text = error.clone();
                state.view_error = Some(error);
                self.rebuild_grid();
                self.select.scroll = 0.0;
                self.select.anchor = None;
            }
        }
        // A same-source filter or refresh can remove the active frame too. Wait for the answer
        // before deciding, so an in-flight refresh never closes a loupe that still has its frame.
        if self.select.state.loupe.open
            && crate::state::loupe::subject(
                self.select.state.summary.as_ref(),
                &self.session.browse,
            )
            .is_none()
        {
            return self.loupe_close();
        }
        Task::none()
    }

    /// Make the grid's blocks from the summary and lay them out at the width the widget reported.
    pub(crate) fn rebuild_grid(&mut self) {
        let state = &mut self.select.state;
        state.content = match &state.summary {
            Some(summary) => model::grid_content(summary, &state.collapsed),
            None => GridContent::default(),
        };
        // The merge this desktop is running shows its row before the frames it merges.
        if let Some((position, pending)) = self.pending_block() {
            self.select.state.content.insert_pending(position, pending);
        }
        let state = &mut self.select.state;
        self.select.layout = GridLayout::new(
            grid_blocks(&state.content),
            metrics(state),
            self.select.viewport.width,
        );
    }

    /// The session's selection in the view on screen.
    pub(crate) fn selection(&self) -> SelectionModel {
        SelectionModel::of(&self.session.browse, self.select.state.revision())
    }

    /// `scroll` moved as little as shows the active item, or clamped to the content.
    fn near_active(&self, scroll: f32) -> f32 {
        let height = self.select.viewport.height;
        match self.selection().active {
            Some(active) => self.select.layout.reveal(active, scroll, height),
            None => self.select.layout.clamp_scroll(scroll, height),
        }
    }

    /// Whether the active item's cell is on screen in the grid as it is laid out now.
    fn active_on_screen(&self) -> bool {
        let layout = &self.select.layout;
        let Some(cell) = self
            .selection()
            .active
            .and_then(|active| layout.cell_of_item(active))
        else {
            return false;
        };
        layout
            .visible_cells(self.select.scroll, self.select.viewport.height, 0.0)
            .contains(&cell)
    }

    /// The items of the cells on and one screen either side of the grid's viewport: what the rows
    /// window reads.
    fn wanted_items(&self) -> Range<u32> {
        let layout = &self.select.layout;
        let height = self.select.viewport.height;
        let cells = layout.visible_cells(self.select.scroll, height, height);
        if cells.is_empty() {
            return 0..0;
        }
        let last = layout.cell(cells.end - 1);
        layout.cell(cells.start).item..last.item + last.span
    }

    /// The cell showing `item`, as its first item and span.
    fn cell_of(&self, item: u32) -> Option<(u32, u32)> {
        let layout = &self.select.layout;
        let cell = layout.cell(layout.cell_of_item(item)?);
        Some((cell.item, cell.span))
    }

    /// Where a Shift extension starts: the last click's or arrow key's cell, else the active one.
    fn anchor_cell(&self) -> Option<(u32, u32)> {
        self.select
            .anchor
            .or_else(|| self.selection().active)
            .and_then(|item| self.cell_of(item))
    }

    /// Send one selection gesture to the owner in this update and adopt the session it answers.
    /// Answers whether it was accepted.
    pub(crate) fn select_now(&mut self, gesture: SelectGesture) -> bool {
        let Some(revision) = self.select.state.revision() else {
            return false;
        };
        let params = model::select_params(gesture, Some(revision));
        match select_call(&self.owner, self.client, params) {
            Ok(session) => {
                self.adopt(session);
                true
            }
            Err(error) => {
                self.status.text = format!("Selection failed: {error}");
                false
            }
        }
    }

    /// The gesture a press on a cell is: Shift extends from the anchor, Cmd toggles the cell, and a
    /// plain click selects the cell alone.
    pub(crate) fn press_gesture(&self, press: &GridPress) -> SelectGesture {
        let target = (press.item, press.span);
        let anchor = press.modifiers.shift.then(|| self.anchor_cell()).flatten();
        match anchor {
            Some(anchor) => SelectGesture::Extend { anchor, target },
            None if press.modifiers.command => SelectGesture::Toggle {
                item: press.item,
                span: press.span,
                adding: !self.selection().selected(press.item, press.span),
            },
            None => SelectGesture::Only {
                item: press.item,
                span: press.span,
            },
        }
    }

    /// The gesture an arrow key is, and the cell it makes active: the neighbouring cell of the
    /// active item, or the first cell when none is active. `None` at the grid's edge. With Shift
    /// the selection extends from the anchor.
    pub(crate) fn move_gesture(
        &self,
        step: Step,
        extend: bool,
    ) -> Option<(SelectGesture, (u32, u32))> {
        let layout = &self.select.layout;
        if layout.cell_count() == 0 {
            return None;
        }
        let item = match self.selection().active {
            Some(active) => layout.neighbour(active, direction(step))?,
            None => layout.cell(0).item,
        };
        let target = self.cell_of(item)?;
        let gesture = if extend {
            SelectGesture::Extend {
                anchor: self.anchor_cell().unwrap_or(target),
                target,
            }
        } else {
            SelectGesture::Only {
                item: target.0,
                span: target.1,
            }
        };
        Some((gesture, target))
    }

    /// A click selects its cell, Cmd-click toggles it, Shift-click extends to it.
    fn press(&mut self, press: GridPress) {
        self.select.state.menu = None;
        let gesture = self.press_gesture(&press);
        // A plain click while the view is read again waits for it, by the items its cell shows.
        if let SelectGesture::Only { item, span } = gesture
            && self.select.state.loading
            && let Some(items) = self.cell_items(item, span)
        {
            let count = items.len();
            self.select.held_click = Some(items);
            self.event(
                "select_click_held",
                || json!({"position": item, "items": count}),
            );
            return;
        }
        if !matches!(gesture, SelectGesture::Extend { .. }) {
            self.select.anchor = Some(press.item);
        }
        self.select_now(gesture);
    }

    /// The items the cell of `span` items from `item` shows, by identity, when every row of it is
    /// held.
    fn cell_items(&self, item: u32, span: u32) -> Option<Vec<ItemRef>> {
        (item..item + span.max(1))
            .map(|position| {
                self.select
                    .state
                    .rows
                    .row(position)
                    .and_then(|row| match &row.item {
                        RowItem::File { file_id } => Some(ItemRef::File { file_id: *file_id }),
                        RowItem::Photo { asset_id } => Some(ItemRef::Photo {
                            asset_id: asset_id.clone(),
                        }),
                        // An HDR stack's original outside the view has no identity a selection
                        // names: the cell is selected by position once the view lands.
                        RowItem::Input { .. } => None,
                    })
            })
            .collect()
    }

    /// The view has been read again: a click held meanwhile selects its cell's items over the view
    /// that landed, by identity, and makes the first of them active. One no longer in the view is
    /// dropped, the status bar saying so.
    pub(crate) fn replay_click(&mut self) {
        let Some(items) = self.select.held_click.take() else {
            return;
        };
        let Some(revision) = self.select.state.revision() else {
            return;
        };
        let selected = select_call(
            &self.owner,
            self.client,
            json!({"mode": "replace", "items": items, "revision": revision}),
        );
        let session = match selected {
            Ok(session) => session,
            Err(error) => {
                self.event("select_click_dropped", || json!({"reason": error}));
                self.status.text = "The item clicked is no longer in the view".into();
                return;
            }
        };
        let first = session
            .browse
            .selection
            .ranges
            .first()
            .map(|range| range.start);
        self.adopt(session);
        let Some(first) = first else {
            return;
        };
        match select_call(
            &self.owner,
            self.client,
            json!({"mode": "add", "active": first, "revision": revision}),
        ) {
            Ok(session) => {
                self.adopt(session);
                self.select.anchor = Some(first);
                if std::mem::take(&mut self.select.reveal_held) {
                    self.select.scroll = self.select.layout.reveal(
                        first,
                        self.select.scroll,
                        self.select.viewport.height,
                    );
                }
            }
            Err(error) => self.status.text = format!("Selection failed: {error}"),
        }
    }

    /// An arrow key moves the active item and scrolls it into view.
    fn move_active(&mut self, step: Step, extend: bool) {
        let Some((gesture, target)) = self.move_gesture(step, extend) else {
            return;
        };
        self.select.anchor = Some(match gesture {
            SelectGesture::Extend { anchor, .. } => anchor.0,
            _ => target.0,
        });
        if self.select_now(gesture) {
            self.select.scroll = self.select.layout.reveal(
                target.0,
                self.select.scroll,
                self.select.viewport.height,
            );
        }
    }

    /// `S` collapses the burst the active item is in to one cell, or expands it again; on a merge's
    /// result or one of its originals, it collapses or expands the HDR stack through the owner.
    fn collapse(&mut self) -> Task<Message> {
        let Some(active) = self.selection().active else {
            return Task::none();
        };
        if self.in_shown_stack(active) {
            return self.toggle_stack_at(active);
        }
        let Some(burst) = self.select.state.burst_of(active) else {
            return Task::none();
        };
        let collapsed = &mut self.select.state.collapsed;
        if !collapsed.remove(&burst) {
            collapsed.insert(burst);
        }
        self.rebuild_grid();
        self.select.scroll =
            self.select
                .layout
                .reveal(active, self.select.scroll, self.select.viewport.height);
        Task::none()
    }

    /// The session read after a wake: adopt it, and evaluate a stale view again with the query it
    /// was evaluated from, reading the catalog's counts and the disks again beside it.
    fn checked(&mut self, result: Result<Box<ClientSession>, String>) -> Task<Message> {
        self.select.check.answered();
        let session = match result {
            Ok(session) => *session,
            Err(error) => {
                self.status.text = format!("Couldn't load the latest changes: {error}");
                return Task::none();
            }
        };
        let stale = session.browse.stale;
        self.adopt(session);
        let mut tasks = Vec::new();
        if stale || self.select.state.summary.is_none() {
            tasks.push(self.read_counts());
            tasks.push(self.read_disks());
        }
        if stale
            && !self.select.state.loading
            && let Some(query) = self
                .select
                .state
                .summary
                .as_ref()
                .map(|summary| summary.query.clone())
        {
            match self.reading_waits() {
                // The card or folder being read is about to replace the view, and its batches are
                // what make it stale: it is read again only if the reading ends without replacing
                // it.
                Some(true) => self.select.stale_while_reading = true,
                // Sent to the background, the reading goes on while the person browses: the view
                // is read again, without calling the reading's batches a change made elsewhere.
                Some(false) => {
                    tasks.push(self.evaluate(query));
                    self.select.reread = Reread::Quiet;
                }
                None => {
                    tasks.push(self.evaluate(query));
                    self.select.reread = Reread::Elsewhere;
                }
            }
        }
        Task::batch(tasks)
    }

    /// Whether a card or folder is being read for this desktop, and if so whether it still waits to
    /// replace the view (`true`) or was sent to the background (`false`).
    fn reading_waits(&self) -> Option<bool> {
        let reading = self.select.reading.as_ref()?;
        let background = self.long_work.state.background.as_deref();
        Some(reading.job.is_none() || reading.job.as_deref() != background)
    }

    /// The card or folder being read, while it waits to replace the view: the title names it.
    fn waiting_source(&self) -> Option<ReadSource> {
        if self.reading_waits() != Some(true) {
            return None;
        }
        self.select
            .reading
            .as_ref()
            .map(|reading| reading.source.clone())
    }

    /// The reading ended without replacing the view: failed, refused or cancelled. A view that went
    /// stale meanwhile is read again now, quietly, so the status bar keeps what the ending said.
    fn reading_ended(&mut self) -> Task<Message> {
        self.select.reading = None;
        if !std::mem::take(&mut self.select.stale_while_reading) || self.select.state.loading {
            return Task::none();
        }
        let Some(query) = self
            .select
            .state
            .summary
            .as_ref()
            .map(|summary| summary.query.clone())
        else {
            return Task::none();
        };
        let task = self.evaluate(query);
        self.select.reread = Reread::Quiet;
        task
    }

    // -- Indexed folders ---------------------------------------------------------------------------

    /// Add a folder to the indexed folders: `index.add-folder` as this desktop's actor, in an owner
    /// task, because the core resolves the path it names on the disk. Its answer is a library
    /// change, followed as every library change of this desktop's is, and the job that lists the
    /// folder, followed through the activity board until it ends.
    pub(crate) fn add_folder(&mut self, path: PathBuf) -> Task<Message> {
        if self.select.adding.is_some() {
            self.status.text = "A folder is being added: wait for it to be listed".into();
            return Task::none();
        }
        self.select.state.menu = None;
        self.select.state.catalog.close();
        self.status.text = format!(
            "Adding {}\u{2026}",
            model::shown_path(&path, self.select.state.home.as_deref())
        );
        let params = model::folder_params(&path, &request());
        self.select.adding = Some(Adding {
            request: params.clone(),
            ..Adding::default()
        });
        let (owner, client) = (self.owner.clone(), self.client);
        let sent = params.clone();
        owner_task(
            move || add_folder_now(&owner, client, sent),
            move |result| Message::Select(SelectMessage::FolderAdded { params, result }),
        )
    }

    /// `index.add-folder` answered: a change recorded is followed as any library change of this
    /// desktop's (its label in the status bar, the indexed folders and the view read again), and the
    /// folder's listing is followed until it ends; a refusal says why.
    fn folder_added(&mut self, params: Value, result: Result<Value, CallError>) -> Task<Message> {
        self.select.library = Some(json!({
            "method": LibraryGesture::AddFolder.method(),
            "params": params.clone(),
            "answer": result.as_ref().ok(),
            "error": result.as_ref().err().map(|error| json!({
                "code": error.code,
                "message": error.message,
                "data": error.data,
            })),
        }));
        let answer = match result {
            Ok(answer) => answer,
            Err(error) => {
                self.select.adding = None;
                self.library_refused(LibraryGesture::AddFolder, &error);
                return Task::none();
            }
        };
        let job = answer["job_id"].as_str().map(str::to_owned);
        let added = match parse::<IndexFolderAnswer>(answer) {
            Ok(added) => added,
            Err(error) => {
                self.select.adding = None;
                self.status.text = format!("Could not add the folder: {error}");
                return Task::none();
            }
        };
        match job {
            Some(job) => {
                self.select.adding = Some(Adding {
                    request: params,
                    job: Some(job),
                });
                self.select.state.adding = Some(added.folder.folder.path.clone());
            }
            None => self.select.adding = None,
        }
        let answered = self.library_answered(LibraryGesture::AddFolder, &added.change);
        Task::batch([answered, self.read_disks()])
    }

    /// The added folder's authoritative listing completion: the indexed folders are read again, and a listing that did not complete says so.
    fn add_listed(&mut self, job: &str, result: Result<Value, String>) -> Task<Message> {
        let Some(_) = self
            .select
            .adding
            .as_ref()
            .filter(|adding| adding.job.as_deref() == Some(job))
        else {
            return Task::none();
        };
        let name = self
            .select
            .state
            .adding
            .as_deref()
            .map(|path| model::shown_path(path, self.select.state.home.as_deref()))
            .unwrap_or_else(|| "the folder".to_owned());
        match &result {
            Ok(record) if matches!(record["status"].as_str(), Some("queued" | "running")) => {
                return Task::none();
            }
            Ok(record) if record["status"] == "ready" => {}
            Ok(record) if record["status"] == "cancelled" => {
                self.status.text =
                    format!("Cancelled listing {name}: it is listed again when it changes");
            }
            Ok(record) => {
                let reason = record["error"]["message"]
                    .as_str()
                    .unwrap_or("the listing failed");
                self.status.text = format!("Could not list {name}: {reason}");
            }
            Err(error) => self.status.text = format!("Could not list {name}: {error}"),
        }
        self.select.adding = None;
        self.select.state.adding = None;
        self.read_disks()
    }

    /// Long-running work saw a listing of the index lane's begin or end — a card listed as it is
    /// mounted, an indexed folder listed again, a card or folder read for this desktop — so the
    /// cards, the volumes and the indexed folders are read again while Select is shown: a card
    /// connected meanwhile is offered by its notice, and each folder says what its listing found.
    pub(crate) fn select_listings_changed(&mut self) -> Task<Message> {
        if !self.select_shown() {
            return Task::none();
        }
        self.read_disks()
    }

    /// The event sync read an event of the index lane's own (`index-watch`): a camera or phone
    /// connected, locked, unlocked or gone, or a volume mounted or taken out. While the desktop
    /// asks for devices and Select is shown, the cards and devices are read again, so a device's
    /// row comes and goes and a locked phone says so; nothing polls, and with the flag off this
    /// reads nothing it did not before.
    pub(crate) fn select_index_watched(&mut self) -> Task<Message> {
        if !self.select.devices || !self.select_shown() {
            return Task::none();
        }
        self.read_disks()
    }

    /// A right-click on a grid cell. The cell is selected alone unless it is selected already; over
    /// the catalog the photographs' menu opens at the pointer, and over files the merge menu does
    /// for a selection of frames or a merge's result.
    fn context_menu(&mut self, context: GridContext) -> Task<Message> {
        self.select.state.menu = None;
        self.select.state.merge.menu = None;
        if !self.selection().selected(context.item, context.span) {
            self.select.anchor = Some(context.item);
            if !self.select_now(SelectGesture::Only {
                item: context.item,
                span: context.span,
            }) {
                return Task::none();
            }
        }
        if self.select.state.over_catalog() {
            self.open_photo_menu(context.at.x, context.at.y);
            return Task::none();
        }
        self.merge_menu(context.at.x, context.at.y)
    }

    // -- Picking and library undo ------------------------------------------------------------------

    /// `P` or the Info panel's Pick: `pick.set` of the selection, picking it or, when the desktop
    /// has read every selected row and each is picked, clearing it ([`model::pick_value`]).
    fn pick_selection(&mut self) -> Task<Message> {
        if self.select.state.summary.is_none() {
            return Task::none();
        }
        let selection = self.selection();
        // A photograph is already in the catalog: `P` picks nothing, not a merge's originals
        // either, and says so over the grid.
        let refused = model::pick_toast(&selection, &self.select.state.rows).or_else(|| {
            self.select
                .state
                .over_catalog()
                .then(|| model::catalog_toast(None, true, u64::from(selection.count.max(1))))
        });
        if let Some(toast) = refused {
            self.show_pick_toast(toast);
            return Task::none();
        }
        if selection.count == 0 {
            self.status.text = "Select a photo to pick".into();
            return Task::none();
        }
        let picked = model::pick_value(&selection, &self.select.state.rows);
        let params = model::pick_params(&Targets::Selection, picked, &request());
        self.library_now(LibraryGesture::Pick { picked }, params)
    }

    /// Show `toast` over the grid in place of any other; [`subscription`] clears it once its time
    /// is up.
    fn show_pick_toast(&mut self, toast: model::PickToast) {
        let state = &mut self.select.state;
        state.pick_toasts += 1;
        state.pick_toast = Some((state.pick_toasts, toast));
    }

    /// A bracket header's Pick all: `pick.set` of its frames' files, as an agent names them.
    pub(crate) fn pick_all(&mut self, number: u32) -> Task<Message> {
        let state = &self.select.state;
        let Some(moment) = state.summary.as_ref().and_then(|summary| {
            let index = state.content.moment(number)?;
            summary.groups.moments.get(index as usize)
        }) else {
            return Task::none();
        };
        let Some(files) = model::frame_files(&state.rows, moment.start, moment.len) else {
            self.status.text = "Reading the frames\u{2026}".into();
            return Task::none();
        };
        let params = model::pick_params(&Targets::Files { file_ids: files }, true, &request());
        self.library_now(LibraryGesture::PickAll, params)
    }

    /// Pick the active frame alone, or clear it when it is picked, through [`Self::select_pick`].
    pub(crate) fn pick_active(&mut self) -> Task<Message> {
        let Some(active) = self.selection().active else {
            return Task::none();
        };
        // Whether it is picked now, from this revision's own row.
        let Some(row) = self.select.state.rows.read(active) else {
            self.status.text = "Reading the frame\u{2026}".into();
            return Task::none();
        };
        let picked = !row.picked;
        self.select_pick(&[active], picked)
    }

    /// Pick or clear the files at `positions` of the view: one journaled `pick.set` naming their
    /// files, as this desktop's actor — the request an agent sends, and the one the grid's Pick all
    /// sends. The loupe's `P` calls it with its active frame. It is answered in this
    /// update, like every library gesture here, and [`Self::loupe_picked`] hears the outcome at
    /// once, which is where the loupe moves on to the next moment after a burst's pick (the
    /// design's P7). The view is then evaluated again as
    /// after any pick. A position whose row is not read yet, or a developed photograph, refuses
    /// the whole pick with its reason and sends nothing.
    pub(crate) fn select_pick(&mut self, positions: &[u32], picked: bool) -> Task<Message> {
        let mut file_ids = Vec::with_capacity(positions.len());
        for &position in positions {
            let Some(row) = self.select.state.rows.row(position) else {
                self.status.text = "Reading the frame\u{2026}".into();
                self.loupe_picked(positions, picked, false);
                return Task::none();
            };
            let RowItem::File { file_id } = row.item else {
                let merge = row.stack.as_ref().map(|stack| stack.kind);
                self.loupe_picked(positions, picked, false);
                self.show_pick_toast(model::catalog_toast(merge, positions.len() == 1, 1));
                return Task::none();
            };
            file_ids.push(file_id);
        }
        if file_ids.is_empty() {
            return Task::none();
        }
        let params = model::pick_params(&Targets::Files { file_ids }, picked, &request());
        let task = self.library_now(LibraryGesture::Pick { picked }, params);
        let succeeded = self
            .select
            .library
            .as_ref()
            .is_some_and(|last| last["error"].is_null());
        self.loupe_picked(positions, picked, succeeded);
        task
    }

    /// Send one library change synchronously, in this update, as this desktop's actor, and follow
    /// what it recorded. The request and the owner's answer are kept for evidence.
    pub(crate) fn library_now(&mut self, gesture: LibraryGesture, params: Value) -> Task<Message> {
        let method = gesture.method();
        let result = library_call(&self.owner, self.client, method, params.clone());
        self.select.library = Some(json!({
            "method": method,
            "params": params,
            "answer": result.as_ref().ok(),
            "error": result.as_ref().err().map(|error| json!({
                "code": error.code,
                "message": error.message,
                "data": error.data,
            })),
        }));
        match result {
            Ok(answer) => self.library_answered(gesture, &answer),
            Err(error) => {
                self.library_refused(gesture, &error);
                Task::none()
            }
        }
    }

    /// A library change answered. Nothing changed: the status bar says so and nothing is read.
    /// Otherwise the view it made stale is evaluated again (keeping the scroll and the active item),
    /// the catalog's counts are read again, and the change's label is read for the
    /// status bar.
    pub(crate) fn library_answered(
        &mut self,
        gesture: LibraryGesture,
        answer: &LibraryAnswer,
    ) -> Task<Message> {
        let Some(sequence) = answer.change.map(|change| change.0) else {
            self.status.text = gesture.nothing().into();
            return Task::none();
        };
        self.select.change = Some((sequence, gesture));
        self.select.own_change = Some(sequence);
        self.select.label = Some(sequence);
        let (owner, client) = (self.owner.clone(), self.client);
        let mut tasks = vec![
            owner_task(
                move || label_now(&owner, client, sequence),
                move |result| Message::Select(SelectMessage::Labelled { sequence, result }),
            ),
            self.read_counts(),
            // The Develop folder's strip, which the change may have changed.
            self.develop_library_changed(sequence),
        ];
        // The indexed folders, which adding or removing one, or undoing or redoing that, changes.
        if matches!(
            gesture,
            LibraryGesture::AddFolder
                | LibraryGesture::RemoveFolder
                | LibraryGesture::Undo
                | LibraryGesture::Redo
        ) {
            tasks.push(self.read_disks());
        }
        if let Some(query) = self
            .select
            .state
            .summary
            .as_ref()
            .map(|summary| summary.query.clone())
        {
            tasks.push(self.evaluate(query));
            self.select.reread = Reread::Own;
        }
        Task::batch(tasks)
    }

    /// A library change refused: the status bar says why, naming the first item a refused undo or
    /// redo found changed since. A pick refused because the view went stale reads it again, so the
    /// next `P` acts on what is shown.
    pub(crate) fn library_refused(&mut self, gesture: LibraryGesture, error: &CallError) {
        let conflict = error.code == "conflict";
        self.status.text = conflict
            .then(|| {
                model::refusal_text(gesture, error.data.as_ref(), |merge_id| {
                    self.select.state.rows.stack_kind(merge_id)
                })
            })
            .flatten()
            .unwrap_or_else(|| format!("{}: {}", gesture.refused(), error.message));
        if conflict
            && matches!(
                gesture,
                LibraryGesture::Pick { .. } | LibraryGesture::PickAll
            )
        {
            self.select.check.offer(());
        }
    }

    /// The label of a change this desktop made, read from the journal: the status bar says it with
    /// the key that takes it back, while it is still the newest.
    fn labelled(&mut self, sequence: u64, result: Result<Option<LibraryChange>, String>) {
        if self.select.label == Some(sequence) {
            self.select.label = None;
        }
        let Some((newest, gesture)) = self.select.change else {
            return;
        };
        if newest != sequence {
            return;
        }
        self.status.text = match result {
            Ok(Some(change)) => model::change_text(&change),
            _ => gesture.done().into(),
        };
    }

    /// Read the next block of rows near the screen, while Select is shown.
    fn request_rows(&mut self) -> Task<Message> {
        if !self.select_shown() || self.select.state.summary.is_none() {
            return Task::none();
        }
        let wanted = self.wanted_items();
        let Some(request) = self.select.state.rows.next_request(wanted) else {
            return Task::none();
        };
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || rows_now(&owner, client, &request),
            move |result| {
                Message::Select(SelectMessage::Rows {
                    revision: request.revision,
                    from: request.from,
                    result,
                })
            },
        )
    }

    /// Start the staleness check a wake asked for, while Select is shown.
    /// Take in the cells the grid shows, and read and decode the previews they lack, while Select
    /// shows a view.
    fn want_previews(&mut self) -> Task<Message> {
        if !self.select_shown() || self.select.state.summary.is_none() {
            return Task::none();
        }
        let window = GridWindow {
            layout: &self.select.layout,
            rows: &self.select.state.rows,
            scroll: self.select.scroll,
            height: self.select.viewport.height,
            scale_factor: self.view_state.scale_factor,
        };
        let grid = self
            .select
            .previews
            .want(&self.owner, self.client, window)
            .map(previews_message);
        let selection = self.selection();
        let rows = &self.select.state.rows;
        let focused = (self.select.state.info_panel && selection.count == 1)
            .then(|| rows.row(selection.focus()?))
            .flatten()
            .and_then(|row| Some((Item::of(&row.item)?, row.preview)));
        let revision = rows.revision();
        let focused = self
            .select
            .focused
            .want_focused(
                &self.owner,
                self.client,
                revision,
                focused,
                self.view_state.scale_factor,
            )
            .map(focused_message);
        Task::batch([grid, focused])
    }

    fn start_check(&mut self) -> Task<Message> {
        if !self.select_shown() || self.select.check.start().is_none() {
            return Task::none();
        }
        let (owner, client) = (self.owner.clone(), self.client);
        owner_task(
            move || session_now(&owner, client).map(Box::new),
            |result| Message::Select(SelectMessage::Checked(result)),
        )
    }

    /// What the Select workspace shows, for correlated evidence: what it asked for and what the
    /// owner answered, what the grid laid out, the session's selection and what each region says.
    /// No path is recorded: a folder source is named by its kind.
    pub(crate) fn select_summary(&self) -> Value {
        let state = &self.select.state;
        let model = &self.workspace.select;
        let source = state.query.as_ref().map(|query| {
            let mut source = serde_json::to_value(&query.source).unwrap_or_default();
            if let Some(object) = source.as_object_mut() {
                object.remove("path");
            }
            source
        });
        let summary = state.summary.as_ref();
        let blocks = |kind: fn(&Block) -> bool| {
            state
                .content
                .blocks
                .iter()
                .filter(|block| kind(block))
                .count()
        };
        let info = match &model.info {
            model::InfoModel::Nothing => json!({"kind": "nothing"}),
            model::InfoModel::Reading => json!({"kind": "reading"}),
            model::InfoModel::One(item) => json!({
                "kind": "one",
                "name": item.name,
                "pick": item.pick.as_ref().map(|band| json!({
                    "picked": band.picked,
                    "note": band.note,
                })),
                "moment": item.moment,
                "metadata": item.metadata.iter().map(|(label, _)| label).collect::<Vec<_>>(),
                // Where the file is, as the Folder row says it: a camera's by its name and folder.
                "folder": item.metadata.iter().find(|(label, _)| label == "Folder").map(|(_, value)| value),
                "stack": item.stack.as_ref().map(|band| json!({
                    "merge_id": band.merge_id,
                    "title": band.title,
                    "detail": band.detail,
                    "note": band.note,
                    "leader": band.leader,
                    "expanded": band.expanded,
                })),
            }),
            model::InfoModel::Several { count, pick } => {
                json!({"kind": "several", "count": count, "pick": pick.as_ref().map(|band| {
                    json!({"label": band.label, "picked": band.picked})
                })})
            }
        };
        // The sources panel's cards, volumes and catalog counts, as drawn.
        let row = |row: &model::SourceRow| {
            json!({
                "name": row.name,
                "count": match &row.count {
                    model::Count::None => Value::Null,
                    model::Count::Total(total) => json!(total),
                    model::Count::Unavailable(count) => json!({"unavailable": count}),
                },
                "dot": row.dot.map(|dot| match dot {
                    model::Dot::Mounted => "mounted",
                    model::Dot::Offline => "offline",
                }),
                "indent": row.indent,
                "open": row.disclosure.as_ref().map(|(open, _)| open),
                "selected": row.selected,
                "secondary": row.secondary,
            })
        };
        let panel = &model.sources;
        let sources = json!({
            "cards": panel.cards.iter().map(row).collect::<Vec<_>>(),
            "on_disk": panel.on_disk.iter().map(row).collect::<Vec<_>>(),
            "indexed": panel.indexed.iter().map(row).collect::<Vec<_>>(),
            "catalog": panel.catalog.iter().map(row).collect::<Vec<_>>(),
        });
        // Each day's and moment's picks as the owner counted them, and as the grid's headings and
        // moment headers say them.
        let groups_picked = summary.map(|summary| {
            json!({
                "days": summary.groups.days.iter().map(|day| day.picked).collect::<Vec<_>>(),
                "moments": summary
                    .groups
                    .moments
                    .iter()
                    .enumerate()
                    .filter(|(_, moment)| moment.picked > 0)
                    .map(|(index, moment)| json!([index, moment.picked]))
                    .collect::<Vec<_>>(),
            })
        });
        let headers = json!({
            "days": state.content.blocks.iter().filter_map(|block| match block {
                Block::Day { detail, .. } => Some(detail),
                _ => None,
            }).collect::<Vec<_>>(),
            "moments": state.content.blocks.iter().filter_map(|block| match block {
                Block::Moment { index, picked: Some(picked), .. } => Some(json!([index, picked])),
                _ => None,
            }).collect::<Vec<_>>(),
            "pick_all": state.content.blocks.iter().filter_map(|block| match block {
                Block::Moment { index, actions, .. } => actions.iter().find_map(|action| match action {
                    model::MomentAction::PickAll(_) => Some(json!([index, action.label()])),
                    model::MomentAction::Merge(_) | model::MomentAction::Stack(_) => None,
                }),
                _ => None,
            }).collect::<Vec<_>>(),
            "actions": state.content.blocks.iter().filter_map(|block| match block {
                Block::Moment { index, actions, .. } if !actions.is_empty() => Some(json!([
                    index,
                    actions.iter().map(|action| action.label()).collect::<Vec<_>>(),
                ])),
                _ => None,
            }).collect::<Vec<_>>(),
            "stacks": state.content.blocks.iter().filter_map(|block| match block {
                Block::Stack { index, title, detail, frames, action, .. } => Some(json!([
                    index, title, detail, frames, action.label(),
                ])),
                _ => None,
            }).collect::<Vec<_>>(),
            "pending": state.content.blocks.iter().filter_map(|block| match block {
                Block::Pending { title, detail, action, failed, .. } => Some(json!({
                    "title": title, "detail": detail, "action": action, "failed": failed,
                })),
                _ => None,
            }).collect::<Vec<_>>(),
        });
        let facets = state.facets.as_ref().map(|facets| {
            facets
                .counts
                .iter()
                .map(|(facet, values)| (facet.as_str().to_owned(), json!(values.len())))
                .collect::<serde_json::Map<_, _>>()
        });
        json!({
            "shown": state.shown.as_str(),
            "source": source,
            "filter": state.query.as_ref().map(|query| &query.filter),
            "sort": state.query.as_ref().map(|query| query.sort),
            "grouping": state.query.as_ref().map(|query| query.grouping),
            "loading": state.loading,
            "reading_folder": self.select.reading.is_some(),
            "quiet": self.select_quiet(),
            "error": state.view_error,
            "revision": summary.map(|summary| summary.revision),
            "count": summary.map(|summary| summary.count),
            "picked": summary.map(|summary| summary.picked),
            "groups": summary.map(|summary| json!({
                "days": summary.groups.days.len(),
                "cameras": summary.groups.cameras.len(),
                "moments": summary.groups.moments.len(),
            })),
            "blocks": {
                "days": blocks(|block| matches!(block, Block::Day { .. })),
                "cameras": blocks(|block| matches!(block, Block::Camera { .. })),
                "moments": blocks(|block| matches!(block, Block::Moment { .. })),
                "singles": blocks(|block| matches!(block, Block::Singles(_))),
            },
            "labels": state.content.labels.len(),
            "facets": facets,
            "rows": state.rows.len(),
            "row_blocks": state.rows.blocks(),
            "cells": self.select.layout.cell_count(),
            "items": self.select.layout.item_count(),
            "content_height": self.select.layout.height(),
            "scroll": self.select.scroll,
            "viewport": [self.select.viewport.width, self.select.viewport.height],
            "selection": self.session.browse.selection,
            "stale": self.session.browse.stale,
            "session_revision": self.session.browse.revision,
            "collapsed": state.collapsed,
            "sources_panel": state.sources_panel,
            "on_disk_open": state.on_disk_open,
            "info_panel": state.info_panel,
            "cell_width": state.cell_width(),
            "previews": self.select.previews.summary(),
            "loupe": self.loupe_summary(),
            "title": {
                "name": model.title.name,
                "summary": model.title.summary,
                "picks": model.title.picks,
                "copy_all": model.title.copy_all.as_ref().map(|copy| match copy {
                    CopyAllModel::Offer { source, narrowed, .. } => json!({
                        "offer": match source {
                            Connected::Device(id) => json!(id),
                            Connected::Card(id) => json!(id),
                        },
                        "targets": narrowed.as_ref().map(|narrowed| &narrowed.targets),
                    }),
                    CopyAllModel::Running { label, job, .. } => json!({"running": label, "job": job}),
                }),
            },
            "status_line": model.status.line,
            "note": model.note,
            "info": info,
            "source_rows": sources,
            "groups_picked": groups_picked,
            "headers": headers,
            "library": self.select.library,
            "adding": self.select.adding.as_ref().map(|adding| json!({"request": adding.request, "job": adding.job})),
            "forget": model.forget.as_ref().map(|sheet| json!({
                "title": sheet.title,
                "confirm": sheet.confirm,
            })),
            "card_notice": model.card_notice.as_ref().map(|notice| json!({
                "title": notice.title,
                "body": notice.body,
                "browse": notice.browse.is_some(),
            })),
            "copied": model.copied.as_ref().map(|notice| json!({
                "title": notice.title,
                "body": notice.body,
                "error": notice.error,
            })),
            // Whether the desktop asks for devices, and `device.list` as it last answered.
            "devices": json!({
                "asked": self.select.devices,
                "listed": self.select.state.devices,
            }),
            "pick_toast": model.pick_toast.as_ref().map(|toast| json!({
                "title": toast.title,
                "body": toast.body,
            })),
            "catalog": self.catalog_summary(),
            "merge": self.merge_summary(),
            "stacks": self.stacks_summary(),
        })
    }

    /// The rows the desktop holds that are in an HDR stack, as their cells draw them: the item,
    /// its role and place in the stack, whether its cell says it is in the catalog, the leader's
    /// badge words, an original's EV offset and note. At most the first [`STACK_ROWS`]
    /// positions are looked at.
    fn stacks_summary(&self) -> Value {
        let state = &self.select.state;
        let count = state.summary.as_ref().map_or(0, |summary| summary.count);
        let rows: Vec<Value> = (0..count.min(STACK_ROWS))
            .filter_map(|position| state.rows.row(position))
            .filter_map(|row| {
                let stack = row.stack.as_ref()?;
                let cell =
                    crate::state::select_merge::stack_cell(Some(stack), row.reason.as_deref());
                Some(json!({
                    "position": row.position,
                    "item": row.item,
                    "file_name": row.file_name,
                    "picked": row.picked,
                    "in_catalog": !state.over_catalog() && model::cell_facts(row).in_catalog,
                    "merge_id": stack.merge_id,
                    "role": stack.role,
                    "kind": stack.kind,
                    "size": stack.size,
                    "collapsed": stack.collapsed,
                    "expansion": stack.expansion,
                    "ordinal": stack.ordinal,
                    "offset_ev": stack.offset_ev,
                    "badge": cell.badge.map(|(long, short, open)| json!([long, short, open])),
                    "footer": cell.footer,
                    "note": cell.note,
                }))
            })
            .collect();
        json!(rows)
    }
}

/// How many of a view's first positions a frame's stack record looks at.
const STACK_ROWS: u32 = 512;

/// After every message: read the rows near the screen — with the loupe open, the grid under it
/// following its active frame first — and start a staleness check a wake asked for. An evidence
/// run also hears when nothing Select asked for is in flight any more.
pub(super) fn after_message(editor: &mut Editor, _: &Before) -> Task<Message> {
    let waiting = editor.waiting_source();
    if editor.select.state.reading != waiting {
        editor.select.state.reading = waiting;
    }
    editor.loupe_follow();
    let rows = editor.request_rows();
    let previews = editor.want_previews();
    let check = editor.start_check();
    let inspect = editor.inspect_panorama();
    if editor.evidence.is_some() && editor.select_shown() {
        // A step is captured once the menu's plans and the Info band's merge read have answered
        // too, so its frame draws them.
        if editor.select_quiet() && editor.merge_reads_quiet() {
            editor.outcome(Outcome::SelectSettled);
        }
        editor.outcome(Outcome::MergeShown);
    }
    Task::batch([rows, previews, check, inspect])
}

fn focused_message(message: SelectPreviewMessage) -> Message {
    Message::Select(SelectMessage::Focused(message))
}

fn previews_message(message: SelectPreviewMessage) -> Message {
    Message::Select(SelectMessage::Previews(message))
}

/// The grid's decoded previews' signal, while Select is shown; a signal posted meanwhile waits for
/// it. Authoritative job readers retain catalog completion interests independently of this
/// presentation subscription. While a pick toast is shown, its timeout, keyed by its number, so a
/// newer toast starts its own full time rather than inheriting the older one's.
pub(super) fn subscription(editor: &Editor) -> iced::Subscription<Message> {
    if !editor.select_shown() {
        return iced::Subscription::none();
    }
    let previews = crate::app::select_previews::subscription().map(previews_message);
    let Some((number, _)) = &editor.select.state.pick_toast else {
        return previews;
    };
    let toast = iced::time::every(model::PICK_TOAST_DURATION)
        .with(*number)
        .map(|(number, _)| Message::Select(SelectMessage::PickToastExpired(number)));
    iced::Subscription::batch([previews, toast])
}

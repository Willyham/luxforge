//! The Select workspace.
use crate::app::select::Disks;
use crate::state::select::{QueryChange, ReadSource, SelectMenu, SelectPanel, Shown};
use luxforge_core::{
    ClientSession,
    catalog_types::{
        CatalogCounts, DiskFolders, Facets, LibraryChange, ViewRows, ViewSource, ViewSummary,
    },
};
use luxforge_ui::{GridContext, GridPress};
use serde_json::Value;
use std::path::PathBuf;

/// An arrow key's direction in the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Left,
    Right,
    Up,
    Down,
}

/// Browsing files and the catalog in the Select workspace, and the owner's answers. Handled in
/// `app/select.rs`. Every gesture that changes the view sends the whole query to `browse.view`; every
/// selection gesture sends `browse.select`.
#[derive(Clone, Debug)]
pub(crate) enum SelectMessage {
    /// Show a workspace: the title bar's switch, `G` or `D`.
    Switch(Shown),
    /// View a source: a card, the folder browsed on disk or a catalog view.
    Source(ViewSource),
    /// Browse a folder…: the native folder dialog, and what it chose.
    BrowseFolder,
    FolderPicked(Option<PathBuf>),
    /// A card, or a folder On disk: read it, then view it.
    Read(ReadSource),
    /// `index.refresh` of the source being read answered with its job, or refused.
    Reading(Result<String, String>),
    /// An authoritative terminal notification, tagged so an old reader cannot adopt into a
    /// subsequently chosen folder.
    ReadWatched {
        job: String,
        result: Result<serde_json::Value, String>,
    },
    /// A volume's or a folder's chevron On disk: open it, reading its subfolders, or close it.
    Toggle(PathBuf),
    /// On disk's chevron: collapse it to its heading, or open it again.
    ToggleOnDisk,
    /// `disk.folders` answered for a volume or folder opened On disk.
    Listed {
        path: PathBuf,
        result: Result<DiskFolders, String>,
    },
    /// `card.list`, `volume.list`, `index.folders` and, while the desktop asks for devices,
    /// `device.list` answered, read each time Select is shown, after a change of the indexed
    /// folders, when a listing begins or ends, and when the owner wakes the desktop for a device
    /// connected, locked, unlocked or gone.
    Disks(Result<Box<Disks>, String>),
    /// Add a folder…: the title bar's button, `Cmd+O` or On disk's `+` — the native folder dialog.
    AddFolder,
    /// The folder the dialog chose, or none when it was dismissed: `index.add-folder` of it.
    AddFolderPicked(Option<PathBuf>),
    /// `index.add-folder` answered: the parameters sent, and the answer or the refusal.
    FolderAdded {
        params: serde_json::Value,
        result: Result<serde_json::Value, crate::app::tasks::CallError>,
    },
    /// The authoritative `job.wait` reader observed the added folder's listing completion.
    AddListed {
        job: String,
        result: Result<serde_json::Value, String>,
    },
    /// A file or folder dropped on the window: in Select a folder is added to the indexed folders;
    /// in Develop a file opens.
    Dropped(PathBuf),
    /// An indexed folder's menu (a right-click on its row) opened, or the one open closed.
    IndexedMenu(Option<PathBuf>),
    /// Remove from indexed folders…'s confirmation asked for a folder, or put away.
    AskForget(Option<PathBuf>),
    /// The confirmation's Remove: `index.remove-folder` of the folder it names.
    Forget,
    /// Copy all to folder…, or Copy N selected to folder…, of a connected device or a card: the
    /// native folder dialog.
    CopyAll {
        source: crate::state::select::Connected,
        name: String,
        narrowed: Option<crate::state::select_copy_all::Narrowed>,
    },
    /// The folder the dialog chose, or none when it was dismissed: `device.sync` or `card.sync` into it.
    CopyAllPicked {
        source: crate::state::select::Connected,
        name: String,
        narrowed: Option<crate::state::select_copy_all::Narrowed>,
        folder: Option<PathBuf>,
    },
    /// `device.sync` or `card.sync` answered with its job, or refused.
    CopyAllStarted {
        source: crate::state::select::Connected,
        result: Result<String, String>,
    },
    /// The copy's job ended: its `job.wait` record.
    CopyAllEnded {
        job: String,
        result: Result<Value, String>,
    },
    /// What a copy came to, put away.
    DismissCopied,
    /// The notice of a connected card put away without browsing it.
    DismissCard,
    /// A pick toast's time is up: it goes, unless a newer one, by its number, has replaced it.
    PickToastExpired(u64),
    /// A secondary press (a right-click) on a grid cell: over the catalog, the photographs' menu.
    Context(GridContext),
    /// `catalog.info` answered with the counts behind the Catalog sources.
    Counted(Result<CatalogCounts, String>),
    /// `P`, or the Info panel's Pick: pick or clear the selection.
    Pick,
    /// A bracket header's Pick all, by the grid's moment number.
    PickAll(u32),
    /// An HDR merge's gesture or answer (`app/select_merge.rs`).
    Merge(super::select_merge::MergeMessage),
    /// `Cmd+Z` and `Shift+Cmd+Z`, or the title bar's Undo and Redo: library undo and redo.
    Undo,
    Redo,
    /// `library.journal` answered with the change `sequence` a library gesture recorded, whose
    /// label the status bar says.
    Labelled {
        sequence: u64,
        result: Result<Option<LibraryChange>, String>,
    },
    /// One change of the filter bar, the Group chip or the sort.
    Change(QueryChange),
    /// Open a chip's or the sort's menu, or close the one open.
    Menu(Option<SelectMenu>),
    /// `browse.view` and the session after it answered, for the evaluation numbered `serial`.
    Viewed {
        serial: u64,
        result: Result<Box<(ViewSummary, ClientSession)>, String>,
    },
    /// `browse.facets` answered, for the evaluation numbered `serial`.
    Faceted {
        serial: u64,
        result: Result<Facets, String>,
    },
    /// `browse.rows` answered one block of the view at `revision`.
    Rows {
        revision: u64,
        from: u32,
        result: Result<ViewRows, String>,
    },
    /// The grid's scroll offset, its size and a press on a cell.
    Scrolled(f32),
    Viewport(iced::Size),
    Press(GridPress),
    /// An arrow key: move the active item, and with Shift extend the selection to it.
    Move {
        step: Step,
        extend: bool,
    },
    /// Cmd+A and Cmd+D.
    SelectAll,
    SelectNone,
    /// `S`: collapse or expand the active burst.
    Collapse,
    /// The size slider.
    CellWidth(f32),
    /// A title bar toggle, or `Tab` for both.
    TogglePanel(SelectPanel),
    TogglePanels,
    /// The session read after the owner woke the desktop, which says whether the view went stale.
    Checked(Result<Box<ClientSession>, String>),
    /// The grid's decoded previews: a batch of `preview.read` answers, or their signal.
    Previews(crate::app::select_previews::SelectPreviewMessage),
    /// The Info panel's own preview was answered.
    Focused(crate::app::select_previews::SelectPreviewMessage),
    /// The loupe, entered from the grid.
    Loupe(crate::app::message::loupe::LoupeMessage),
    /// Missing originals, shown in place of the grid, and Develop's Locate original….
    Missing(crate::app::message::select_missing::MissingMessage),
    /// The catalog: its folders and collections, filter bar, Metadata browser and Info panel.
    Catalog(crate::app::message::select_catalog::CatalogMessage),
}

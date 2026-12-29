//! Per-client view state: zoom and pan, the panels, menus, modes and the window.
use crate::state::{MenuTarget, palette::Panel};
use luxforge_core::{AssetId, ClientSession};
use serde_json::{Map, Value};

/// Per-client view state: zoom and pan, the side panels, thirds, the canvas mode, the developer
/// gallery, menus, focus and the window's own facts. Handled in `app/view_state.rs`.
#[derive(Clone, Debug)]
pub(crate) enum ViewMessage {
    /// The zoom field's text.
    Zoom(String),
    Fit,
    HundredPercent,
    /// A zoom stop under the percentage segment was chosen: this percentage.
    ZoomTo(f32),
    /// Step to the next zoom stop in (`1`) or out (`-1`) from the zoom on screen, showing the
    /// stops for a moment: Command-plus and Command-minus, or an arrow key while they show.
    ZoomStep(i32),
    ApplyZoom,
    /// The title bar's percentage segment was pressed: it opens as the zoom field, holding the
    /// effective percentage, with the focus in it.
    EditZoom,
    /// A native magnification increment at a window-local position in logical pixels.
    Pinch(luxforge_input::Pinch),
    /// A wheel over the canvas with the zoom modifier held: the same increment, its position
    /// already in the layout's logical pixels.
    WheelZoom(luxforge_input::Pinch),
    /// A double-click on the photograph at a window-local position in logical pixels: 100% there
    /// from Fit, and back to Fit from any percentage.
    ZoomToggle(iced::Point),
    /// A drag over the photograph asked for this many logical pixels of scroll.
    PanBy(iced::Vector),
    /// Space went down or came up in a mode whose canvas takes the presses: while it is held a
    /// drag pans.
    PanHold(bool),
    /// Drain coalesced native input; its wake carries no growing event queue.
    #[cfg(target_os = "macos")]
    PinchPending,
    /// The native input monitor was installed on the window's main thread.
    #[cfg(target_os = "macos")]
    PinchInstalled(Result<(), String>),
    /// The title bar's empty area was pressed where the app's bar is the window's title bar: the
    /// window follows the pointer while the button is held.
    DragWindow,
    /// A view change returned the owner's session.
    SessionUpdated(Result<ClientSession, String>),
    /// The photo surface scrolled to this absolute offset.
    Panned(f32, f32),
    /// A pan round trip completed.
    PanSynced(Result<ClientSession, String>),
    /// The left button went down on the high-zoom minimap at this point of its image area, in
    /// logical pixels: centre the view there, or grab the viewport's rectangle.
    MinimapPress(iced::Point),
    /// The pointer moved, the button still held since a minimap press, to this point of the image
    /// area — inside the card or not.
    MinimapDrag(iced::Point),
    /// The button held since a minimap press came up.
    MinimapRelease,
    /// A wheel over the minimap, as the scrollable's offset it would move by, in logical pixels.
    MinimapWheel(f32, f32),
    /// Show or hide one side panel; the owner holds the flag.
    TogglePanel(Panel),
    /// Show or hide the thirds overlay.
    ToggleThirds,
    /// Show or hide the image-information overlay through the owner's workspace preference.
    ToggleInformation,
    /// Show this photograph beside the one being edited, or none.
    Reference(Option<AssetId>),
    /// Keep the open photograph as the reference, or put the reference away.
    ToggleReference,
    /// Draw the next guides inside the crop frame, or the same ones another way round.
    CropGuides {
        turn: bool,
    },
    /// Enter the pointer mode or a module's canvas mode.
    SetMode(String),
    /// A workspace change returned the owner's session.
    WorkspaceUpdated(Result<ClientSession, String>),
    /// Browse a developer component page, or return to the editor with None.
    Gallery(Option<usize>),
    /// Reference gallery examples never operate the photograph.
    GalleryPreview,
    /// Open an inline menu on a version chip, the open crop draft, a mask row or another target
    /// the view names whole.
    OpenMenu(MenuTarget),
    /// Open a generated control's Copy as JSON request menu. The update builds its target
    /// ([`MenuTarget::control`]), which reads the method the request carries from the host's
    /// command table once rather than on every view.
    OpenControlMenu {
        action: String,
        parameter: Option<String>,
        preset: Option<Map<String, Value>>,
    },
    /// Close the open inline menu.
    CloseMenu,
    /// Move focus to the next generated field.
    FocusNext,
    /// Move focus to the previous generated field.
    FocusPrevious,
    /// Copy the status message to the clipboard.
    CopyStatus,
    /// The window's logical size, which decides how large a fitted photograph is drawn and so how
    /// fine a clipping overlay's cell grid can be.
    Resized(f32, f32),
    /// The window's display scale factor.
    ScaleFactor(f32),
    /// Whether the window fills the screen, asked after every resize.
    Fullscreen(bool),
    /// Where a window opened at its remembered frame is, checked against its display; `on_main`
    /// once it has been moved to the main display.
    Placed {
        report: Option<crate::window_frame::WindowReport>,
        on_main: bool,
    },
    /// Where the window is as it closes, for the frame the close stores.
    ClosingFrame(Option<crate::window_frame::WindowReport>),
}

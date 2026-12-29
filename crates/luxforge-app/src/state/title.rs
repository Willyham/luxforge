//! The title bar model: what is open, the view controls and the things that act on the whole photo.
use crate::{
    layout,
    state::{Inputs, MenuTarget, canvas::ZoomView, histogram},
};
use luxforge_core::{SourceKind, Zoom};

/// Which segment of the [Fit, 100%, percentage] view control is selected: a typed percentage
/// other than 100 selects the third, which shows it.
pub(crate) const SEGMENT_FIT: usize = 0;
pub(crate) const SEGMENT_HUNDRED: usize = 1;
pub(crate) const SEGMENT_PERCENT: usize = 2;

/// The zoom stops that drop under the percentage segment, in percent: a quick way to the common
/// magnifications, each one press away.
pub(crate) const ZOOM_STOPS: [f32; 9] = [
    50.0, 100.0, 150.0, 200.0, 300.0, 400.0, 600.0, 800.0, 1200.0,
];

/// Open's tooltip, with the shortcut the keymap gives it on this platform.
pub(crate) const OPEN_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Open (\u{2318}O)"
} else {
    "Open (Ctrl+O)"
};

/// Export's tooltip, with the shortcut the keymap gives its first item on this platform.
pub(crate) const EXPORT_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Export (\u{2318}E)"
} else {
    "Export (Ctrl+E)"
};

/// The shortcuts the Export menu names: Export… and Export again.
pub(crate) const EXPORT_SHORTCUTS: (&str, &str) = if cfg!(target_os = "macos") {
    ("\u{2318}E", "\u{21e7}\u{2318}E")
} else {
    ("Ctrl+E", "Ctrl+Shift+E")
};

/// The Export menu while it is open: Export…, Export again as the last export's preset (disabled
/// until something has been exported) and one row per preset, by id, name and settings. The
/// palette offers the same entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExportMenuModel {
    /// `Export again as Web`, or none until something has been exported.
    pub(crate) again: Option<String>,
    pub(crate) presets: Vec<(String, String, String)>,
}

/// What Export again is called: as the preset the last export was, unchanged, or as the last
/// export's own settings.
pub(crate) fn export_again_label(
    last: Option<&luxforge_core::preferences::ExportLast>,
    presets: &[luxforge_core::ExportPreset],
) -> Option<String> {
    let last = last?;
    let preset = last
        .preset_id
        .as_deref()
        .and_then(|id| presets.iter().find(|preset| preset.preset_id == id));
    Some(match preset {
        Some(preset) => format!("Export again as {}", preset.name),
        None => "Export again with the last settings".to_owned(),
    })
}

/// The Export menu's entries for these presets and this last export.
pub(crate) fn export_menu(
    last: Option<&luxforge_core::preferences::ExportLast>,
    presets: &[luxforge_core::ExportPreset],
) -> ExportMenuModel {
    ExportMenuModel {
        again: export_again_label(last, presets),
        presets: presets
            .iter()
            .map(|preset| {
                (
                    preset.preset_id.clone(),
                    preset.name.clone(),
                    crate::state::export_sheet::card_detail(&preset.settings),
                )
            })
            .collect(),
    }
}

/// Settings' tooltip, with the shortcut the keymap gives it on this platform.
pub(crate) const SETTINGS_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Settings (\u{2318},)"
} else {
    "Settings (Ctrl+,)"
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TitleBarModel {
    pub(crate) developer: bool,
    pub(crate) can_open_gallery: bool,
    pub(crate) file_name: Option<String>,
    /// The displayed photograph's dimensions and the source format the core reports:
    /// `3389 × 4236 · JPEG`.
    pub(crate) identity: Option<String>,
    /// The zoom field's text as typed.
    pub(crate) zoom_text: String,
    /// The zoom field is open for typing in place of the percentage segment.
    pub(crate) zoom_editing: bool,
    /// What the percentage segment reads: the effective percentage of the zoom on screen, `18%`
    /// at Fit, or `%` before a photograph gives Fit a size.
    pub(crate) zoom_percent: String,
    /// Which of [Fit, 100%, percentage] the session's zoom selects.
    pub(crate) zoom_segment: usize,
    /// Where the zoom on screen sits among [`ZOOM_STOPS`], as a fractional stop index: `None`
    /// outside them, or before a photograph gives Fit a size.
    pub(crate) zoom_stop_position: Option<f32>,
    /// The stop the session's percentage zoom is exactly; never one at Fit.
    pub(crate) zoom_stop: Option<usize>,
    /// The zoom on screen as a percentage, which a zoom step moves on from.
    pub(crate) zoom_effective: Option<f32>,
    /// Changes with each zoom step, showing the zoom stops for a moment.
    pub(crate) zoom_reveal: u64,
    /// A photograph is open, so the view controls act on something.
    pub(crate) can_view: bool,
    pub(crate) can_toggle_panels: bool,
    pub(crate) can_open: bool,
    /// The Export button is enabled.
    pub(crate) can_export: bool,
    /// The Export button's menu is open under it.
    pub(crate) export_menu_open: bool,
    /// The Export menu's entries, while it is open.
    pub(crate) export_menu: Option<ExportMenuModel>,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    pub(crate) state_panel_open: bool,
    pub(crate) tools_panel_open: bool,
    /// The Settings sheet is open, so its button reads as selected.
    pub(crate) settings_open: bool,
    /// Compare is holding the Original entry's preview.
    pub(crate) compare_held: bool,
    /// Both clipping overlays are on, so the bar's Clipping toggle reads as selected. `J` and this
    /// button drive the pair together; the two triangles drive them one at a time.
    pub(crate) clipping_on: bool,
    /// The thirds overlay is on, so the bar's Thirds toggle reads as selected.
    pub(crate) thirds_on: bool,
    /// The Information readout is on, so the bar's Information toggle reads as selected.
    pub(crate) information_on: bool,
    /// The window fills the screen, so the bar starts at its ordinary inset: macOS hides the
    /// traffic lights there.
    pub(crate) fullscreen: bool,
}

/// A percentage as the view control and the status bar print it: whole above 10%, where a tenth
/// is noise, and to one decimal below, where it is not.
pub(crate) fn percent_text(value: f32) -> String {
    if value >= 10.0 {
        format!("{}%", value.round() as i64)
    } else {
        let tenths = (value * 10.0).round() / 10.0;
        format!("{tenths}%")
    }
}

/// Where `percent` sits among `stops` as a fractional stop index: whole on a stop, and between two
/// stops as far along as its ratio to the lower one is of theirs, since the stops grow
/// geometrically rather than evenly. `None` outside the stops.
pub(crate) fn stop_position(stops: &[f32], percent: f32) -> Option<f32> {
    let index = stops.iter().position(|stop| percent <= *stop)?;
    if index == 0 {
        return (percent == stops[0]).then_some(0.0);
    }
    let (low, high) = (stops[index - 1], stops[index]);
    Some((index - 1) as f32 + (percent / low).ln() / (high / low).ln())
}

/// The stop a zoom step from `percent` goes to: the next stop above it for a positive `step`, the
/// next below for a negative one, and `None` past the last stop that way. A percentage within a
/// tenth of a percent of a stop counts as on it, so Fit landing a hair under 100% steps on to 150%.
pub(crate) fn step_stop(stops: &[f32], percent: f32, step: i32) -> Option<f32> {
    const NEAR: f32 = 1.001;
    if step > 0 {
        stops.iter().copied().find(|stop| *stop > percent * NEAR)
    } else {
        stops
            .iter()
            .rev()
            .copied()
            .find(|stop| *stop < percent / NEAR)
    }
}

/// How many physical pixels one source pixel of the displayed photograph covers, as a percentage:
/// what Fit comes to for this window, these panels and this display, or the percentage itself.
/// `None` before a photograph gives Fit a size.
pub(crate) fn effective_percent(inputs: &Inputs<'_>) -> Option<f32> {
    match inputs.session.preview.view.zoom {
        Zoom::Percent { value } => Some(value),
        Zoom::Fit => {
            let source = inputs.dimensions?;
            let workspace = &inputs.session.workspace;
            let surface = layout::photo_surface(
                inputs.view_state.window,
                workspace.state_panel,
                workspace.tools_panel,
                inputs.develop.strip_shown(),
            );
            let (width, _) = histogram::displayed_size(
                ZoomView::Fit,
                source,
                surface,
                inputs.view_state.scale_factor,
                if inputs.drafting {
                    layout::CROP_INSET
                } else {
                    layout::FIT_INSET
                },
            )?;
            Some(width / source.0 as f32 * 100.0)
        }
    }
}

/// The dimensions and the source's format, as far as the core reports them. The core names the
/// format of the source it decoded and no colour space, so none is shown.
fn identity(inputs: &Inputs<'_>) -> Option<String> {
    // A cached preview drawn while a photograph of the filmstrip prepares is the preview's
    // size, not the photograph's: nothing is said until its render is on screen.
    if inputs.develop.preview.is_some() {
        return None;
    }
    let (width, height) = inputs.dimensions?;
    let mut identity = format!("{width} \u{d7} {height}");
    if let Some(state) = inputs.document.state.as_ref() {
        identity.push_str(match state.asset.source {
            SourceKind::Jpeg => picture_format(&state.asset.locator),
            SourceKind::Raw { .. } => " \u{b7} RAW",
            SourceKind::Derived { .. } => " \u{b7} Derived",
        });
    }
    Some(identity)
}

/// What a byte source is, which its core kind does not tell apart: by its file's extension.
fn picture_format(path: &std::path::Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => " \u{b7} PNG",
        "tif" | "tiff" => " \u{b7} TIFF",
        _ => " \u{b7} JPEG",
    }
}

/// The name the title bar gives the open photograph: its original's file name, or, for a derived
/// photograph (an HDR merge's result), which has no original, the name the catalog gives it as the
/// filmstrip lists it ("DSC_0001 HDR"), never its source's internal locator.
pub(crate) fn document_name(
    asset: &luxforge_core::AssetRecord,
    strip: Option<&super::develop::Filmstrip>,
) -> Option<String> {
    if matches!(asset.source, SourceKind::Derived { .. })
        && let Some(photo) = strip.and_then(|strip| {
            strip
                .photos
                .iter()
                .find(|photo| photo.asset_id == asset.id && !photo.name.is_empty())
        })
    {
        return Some(photo.name.clone());
    }
    asset
        .locator
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

pub(crate) fn derive(inputs: &Inputs<'_>) -> TitleBarModel {
    let editable = inputs.edit_refusal.is_none();
    let interacting = !inputs.mask_tool_owns_controls();
    // An open draft refuses Undo and Redo, so neither is offered while it is.
    let navigable = editable && inputs.history_refusal.is_none();
    let zoom = &inputs.session.preview.view.zoom;
    let effective = effective_percent(inputs);
    TitleBarModel {
        developer: inputs.developer,
        // The gallery's one refusal already waits for a request in flight.
        can_open_gallery: inputs.developer
            && inputs.gallery_refusal.is_none()
            && !inputs.compare_held,
        // While a photograph of the filmstrip is being switched to, its name.
        file_name: inputs
            .document
            .state
            .as_ref()
            .and_then(|state| document_name(&state.asset, inputs.develop.strip.as_ref()))
            .or_else(|| inputs.develop.switching.clone()),
        identity: identity(inputs),
        zoom_text: inputs.view_state.zoom.clone(),
        zoom_editing: inputs.view_state.zoom_editing && interacting,
        zoom_percent: effective
            .map(percent_text)
            .unwrap_or_else(|| "%".to_owned()),
        zoom_segment: match zoom {
            Zoom::Fit => SEGMENT_FIT,
            Zoom::Percent { value } if *value == 100.0 => SEGMENT_HUNDRED,
            Zoom::Percent { .. } => SEGMENT_PERCENT,
        },
        zoom_stop_position: effective.and_then(|percent| stop_position(&ZOOM_STOPS, percent)),
        zoom_stop: match zoom {
            Zoom::Fit => None,
            Zoom::Percent { value } => ZOOM_STOPS.iter().position(|stop| stop == value),
        },
        zoom_effective: effective,
        zoom_reveal: inputs.view_state.zoom_reveal,
        can_view: inputs.document.state.is_some() && interacting,
        can_toggle_panels: interacting,
        can_open: inputs.can_open,
        can_export: inputs.can_export,
        export_menu_open: inputs.can_export
            && matches!(inputs.view_state.menu.as_ref(), Some(MenuTarget::Export)),
        export_menu: (inputs.can_export
            && matches!(inputs.view_state.menu.as_ref(), Some(MenuTarget::Export)))
        .then(|| {
            export_menu(
                inputs.export_last,
                inputs.export_presets.unwrap_or_default(),
            )
        }),
        // The core answers an undo with no parent entry, or a redo with nothing undone, as a no-op,
        // so neither is offered then.
        can_undo: navigable
            && inputs
                .document
                .state
                .as_ref()
                .is_some_and(|state| state.current_entry.undo_parent.is_some()),
        can_redo: navigable
            && inputs
                .document
                .state
                .as_ref()
                .is_some_and(|state| !state.redo.is_empty()),
        state_panel_open: inputs.session.workspace.state_panel,
        tools_panel_open: inputs.session.workspace.tools_panel,
        settings_open: inputs.settings.open.is_some(),
        compare_held: inputs.compare_held,
        clipping_on: inputs.session.workspace.clip_shadows
            && inputs.session.workspace.clip_highlights,
        thirds_on: inputs.session.workspace.thirds,
        information_on: inputs.session.workspace.information,
        fullscreen: inputs.view_state.fullscreen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_percentage_is_whole_above_ten_and_to_a_tenth_below() {
        assert_eq!(percent_text(18.2), "18%");
        assert_eq!(percent_text(100.0), "100%");
        assert_eq!(percent_text(1600.0), "1600%");
        assert_eq!(percent_text(9.96), "10%");
        assert_eq!(percent_text(6.25), "6.3%");
        assert_eq!(percent_text(5.0), "5%");
    }

    /// A stop's own percentage is its index; one between two stops is as far along as its ratio
    /// to the lower is of theirs, so their geometric mean is halfway; one outside is nowhere.
    #[test]
    fn a_percentage_sits_among_the_zoom_stops_geometrically() {
        for (index, stop) in ZOOM_STOPS.iter().enumerate() {
            let position = stop_position(&ZOOM_STOPS, *stop).unwrap();
            assert!(
                (position - index as f32).abs() < 1e-5,
                "{stop}% at {position}"
            );
        }
        let between = stop_position(&ZOOM_STOPS, (200.0f32 * 300.0).sqrt()).unwrap();
        assert!((between - 3.5).abs() < 1e-5, "{between}");
        let fit = stop_position(&ZOOM_STOPS, 62.0).unwrap();
        assert!(fit > 0.0 && fit < 1.0, "{fit}");
        assert_eq!(stop_position(&ZOOM_STOPS, 18.0), None);
        assert_eq!(stop_position(&ZOOM_STOPS, 1600.0), None);
    }

    /// A step goes to the next stop each way, from a stop, from between two, from outside them
    /// all, and from a hair under a stop; past the last stop either way it goes nowhere.
    #[test]
    fn a_zoom_step_goes_to_the_next_stop_each_way() {
        assert_eq!(step_stop(&ZOOM_STOPS, 100.0, 1), Some(150.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 100.0, -1), Some(50.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 250.0, 1), Some(300.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 250.0, -1), Some(200.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 18.0, 1), Some(50.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 1600.0, -1), Some(1200.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 99.95, 1), Some(150.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 100.05, -1), Some(50.0));
        assert_eq!(step_stop(&ZOOM_STOPS, 1200.0, 1), None);
        assert_eq!(step_stop(&ZOOM_STOPS, 50.0, -1), None);
        assert_eq!(step_stop(&ZOOM_STOPS, 18.0, -1), None);
    }

    /// A merged photograph, whose locator is its derived source's internal name, is titled with
    /// the name the filmstrip lists for it; a photograph with an original keeps its file's
    /// name, and a merged one the strip does not list falls back to the locator's.
    #[test]
    fn a_merged_photograph_is_titled_with_its_catalog_name_not_its_locator() {
        use super::super::develop::{Filmstrip, StripPhoto};
        use luxforge_core::{
            AssetId, AssetRecord, DerivedColour, DerivedInterpretation, DerivedSourceId,
        };
        let id = AssetId::new();
        let record = |source, locator: &str| AssetRecord {
            id: id.clone(),
            source_root: "/".into(),
            locator: locator.into(),
            fingerprint: String::new(),
            file_identity: String::new(),
            byte_len: 0,
            width: 600,
            height: 400,
            source,
        };
        let derived = SourceKind::Derived {
            interpretation: DerivedInterpretation {
                source_id: DerivedSourceId::parse(format!("source-{}", "a".repeat(64))).unwrap(),
                width: 600,
                height: 400,
                colour: DerivedColour::LinearSrgbD65,
            },
        };
        let merged = record(derived, &format!("derived:{id}"));
        let set = Filmstrip::new(
            1,
            vec![
                StripPhoto {
                    asset_id: AssetId::new(),
                    kind: None,
                    name: "DSC_0002.NEF".into(),
                },
                StripPhoto {
                    asset_id: id.clone(),
                    kind: Some(luxforge_core::SourceTag::Derived),
                    name: "DSC_0001 HDR".into(),
                },
            ],
            1,
        );
        assert_eq!(
            document_name(&merged, Some(&set)).as_deref(),
            Some("DSC_0001 HDR")
        );
        assert_eq!(document_name(&merged, None), Some(format!("derived:{id}")));
        let jpeg = record(SourceKind::Jpeg, "/photos/DSC_0003.JPG");
        assert_eq!(
            document_name(&jpeg, Some(&set)).as_deref(),
            Some("DSC_0003.JPG")
        );
    }
}

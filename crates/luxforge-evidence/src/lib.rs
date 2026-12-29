//! The evidence script: the steps an evidence run of the desktop performs after its opens, one
//! captured frame per step.
//!
//! One set of serde types serves both ends. The desktop parses a script with [`parse`] before its
//! window opens and records each step it ran as [`Step::kept`] writes it; xtask builds each
//! scenario's script from the same types and writes it with [`write`]. A step is spelled one way
//! on the wire, and a script xtask can write is one the desktop reads back as the same value.
//!
//! A script is a JSON array of steps. A step is an object with exactly one key, its kind, whose
//! value is the step: `{"slider": {"action": "set-basic", "parameter": "exposure", "values": [1.0],
//! "release": true}}`. Parsing is strict: an unknown kind or field, a missing field or a value out
//! of its range fails the whole script, naming the step, so a malformed script fails the run
//! instead of producing partial evidence. Structure is checked by the serde derives and the rest
//! by [`Step::validate`].
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use serde_json::{Map, Value};

mod build;
mod catalog;
mod corrections;
mod develop;
mod minimap;
mod missing;
mod modules;

pub use catalog::{CatalogStep, FacetColumn};
pub use corrections::{
    CorrectionHandle, CorrectionStep, DragStep as CorrectionDrag, PressModifier, PressStep,
    RemoveStep, RemoveUntil, RowFieldStep,
};
pub use develop::{DevelopStep, StripStep};
pub use minimap::{MinimapPoint, MinimapStep};
pub use missing::{MissingFilterStep, MissingStep};
pub use modules::{
    MODULE_MOVES, MODULE_TOOLSETS, ModuleCustomize, ModuleMove, ModuleSwitch, ModuleTabMove,
    ModulesStep,
};

/// The most steps one evidence run accepts, so a script cannot outlive the evidence deadline
/// unnoticed.
pub const MAX_SCRIPT_STEPS: usize = 64;

/// The least and most a `window_size` step may make either side of the window, in points.
pub const MIN_WINDOW_SIDE: f32 = 480.0;
pub const MAX_WINDOW_SIDE: f32 = 4096.0;

/// The longest one `wait` step may idle, so a script cannot spend its deadline doing nothing.
pub const MAX_WAIT_MS: u64 = 10_000;
/// The longest one `gpu_warmed` step may wait for the GPU preview's compile thread: a cold shader
/// cache on a loaded host compiles a Presence sequence in seconds, and a committed stack's warm
/// list holds several.
pub const MAX_WARM_MS: u64 = 60_000;
/// The one named key a `key` step presses; every other is a single letter or digit.
pub const KEY_ESCAPE: &str = "Escape";
/// The other keys a `key` step may name: the Corrections workspace's (`⌫`, `/`, the arrows and
/// `⌥` with them, the brackets and `⇧` with them) and Return.
pub const NAMED_KEYS: [&str; 11] = [
    "Backspace",
    "Return",
    "ArrowUp",
    "ArrowDown",
    "Option+ArrowUp",
    "Option+ArrowDown",
    "/",
    "[",
    "]",
    "Shift+[",
    "Shift+]",
];

/// The Settings sheet's tabs, as a `settings` step and a frame's state name them, in the rail's
/// order.
pub const SETTINGS_TABS: [&str; 7] = [
    "general",
    "appearance",
    "modules",
    "models",
    "agents",
    "experiments",
    "privacy",
];

/// The longest gap a scripted double-click may leave between its release and its second press.
/// Iced classifies two presses as a double-click only within 300 ms of each other, and the first
/// press's own hold comes out of that too.
pub const MAX_DOUBLE_CLICK_GAP_MS: u64 = 250;

/// Parse an evidence script. Every step is checked before any runs, and an error names the step by
/// its one-based position and its kind.
pub fn parse(text: &str) -> Result<Vec<Step>, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("evidence script is not JSON: {error}"))?;
    let Value::Array(steps) = value else {
        return Err("an evidence script is a JSON array of steps".into());
    };
    if steps.len() > MAX_SCRIPT_STEPS {
        return Err(format!(
            "at most {MAX_SCRIPT_STEPS} evidence script steps are supported per run"
        ));
    }
    steps
        .into_iter()
        .enumerate()
        .map(|(index, step)| {
            let kind = match &step {
                Value::Object(object) if object.len() == 1 => object.keys().next().cloned(),
                _ => None,
            };
            Step::from_value(step).map_err(|error| match kind {
                Some(kind) => format!("evidence script step {} ({kind}): {error}", index + 1),
                None => format!("evidence script step {}: {error}", index + 1),
            })
        })
        .collect()
}

/// A script as it is written to disk: the JSON array [`parse`] reads back as `steps`.
pub fn write(steps: &[Step]) -> Value {
    Value::Array(steps.iter().map(Step::to_value).collect())
}

/// One step of an evidence script. Steps run in order after the last `--open` outcome, each
/// followed by exactly one captured frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// One owner request. The desktop fills `asset_id` and the mutation envelope itself, so a script
    /// never carries a revision or a request id. A `task.*` request settles once the job it starts
    /// has ended, and a later step names that job by its task, `"job_id": {"started_by":
    /// "task.…"}` ([`JobReference`]), since a job's identity is not known before the run.
    Api {
        method: String,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        params: Map<String, Value>,
    },
    /// One request sent by a second client registered on the same owner: an agent beside the
    /// person. An edit of the open photograph has `asset_id` and the mutation envelope filled with
    /// the revision the desktop holds; a host method, such as `preferences.set`, is sent as
    /// written, with a request envelope when its schema names one. Either change reaches the
    /// screen only through the desktop's event sync, as any other client's change does.
    Agent {
        method: String,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        params: Map<String, Value>,
    },
    Draft(DraftStep),
    /// One slider gesture on a generated control: the exact messages a drag sends.
    Slider(SliderStep),
    /// A double-click on a slider's rail: a committed jump, then the reset, `gap_ms` apart.
    DoubleClick(DoubleClickStep),
    /// A first-slice generated slider (fraction) or discrete control gesture.
    Controls(ControlsStep),
    Picker(PickerStep),
    Curve(CurveStep),
    Group(GroupStep),
    /// The tab a tabbed section shows, as its tab row selects it.
    Tab(TabStep),
    Section(SectionStep),
    /// The gallery page shown instead of the workspace, or the workspace again for `null`.
    Gallery {
        #[serde(deserialize_with = "Option::deserialize")]
        page: Option<usize>,
    },
    /// The tools panel scrolled to this fraction of its range.
    ToolsScroll(f64),
    /// What one generated field is typed into, and whether Enter is pressed in it.
    Field(FieldStep),
    /// A module or group reset, through the control that declares it.
    Reset(ResetStep),
    /// One click on the photograph at a pixel of the raster on screen, answered by the canvas mode
    /// that is active.
    Pick(PickStep),
    /// The decision an open slider draft's Changed elsewhere notice offers.
    SliderDraft(SliderDraftStep),
    View(ViewStep),
    /// A trackpad increment at a normalized canvas position, through the native input's message.
    Pinch(PinchStep),
    /// Change zoom, then inspect the already drawn photo after an idle interval with evidence
    /// ticks and frame-capture subscriptions suspended for that interval.
    ViewIdle(ViewIdleStep),
    /// Leave the editor alone with evidence's own timers and redraws suspended, then check that
    /// nothing drew: see [`IdleStep`].
    Idle(IdleStep),
    /// Measure a quiet presentation window with evidence timers suspended, allowing the
    /// application's own sampling and job events. Windows are bounded to one minute.
    Observe(IdleStep),
    Workspace(WorkspaceStep),
    Preview(PreviewStep),
    /// Move the comparison divider, or release a backslash hold through the keymap.
    Compare(CompareStep),
    Palette(PaletteStep),
    /// Route a cursor move through the window's actual laid-out widgets, including the mask
    /// canvas and surrounding pointer mouse area. Fractions address the visible photograph;
    /// the captured frame and trace measure cursor geometry submission, never display scanout.
    CanvasHover {
        x: f32,
        y: f32,
    },
    /// A bounded hover path through the real widget tree, paced by native redraw requests.
    /// Overdue scheduled positions are coalesced to newest before dispatch.
    CanvasHoverSweep {
        points: Vec<[f32; 2]>,
        interval_ms: u64,
    },
    /// Click one library preset's row.
    Preset(PresetPick),
    /// Hover a row, or leave the current hover with null; uses the actual row handlers.
    PresetHover(Option<PresetPick>),
    /// Move the Amount rail, optionally releasing to commit the drafted preset.
    PresetAmount {
        value: f64,
        release: bool,
    },
    /// Settings clipboard gestures through the desktop command paths.
    CopySettings(CopySettingsStep),
    /// Open the create form, type its name and group, set every checkbox and press Create.
    PresetCreate(PresetCreateStep),
    /// Delete one library preset through its row's context menu.
    PresetDelete(PresetPick),
    /// Import one file through the section's own import task, bypassing only the native dialog.
    /// The path is as the script wrote it, relative to the editor's working directory.
    PresetImport {
        path: String,
    },
    /// Open one file as Open… does, bypassing only the native dialog, and capture once its
    /// picture is on screen, as each `--open` is. The path is as the script wrote it, relative to
    /// the editor's working directory.
    Open {
        path: String,
    },
    /// Open or close the state panel's Performance section, as its heading does.
    Performance {
        expanded: bool,
    },
    /// Perform an actual native visibility transition on a transparent background-only test
    /// window. The desktop waits for the native callback, not a synthetic visibility message.
    WindowVisibility {
        action: String,
    },
    /// Resize the window to this size in the system's points, as dragging its frame does, and
    /// capture once the window reports that size and the canvas has been laid out again for it.
    WindowSize {
        width: f32,
        height: f32,
    },
    /// Press Cancel on one displayed running job row (zero-based, at most four rows).
    PerformanceCancel {
        row: usize,
    },
    /// Open the Settings sheet at a tab, its Experiments tab when none is named, or close it, as its
    /// title bar button, its tab rail and Escape do. Opening waits for the flags to be read.
    Settings {
        open: bool,
        /// One of [`SETTINGS_TABS`]; only an opening step names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
    },
    /// Choose a theme, as its Appearance row does, and wait until it is drawn — or Luxforge Dark in
    /// its place, with the reason in the status bar — and the preference writer has stored the
    /// choice. The theme must be in the library the desktop lists.
    Theme(ThemePick),
    /// Import one Luxforge theme document through the Appearance tab's own import task, bypassing
    /// only the native dialog, and wait for `theme.import` and the listing after it. The path is as
    /// the script wrote it, relative to the editor's working directory.
    ThemeImport {
        path: String,
    },
    /// Import an Omarchy theme folder, or a folder of them, through the Appearance tab's own
    /// Import Omarchy theme… task, bypassing only the native folder dialog, and wait for each
    /// theme's `theme.import` and the listing after them. The path is as the script wrote it,
    /// relative to the editor's working directory.
    ThemeImportOmarchy {
        path: String,
    },
    /// Change one flag as its row's control does, and wait for `flags.set` to answer: a value the
    /// flag takes, or `null` for Reset. The sheet must be open.
    Flag {
        id: String,
        #[serde(deserialize_with = "Option::deserialize")]
        value: Option<Value>,
    },
    /// Usage statistics: the startup notice and the Settings sheet's Privacy tab. See
    /// [`UsageStep`].
    Usage(UsageStep),
    /// Settings › Agents: the connected clients, the client chosen, Copy and Disconnect. See
    /// [`AgentsStep`].
    Agents(AgentsStep),
    /// Automatic updates: the offer and Settings › General's Updates group. See [`UpdateStep`].
    Update(UpdateStep),
    /// A scripted camera or phone of an `--evidence-devices` run connected or disconnected. See
    /// [`DeviceStep`].
    Device(DeviceStep),
    /// Change General rows of the Settings sheet as their own controls do, and wait for the
    /// desktop's preference writer to answer: each field a row shows, with a value its control
    /// offers — a boolean for a switch, an option's value for a choice. `{"preference":
    /// {"auto_lens_profile": false, "mask_overlay_colour": "white"}}`.
    Preference(Map<String, Value>),
    /// Ask nothing of the editor for at least this many milliseconds, then capture. The evidence
    /// tick keeps rebuilding the view meanwhile, as the editor's own event sync does while a
    /// photograph is open, so the frame shows what idling did to the screen.
    Wait {
        ms: u64,
    },
    /// Ask nothing of the editor for at least `quiet_ms`, then until the GPU preview's compile
    /// thread has compiled everything handed to it — the desktop's newest warm list taken, and no
    /// sequence queued or compiling — or until `ms` from the step's start, then capture: what a
    /// committed stack's warming means before the next gesture. The step's record says whether it
    /// finished and how long it waited.
    GpuWarmed {
        quiet_ms: u64,
        ms: u64,
    },
    /// One key pressed with no text field focused, answered by the desktop's own key table exactly
    /// as the keyboard is: one letter or digit (`w`), `Escape`, or a chord written as a module
    /// action's `shortcut` is ([`is_chord`], `Command+U`).
    Key {
        key: String,
    },
    /// Scroll the percent-zoom surface to a fraction of its scrollable range on each axis, as a
    /// pan does, and capture once the offset it reports has reached the owner's session.
    Pan {
        x: f32,
        y: f32,
    },
    /// One gesture on a module's capability section, task control or consent notice.
    Capability(CapabilityStep),
    /// One Masks-panel view or mask-canvas gesture.
    Mask(MaskStep),
    /// The title bar's Export menu opened, or one export written into the run's evidence
    /// directory through the same chain the menu starts, bypassing only the save dialog.
    Export(ExportStep),
    /// One gesture on the Select workspace, or an agent's pick beside it.
    Select(SelectStep),
    /// One gesture on Select's Missing originals.
    Missing(MissingStep),
    /// One gesture on the Select workspace's loupe that its timing needs: a warm press or a held
    /// arrow, or the pointer over the picture.
    Loupe(LoupeStep),
    /// The Select grid scrolled continuously, one offset per display frame, for its timing.
    GridScroll(GridScrollStep),
    /// One gesture on the catalog in Select: its folders and collections, filter bar, Metadata
    /// browser and Info panel.
    Catalog(CatalogStep),
    /// One gesture on developing picks — Develop N's confirmation, `D` — or on Develop's
    /// filmstrip.
    Develop(DevelopStep),
    /// One gesture on the Corrections workspace: a press on the photograph, a handle drag or a
    /// band control.
    Correction(CorrectionStep),
    /// One gesture on the high-zoom minimap ([`MinimapStep`]).
    Minimap(MinimapStep),
    /// One gesture on the person's module layout ([`ModulesStep`]).
    Modules(ModulesStep),
}

impl Step {
    /// One step from its JSON value, checked as [`parse`] checks it.
    pub fn from_value(value: Value) -> Result<Self, String> {
        let step: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        step.validate()?;
        Ok(step)
    }

    /// The step as a script writes it.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("an evidence step always serializes")
    }

    /// The step as it is kept beside the evidence and recorded beside its frame: an `api` or
    /// `agent` step's parameters passed through `redact`, the core's one rule for what a request
    /// may show (a secret's value replaced), and every other step as written.
    pub fn kept(&self, redact: impl Fn(&str, &Value) -> Value) -> Value {
        let mut kept = self.to_value();
        let (kind, method, params) = match self {
            Self::Api { method, params } => ("api", method, params),
            Self::Agent { method, params } => ("agent", method, params),
            _ => return kept,
        };
        if !params.is_empty() {
            kept[kind]["params"] = redact(method, &Value::Object(params.clone()));
        }
        kept
    }

    /// The checks the types alone do not make: ranges, non-empty names, and the combinations a
    /// step's fields may take.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Api { method, params } | Self::Agent { method, params } => {
                let kind = if matches!(self, Self::Api { .. }) {
                    "api method"
                } else {
                    "agent method"
                };
                text(method, kind)?;
                for reserved in ["asset_id", "mutation"] {
                    if params.contains_key(reserved) {
                        return Err(format!(
                            "the desktop fills {reserved} itself; a script may not set it"
                        ));
                    }
                }
                JobReference::of(params).map(|_| ())
            }
            Self::Draft(step) => step.validate(),
            Self::Slider(step) => step.validate(),
            Self::DoubleClick(step) => step.validate(),
            Self::Controls(step) => step.validate(),
            Self::Picker(step) => step.validate(),
            Self::Curve(step) => step.validate(),
            Self::Group(step) => {
                text(&step.module, "group module")?;
                if step.path.is_empty() {
                    return Err("group needs a nonempty path".into());
                }
                Ok(())
            }
            Self::Tab(step) => text(&step.module, "tab module"),
            Self::Section(step) => text(&step.module, "section module"),
            Self::Pick(step) => step.validate(),
            Self::Gallery { .. } | Self::SliderDraft(_) => Ok(()),
            Self::CanvasHover { x, y } => {
                unit(f64::from(*x), "canvas_hover x")?;
                unit(f64::from(*y), "canvas_hover y")
            }
            Self::CanvasHoverSweep {
                points,
                interval_ms,
            } => {
                if !(1..=240).contains(&points.len())
                    || !(1..=1000).contains(interval_ms)
                    || points.len() as u64 * interval_ms > MAX_WAIT_MS
                {
                    return Err("canvas_hover_sweep needs 1..240 points paced 1..1000 ms and at most 10000 ms total".into());
                }
                for [x, y] in points {
                    unit(f64::from(*x), "canvas_hover_sweep x")?;
                    unit(f64::from(*y), "canvas_hover_sweep y")?;
                }
                Ok(())
            }
            Self::ToolsScroll(fraction) => unit(*fraction, "tools_scroll"),
            Self::Field(step) => {
                text(&step.action, "field action")?;
                text(&step.parameter, "field parameter")
            }
            Self::Reset(step) => {
                text(&step.module, "reset module")?;
                optional_text(step.group.as_deref(), "reset group")
            }
            Self::View(step) => step.validate(),
            Self::Pinch(step) => step.validate(),
            Self::ViewIdle(step) => step.validate(),
            Self::Idle(step) => step.validate(),
            Self::Observe(step) => {
                if (1..=MAX_WAIT_MS).contains(&step.settle_ms) && (1..=60_000).contains(&step.ms) {
                    Ok(())
                } else {
                    Err("observe requires settle_ms from 1 to 10000 and ms from 1 to 60000".into())
                }
            }
            Self::Workspace(step) => step.validate(),
            Self::Preview(_) | Self::Palette(_) | Self::Performance { .. } => Ok(()),
            Self::WindowVisibility { action } => {
                if [
                    "minimize",
                    "restore",
                    "hide_window",
                    "show_window",
                    "hide_app",
                    "show_app",
                ]
                .contains(&action.as_str())
                {
                    Ok(())
                } else {
                    Err("window_visibility action must be minimize, restore, hide_window, show_window, hide_app or show_app".into())
                }
            }
            Self::WindowSize { width, height } => {
                if [width, height].iter().all(|side| {
                    side.is_finite() && (MIN_WINDOW_SIDE..=MAX_WINDOW_SIDE).contains(*side)
                }) {
                    Ok(())
                } else {
                    Err(format!(
                        "window_size takes a width and height from {MIN_WINDOW_SIDE} to \
                         {MAX_WINDOW_SIDE} points"
                    ))
                }
            }
            Self::Settings { open, tab } => match tab {
                Some(_) if !open => Err("only an opening settings step names a tab".into()),
                Some(tab) if !SETTINGS_TABS.contains(&tab.as_str()) => Err(format!(
                    "settings tab must be one of {}, not {tab:?}",
                    SETTINGS_TABS.join(", ")
                )),
                _ => Ok(()),
            },
            Self::Theme(pick) => pick.validate(),
            Self::ThemeImport { path } => text(path, "theme_import path"),
            Self::ThemeImportOmarchy { path } => text(path, "theme_import_omarchy path"),
            Self::Flag { id, .. } => text(id, "flag id"),
            Self::Usage(step) => step.validate(),
            Self::Agents(step) => step.validate(),
            Self::Update(_) => Ok(()),
            Self::Device(DeviceStep::Connect(name) | DeviceStep::Disconnect(name)) => {
                text(name, "device name")
            }
            Self::Device(DeviceStep::CopyAll(folder)) => {
                if folder.is_absolute() {
                    Ok(())
                } else {
                    Err("device copy_all takes an absolute folder".into())
                }
            }
            Self::Preference(fields) => {
                if fields.is_empty() {
                    return Err("preference needs at least one field".into());
                }
                fields
                    .keys()
                    .try_for_each(|field| text(field, "preference field"))
            }
            Self::PerformanceCancel { row } => {
                if *row < 4 {
                    Ok(())
                } else {
                    Err("performance_cancel row must be below 4".into())
                }
            }
            Self::Compare(CompareStep::Position(position)) => {
                unit(f64::from(*position), "compare position")
            }
            Self::Compare(CompareStep::Tap | CompareStep::Release | CompareStep::FocusLoss) => {
                Ok(())
            }
            Self::Preset(pick) | Self::PresetDelete(pick) => pick.validate(),
            Self::PresetHover(Some(pick)) => pick.validate(),
            Self::PresetHover(None) => Ok(()),
            Self::PresetAmount { value, .. } => {
                if value.is_finite() && (0.0..=200.0).contains(value) {
                    Ok(())
                } else {
                    Err("preset Amount must be finite and within 0..=200".into())
                }
            }
            Self::PresetCreate(step) => step.validate(),
            Self::CopySettings(step) => step.validate(),
            Self::PresetImport { path } => text(path, "preset_import path"),
            Self::Open { path } => text(path, "open path"),
            Self::GpuWarmed { quiet_ms, ms } => {
                if *quiet_ms <= MAX_WAIT_MS && (1..=MAX_WARM_MS).contains(ms) && quiet_ms <= ms {
                    Ok(())
                } else {
                    Err(format!(
                        "gpu_warmed takes a quiet_ms of at most {MAX_WAIT_MS} and an ms from it to \
                         {MAX_WARM_MS}"
                    ))
                }
            }
            Self::Wait { ms } => {
                if (1..=MAX_WAIT_MS).contains(ms) {
                    Ok(())
                } else {
                    Err(format!("wait ms takes an integer from 1 to {MAX_WAIT_MS}"))
                }
            }
            Self::Minimap(step) => step.validate(),
            Self::Modules(step) => step.validate(),
            Self::Pan { x, y } => {
                unit(f64::from(*x), "pan x")?;
                unit(f64::from(*y), "pan y")
            }
            Self::Key { key } => {
                let mut characters = key.chars();
                let single = characters.next().is_some_and(char::is_alphanumeric)
                    && characters.next().is_none();
                if single
                    || key == KEY_ESCAPE
                    || NAMED_KEYS.contains(&key.as_str())
                    || is_chord(key)
                    || matches!(key.as_str(), "\\" | "|")
                {
                    Ok(())
                } else {
                    Err(format!(
                        "key takes one letter or digit, a comparison key, {KEY_ESCAPE}, or a chord \
                         such as Command+U, not {key:?}"
                    ))
                }
            }
            Self::Capability(step) => step.validate(),
            Self::Mask(step) => step.validate(),
            Self::Export(step) => step.validate(),
            Self::Select(step) => step.validate(),
            Self::Missing(step) => step.validate(),
            Self::Loupe(step) => step.validate(),
            Self::GridScroll(step) => step.validate(),
            Self::Catalog(step) => step.validate(),
            Self::Develop(step) => step.validate(),
            Self::Correction(step) => step.validate(),
        }
    }
}

/// Whether `key` is written as a chord: `Command+`, then `Option+` and `Shift+` when they are held,
/// then one key, as a module's action declares its shortcut (`Command+U`). The editor parses it and
/// presses it through the same key table the keyboard reaches, where a chord nothing answers fails
/// the step.
pub fn is_chord(key: &str) -> bool {
    let Some(mut rest) = key.strip_prefix("Command+") else {
        return false;
    };
    for modifier in ["Option+", "Shift+"] {
        if let Some(after) = rest
            .strip_prefix(modifier)
            .filter(|after| !after.is_empty())
        {
            rest = after;
        }
    }
    let mut keys = rest.chars();
    matches!((keys.next(), keys.next()), (Some(key), None) if key.is_ascii_graphic() && !key.is_ascii_lowercase())
}

/// A name a step needs, which may not be blank.
fn text(value: &str, field: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        Err(format!("{field} takes a non-empty string"))
    } else {
        Ok(())
    }
}

fn optional_text(value: Option<&str>, field: &str) -> Result<(), String> {
    value.map_or(Ok(()), |value| text(value, field))
}

/// A fraction of a range, from 0 to 1.
fn unit(value: f64, field: &str) -> Result<(), String> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(())
    } else {
        Err(format!("{field} needs a finite fraction from 0 to 1"))
    }
}

fn point(point: [f32; 2], field: &str) -> Result<(), String> {
    unit(f64::from(point[0]), field)?;
    unit(f64::from(point[1]), field)
}

/// One normalized content position, in the stored range the mask study froze.
fn content_point(point: [f64; 2], field: &str) -> Result<(), String> {
    if point
        .iter()
        .all(|value| value.is_finite() && (-1.0..=2.0).contains(value))
    {
        Ok(())
    } else {
        Err(format!(
            "{field} takes finite normalized positions from -1 to 2"
        ))
    }
}

fn positive(interval_ms: Option<u64>, field: &str) -> Result<(), String> {
    match interval_ms {
        Some(0) => Err(format!("{field} is a positive integer")),
        _ => Ok(()),
    }
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn yes() -> bool {
    true
}

/// A key whose only value is `true`, which is how a script asks for an action that takes nothing:
/// `{"apply": true}`. Any other value is refused rather than read as "don't".
fn only_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    if bool::deserialize(deserializer)? {
        Ok(())
    } else {
        Err(D::Error::custom("takes true"))
    }
}

fn write_true<S: Serializer>(serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bool(true)
}

/// `true`, as a field of a step whose other fields decide what it does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct True;

impl Serialize for True {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        write_true(serializer)
    }
}

impl<'de> Deserialize<'de> for True {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        only_true(deserializer).map(|()| True)
    }
}

/// One crop-draft change, each mapped to the message the panel or the canvas would send.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStep {
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Start,
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Reapply,
    /// An angle typed into the angle's box and submitted, as a press on the box, the text and
    /// Enter send it.
    Angle(f64),
    /// One press of the angle's − (`-1`) or + (`1`) button, which steps it by its declared step.
    Nudge(i8),
    /// A drag on the angle's rail through these fractions of its range, then its release, exactly
    /// as the rail publishes them.
    AngleRail(Vec<f64>),
    /// A declared `aspect` option, by name; an undeclared one fails the step.
    Preset(String),
    /// A rectangle `[x, y, width, height]` in box pixels, applied as two corner gestures.
    Rect([f64; 4]),
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Swap,
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Lock,
    Option(bool),
    Guide(bool),
    /// One straighten-guide drag, `[start_x, start_y, end_x, end_y]` in crop-box pixels.
    GuideLine([f64; 4]),
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Apply,
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Cancel,
}

impl DraftStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::AngleRail(fractions) => {
                if fractions.is_empty()
                    || fractions
                        .iter()
                        .any(|fraction| unit(*fraction, "").is_err())
                {
                    return Err(
                        "draft angle_rail takes one or more rail fractions from 0 to 1".into(),
                    );
                }
                Ok(())
            }
            Self::Nudge(direction) if direction.abs() != 1 => {
                Err("draft nudge takes -1 or 1, a press of the angle's − or + button".into())
            }
            Self::Preset(option) => text(option, "draft preset"),
            Self::Rect([_, _, width, height]) if *width <= 0.0 || *height <= 0.0 => Err(
                "draft rect takes four finite numbers with positive extents, in box pixels".into(),
            ),
            _ => Ok(()),
        }
    }
}

/// How a scripted gesture ends: released (committed), Escape (cancelled), or left open so the
/// frame shows the draft mid-gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SliderEnd {
    Release,
    Cancel,
    #[default]
    Open,
}

/// One slider gesture, scripted in the parameter's own values. The desktop sends each value as the
/// rail fraction the slider widget publishes for it, one `Fraction` message with a tick between
/// them, exactly as a pointer drag and the gated subscription produce them, and refuses the step
/// when a value has no fraction (outside the rail or off its fine grid); the gesture then ends the
/// way `end` says, or stays open when it says nothing.
///
/// Without `interval_ms` every value is sent at once, as a fast drag would coalesce between ticks.
/// With it, one value is sent per tick of its own gated timer instead, which is how a wild,
/// undrained drag is scripted.
///
/// On the wire the end is two flags, `release` and `cancel`, both false for an open gesture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SliderWire", into = "SliderWire")]
pub struct SliderStep {
    pub action: String,
    pub parameter: String,
    pub values: Vec<f64>,
    pub end: SliderEnd,
    pub interval_ms: Option<u64>,
    /// Optional scroll offsets paired one-for-one with paced values.
    pub pan_path: Vec<[f32; 2]>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SliderWire {
    action: String,
    parameter: String,
    values: Vec<f64>,
    #[serde(default)]
    release: bool,
    #[serde(default)]
    cancel: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pan_path: Vec<[f32; 2]>,
}

impl TryFrom<SliderWire> for SliderStep {
    type Error = String;

    fn try_from(wire: SliderWire) -> Result<Self, String> {
        let end = match (wire.release, wire.cancel) {
            (true, true) => {
                return Err("a slider step either releases or cancels, not both".into());
            }
            (true, false) => SliderEnd::Release,
            (false, true) => SliderEnd::Cancel,
            (false, false) => SliderEnd::Open,
        };
        Ok(Self {
            action: wire.action,
            parameter: wire.parameter,
            values: wire.values,
            end,
            interval_ms: wire.interval_ms,
            pan_path: wire.pan_path,
        })
    }
}

impl From<SliderStep> for SliderWire {
    fn from(step: SliderStep) -> Self {
        Self {
            action: step.action,
            parameter: step.parameter,
            values: step.values,
            release: step.end == SliderEnd::Release,
            cancel: step.end == SliderEnd::Cancel,
            interval_ms: step.interval_ms,
            pan_path: step.pan_path,
        }
    }
}

impl SliderStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.action, "slider action")?;
        text(&self.parameter, "slider parameter")?;
        if self.values.is_empty() {
            return Err("slider needs at least one value".into());
        }
        positive(self.interval_ms, "slider interval_ms")?;
        if !self.pan_path.is_empty() {
            if self.interval_ms.is_none() || self.pan_path.len() != self.values.len() {
                return Err("slider pan_path needs interval_ms and one offset per value".into());
            }
            if self.pan_path.iter().any(|[x, y]| {
                !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
            }) {
                return Err("slider pan_path offsets must be finite fractions from 0 to 1".into());
            }
        }
        Ok(())
    }
}

/// One double-click on a generated slider's rail, as the rail's wrapper and iced's slider turn it
/// into messages: the first press moves the rail to `value`'s fraction, which opens the control's
/// gesture, and its release commits it; `gap_ms` after that release, at most
/// [`MAX_DOUBLE_CLICK_GAP_MS`], the second press is the wrapper's reset of the field. The step
/// never waits between the two presses for anything but the gap, so the reset meets whatever the
/// first press's commit is still doing, exactly as a person's does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoubleClickStep {
    pub action: String,
    pub parameter: String,
    pub value: f64,
    pub gap_ms: u64,
}

impl DoubleClickStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.action, "double_click action")?;
        text(&self.parameter, "double_click parameter")?;
        if self.gap_ms > MAX_DOUBLE_CLICK_GAP_MS {
            return Err(format!(
                "double_click gap_ms is an integer from 0 to {MAX_DOUBLE_CLICK_GAP_MS}"
            ));
        }
        Ok(())
    }
}

/// A first-slice generated control's gesture: a slider dragged through fractions of its range, or
/// a discrete control set to one typed value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "gesture", rename_all = "lowercase", deny_unknown_fields)]
pub enum ControlsStep {
    Action {
        action: String,
        #[serde(default, skip_serializing_if = "is_false")]
        background: bool,
    },
    AnalysisReady {
        action: String,
    },
    #[serde(rename = "query-choice-search")]
    QueryChoiceSearch {
        action: String,
        text: String,
    },
    #[serde(rename = "query-choice-page")]
    QueryChoicePage {
        action: String,
        page: u32,
    },
    #[serde(rename = "query-choice-shared")]
    QueryChoiceShared {
        action: String,
        parameter: String,
        text: String,
    },
    #[serde(rename = "query-choice-select-first")]
    QueryChoiceSelectFirst {
        action: String,
    },
    #[serde(rename = "query-choice-retry")]
    QueryChoiceRetry {
        action: String,
    },
    /// Press the suggestion card's Apply.
    #[serde(rename = "query-choice-apply")]
    QueryChoiceApply {
        action: String,
    },
    /// Open or close Change, which reveals the search under a card.
    #[serde(rename = "query-choice-change")]
    QueryChoiceChange {
        action: String,
        open: bool,
    },
    /// Press the report link: the run records the page and opens no browser.
    #[serde(rename = "query-choice-report")]
    QueryChoiceReport {
        action: String,
    },
    Slider {
        action: String,
        parameter: String,
        fractions: Vec<f64>,
        #[serde(default)]
        finish: SliderEnd,
    },
    Discrete {
        action: String,
        parameter: String,
        value: Value,
    },
    /// One gesture on the hue and saturation wheel keyed by `hue`: a press at the first position
    /// and a drag through the rest, each a unit-disc offset from the centre (`x` right, `y` down,
    /// 1 at the rim), with the gesture's modifiers held throughout; then the gesture ends the way
    /// `finish` says. The desktop maps each position exactly as the widget does.
    Wheel {
        action: String,
        hue: String,
        positions: Vec<[f32; 2]>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shift: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        command: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        option: bool,
        #[serde(default)]
        finish: SliderEnd,
    },
}

impl ControlsStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Action { action, .. } | Self::AnalysisReady { action } => {
                text(action, "controls action")
            }
            Self::QueryChoiceSearch {
                action,
                text: search,
            } => {
                text(action, "query-choice action")?;
                // Module validation owns its search limit; this bounded harness must also be
                // able to exercise a real rejected input and the widget's Retry operation.
                if search.chars().count() > 256 || search.chars().any(char::is_control) {
                    return Err(
                        "query-choice search exceeds 256 characters or holds controls".into(),
                    );
                }
                Ok(())
            }
            Self::QueryChoicePage { action, page } => {
                text(action, "query-choice action")?;
                if *page > 99 {
                    return Err("query-choice page exceeds 99".into());
                }
                Ok(())
            }
            Self::QueryChoiceShared {
                action,
                parameter,
                text: input,
            } => {
                text(action, "query-choice action")?;
                text(parameter, "query-choice parameter")?;
                if input.chars().count() > 256 || input.chars().any(char::is_control) {
                    return Err(
                        "query-choice input exceeds 256 characters or holds controls".into(),
                    );
                }
                Ok(())
            }
            Self::QueryChoiceSelectFirst { action }
            | Self::QueryChoiceRetry { action }
            | Self::QueryChoiceApply { action }
            | Self::QueryChoiceChange { action, .. }
            | Self::QueryChoiceReport { action } => text(action, "query-choice action"),
            Self::Slider {
                action,
                parameter,
                fractions,
                ..
            } => {
                text(action, "controls action")?;
                text(parameter, "controls parameter")?;
                if fractions.is_empty() {
                    return Err("slider needs nonempty fractions".into());
                }
                fractions
                    .iter()
                    .try_for_each(|fraction| unit(*fraction, "slider fraction"))
            }
            Self::Discrete {
                action,
                parameter,
                value,
            } => {
                text(action, "controls action")?;
                text(parameter, "controls parameter")?;
                if value.is_null() {
                    return Err("discrete needs a typed value".into());
                }
                Ok(())
            }
            Self::Wheel {
                action,
                hue,
                positions,
                ..
            } => {
                text(action, "wheel action")?;
                text(hue, "wheel hue")?;
                if positions.is_empty() || positions.len() > 64 {
                    return Err("wheel needs 1 to 64 positions".into());
                }
                if positions
                    .iter()
                    .flatten()
                    .any(|coordinate| !coordinate.is_finite() || coordinate.abs() > 4.0)
                {
                    return Err("wheel positions are finite offsets within 4 radii".into());
                }
                Ok(())
            }
        }
    }
}

/// A colour picker: opened or closed, and its hue rail and plane dragged to fractions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickerStep {
    pub action: String,
    pub parameter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane: Option<[f32; 2]>,
    #[serde(default)]
    pub finish: SliderEnd,
}

impl PickerStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.action, "picker action")?;
        text(&self.parameter, "picker parameter")?;
        if let Some(hue) = self.hue {
            unit(f64::from(hue), "picker hue")?;
        }
        if let Some(plane) = self.plane {
            point(plane, "picker plane")?;
        }
        let drags = self.hue.is_some() || self.plane.is_some();
        if !drags && self.open.is_none() {
            return Err("picker needs open, hue or plane".into());
        }
        if !drags && self.finish != SliderEnd::Open {
            return Err("picker cannot release or cancel without a drag".into());
        }
        if self.open == Some(false) && drags {
            return Err("picker cannot drag while closing".into());
        }
        Ok(())
    }
}

/// One curve editor gesture: a point dragged, added or removed, a channel selected, the Points list
/// opened or closed, or one coordinate typed into that list and committed with Enter.
///
/// On the wire the event is a field of the step, `"event": "move"`, beside the fields that event
/// takes; only a move is a drag, so only a move takes `finish`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "CurveWire", into = "CurveWire")]
pub struct CurveStep {
    pub action: String,
    pub parameter: String,
    pub event: CurveStepEvent,
    pub finish: SliderEnd,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CurveStepEvent {
    Move {
        index: usize,
        points: Vec<[f32; 2]>,
    },
    Add([f32; 2]),
    Remove(usize),
    Channel(usize),
    /// The Points disclosure opened (`true`) or closed: view state, which sends no request.
    Points(bool),
    /// `text` typed into point `index`'s field for `axis` (0 is the input, 1 the output) and
    /// Enter pressed in it, which commits that one coordinate.
    Type {
        index: usize,
        axis: usize,
        text: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase", deny_unknown_fields)]
enum CurveWire {
    Move {
        action: String,
        parameter: String,
        index: usize,
        points: Vec<[f32; 2]>,
        #[serde(default)]
        finish: SliderEnd,
    },
    Add {
        action: String,
        parameter: String,
        point: [f32; 2],
    },
    Remove {
        action: String,
        parameter: String,
        index: usize,
    },
    Channel {
        action: String,
        parameter: String,
        index: usize,
    },
    Points {
        action: String,
        parameter: String,
        open: bool,
    },
    Type {
        action: String,
        parameter: String,
        index: usize,
        axis: usize,
        text: String,
    },
}

impl From<CurveWire> for CurveStep {
    fn from(wire: CurveWire) -> Self {
        let (action, parameter, event, finish) = match wire {
            CurveWire::Move {
                action,
                parameter,
                index,
                points,
                finish,
            } => (
                action,
                parameter,
                CurveStepEvent::Move { index, points },
                finish,
            ),
            CurveWire::Add {
                action,
                parameter,
                point,
            } => (
                action,
                parameter,
                CurveStepEvent::Add(point),
                SliderEnd::Open,
            ),
            CurveWire::Remove {
                action,
                parameter,
                index,
            } => (
                action,
                parameter,
                CurveStepEvent::Remove(index),
                SliderEnd::Open,
            ),
            CurveWire::Channel {
                action,
                parameter,
                index,
            } => (
                action,
                parameter,
                CurveStepEvent::Channel(index),
                SliderEnd::Open,
            ),
            CurveWire::Points {
                action,
                parameter,
                open,
            } => (
                action,
                parameter,
                CurveStepEvent::Points(open),
                SliderEnd::Open,
            ),
            CurveWire::Type {
                action,
                parameter,
                index,
                axis,
                text,
            } => (
                action,
                parameter,
                CurveStepEvent::Type { index, axis, text },
                SliderEnd::Open,
            ),
        };
        Self {
            action,
            parameter,
            event,
            finish,
        }
    }
}

impl From<CurveStep> for CurveWire {
    fn from(step: CurveStep) -> Self {
        let CurveStep {
            action,
            parameter,
            event,
            finish,
        } = step;
        match event {
            CurveStepEvent::Move { index, points } => Self::Move {
                action,
                parameter,
                index,
                points,
                finish,
            },
            CurveStepEvent::Add(point) => Self::Add {
                action,
                parameter,
                point,
            },
            CurveStepEvent::Remove(index) => Self::Remove {
                action,
                parameter,
                index,
            },
            CurveStepEvent::Channel(index) => Self::Channel {
                action,
                parameter,
                index,
            },
            CurveStepEvent::Points(open) => Self::Points {
                action,
                parameter,
                open,
            },
            CurveStepEvent::Type { index, axis, text } => Self::Type {
                action,
                parameter,
                index,
                axis,
                text,
            },
        }
    }
}

impl CurveStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.action, "curve action")?;
        text(&self.parameter, "curve parameter")?;
        match &self.event {
            CurveStepEvent::Move { points, .. } => {
                if points.is_empty() {
                    return Err("curve move needs nonempty points".into());
                }
                points
                    .iter()
                    .try_for_each(|value| point(*value, "curve point"))
            }
            CurveStepEvent::Add(value) => point(*value, "curve point"),
            CurveStepEvent::Type { axis, .. } if *axis > 1 => {
                Err("curve type axis is 0 (input) or 1 (output)".into())
            }
            CurveStepEvent::Remove(_)
            | CurveStepEvent::Channel(_)
            | CurveStepEvent::Points(_)
            | CurveStepEvent::Type { .. } => Ok(()),
        }
    }
}

/// A control group expanded or collapsed, by its position inside the module's controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupStep {
    pub module: String,
    pub path: Vec<usize>,
    pub expanded: bool,
}

/// The view a tab row shows, as its tab row selects it: the row of `module`'s group of id `group`
/// (absent for the module's own tabs), its `index`th view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabStep {
    pub module: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionStep {
    pub module: String,
    pub expanded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldStep {
    pub action: String,
    pub parameter: String,
    pub text: String,
    /// Enter in the field, which commits that one field without a draft.
    #[serde(default)]
    pub submit: bool,
}

/// One canvas pick, in pixels of the raster on screen: the same coordinates the canvas publishes
/// when a pointer is pressed over the photograph. Mapping them to the content stage is the core's
/// answer, never the script's.
///
/// With the range eyedropper armed it is that picker's pointer: a press and release at `x`, `y` is a
/// click, with `shift` held at the release; with `to`, the press is at `x`, `y` and the release at
/// `to`, a drag over that rectangle, which must be at least [`PickStep::DRAG_MIN`] pixels long on
/// one side so that it is never read as a click. In a dragged pick's mode, such as the Colour mixer's,
/// `to` is where the button comes up, a pixel standing for a logical point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickStep {
    pub x: u32,
    pub y: u32,
    /// Shift held at the release: the colour picker adds the sample rather than replacing.
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    /// Where the pointer is released after a drag from `x`, `y`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<[u32; 2]>,
}

impl PickStep {
    /// The shortest drag, in raster pixels, that is a drag rather than a click: the canvas's
    /// threshold, which is in points, is no larger than a pixel of the raster.
    pub const DRAG_MIN: u32 = 3;

    fn validate(&self) -> Result<(), String> {
        match self.to {
            Some([x, y])
                if x.abs_diff(self.x) < Self::DRAG_MIN && y.abs_diff(self.y) < Self::DRAG_MIN =>
            {
                Err(format!(
                    "pick to must be at least {} pixels from x, y in one axis, or it is a click",
                    Self::DRAG_MIN
                ))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetStep {
    pub module: String,
    /// A control group's label; without one the module's own header reset runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SliderDraftStep {
    Discard,
    Reapply,
}

/// The zoom: `{"zoom": "fit"}` or `{"zoom": 100.0}`, a percentage from 10 to 1600. A percentage from
/// Fit shows the photograph's top-left corner and one from another keeps the pan's offset, unlike
/// the zoom controls, which keep the view's centre or the pointer's pixel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ViewWire", into = "ViewWire")]
pub enum ViewStep {
    Fit,
    Percent(f32),
}

/// A synthetic native pinch input. x/y locate the pointer within the canvas, not the image.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinchStep {
    pub delta: f64,
    pub x: f64,
    pub y: f64,
}

impl PinchStep {
    fn validate(&self) -> Result<(), String> {
        if self.delta.is_finite()
            && self.x.is_finite()
            && self.y.is_finite()
            && (0.0..=1.0).contains(&self.x)
            && (0.0..=1.0).contains(&self.y)
        {
            Ok(())
        } else {
            Err("pinch needs a finite delta and canvas x/y within 0..=1".into())
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewWire {
    zoom: Zoom,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, expecting = "\"fit\" or a percentage from 10 to 1600")]
enum Zoom {
    Fit(Fit),
    Percent(f32),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Fit {
    Fit,
}

impl TryFrom<ViewWire> for ViewStep {
    type Error = String;

    fn try_from(wire: ViewWire) -> Result<Self, String> {
        match wire.zoom {
            Zoom::Fit(Fit::Fit) => Ok(Self::Fit),
            Zoom::Percent(percent) if percent.is_finite() && (10.0..=1600.0).contains(&percent) => {
                Ok(Self::Percent(percent))
            }
            Zoom::Percent(_) => Err("view zoom is \"fit\" or a percentage from 10 to 1600".into()),
        }
    }
}

impl From<ViewStep> for ViewWire {
    fn from(step: ViewStep) -> Self {
        Self {
            zoom: match step {
                ViewStep::Fit => Zoom::Fit(Fit::Fit),
                ViewStep::Percent(percent) => Zoom::Percent(percent),
            },
        }
    }
}

impl ViewStep {
    fn validate(&self) -> Result<(), String> {
        // The range is checked as the step is read; a step built in code is checked here.
        ViewStep::try_from(ViewWire::from(*self)).map(|_| ())
    }
}

/// A native idle check after an ordinary view change. The duration starts before the view
/// message is sent, so evidence cannot mask a missed retirement wake with its own redraw.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewIdleStep {
    pub view: ViewStep,
    pub ms: u64,
}

impl ViewIdleStep {
    fn validate(&self) -> Result<(), String> {
        self.view.validate()?;
        if (1..=MAX_WAIT_MS).contains(&self.ms) {
            Ok(())
        } else {
            Err(format!(
                "view_idle ms takes an integer from 1 to {MAX_WAIT_MS}"
            ))
        }
    }
}

/// A native idle check: with evidence's own timers and redraws suspended, `settle_ms` for whatever
/// is still running, such as a settle's dissolve, to end — drawn out, by at most a minute, while
/// the GPU stage still compiles, a warm-up in the background among it — then a window of `ms`
/// over which the photo surface may draw no frame of its own and the desktop run no update but the
/// one the window's start itself ran. Captured once the window has passed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdleStep {
    pub settle_ms: u64,
    pub ms: u64,
}

impl IdleStep {
    fn validate(&self) -> Result<(), String> {
        if (1..=MAX_WAIT_MS).contains(&self.settle_ms) && (1..=MAX_WAIT_MS).contains(&self.ms) {
            Ok(())
        } else {
            Err(format!(
                "idle settle_ms and ms each take an integer from 1 to {MAX_WAIT_MS}"
            ))
        }
    }
}

/// Any of the panels, mode or thirds; every field is optional, exactly as `workspace.set` takes
/// them. At least one field is required.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_panel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_panel: Option<bool>,
    /// A module id, `pointer` or `mask`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thirds: Option<bool>,
    /// The two clipping overlays, per-client view state like every other field here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_shadows: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_highlights: Option<bool>,
    /// What the canvas draws of the selected mask, and in which tint: one of the declared words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_overlay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_overlay_colour: Option<String>,
}

impl WorkspaceStep {
    fn validate(&self) -> Result<(), String> {
        if *self == Self::default() {
            return Err(
                "workspace needs at least one of state_panel, tools_panel, mode, thirds, \
                 clip_shadows, clip_highlights, mask_overlay or mask_overlay_colour"
                    .into(),
            );
        }
        optional_text(self.mode.as_deref(), "workspace mode")?;
        optional_text(self.mask_overlay.as_deref(), "workspace mask_overlay")?;
        optional_text(
            self.mask_overlay_colour.as_deref(),
            "workspace mask_overlay_colour",
        )
    }
}

/// Select a loaded history entry by its sequence number, or return to the current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewStep {
    Sequence(u64),
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareStep {
    /// Press and release backslash in the same update turn, through the keymap.
    Tap,
    Position(f32),
    Release,
    FocusLoss,
}

/// One gesture on Settings › Agents, through the messages its controls send. The sheet must be
/// open at Agents.
///
/// - `{"listed": ["Claude Code via MCP"]}` waits until the Connected list, read again through
///   `session.clients` each time the event log records a connection, an identification or a
///   disconnection, shows exactly these labels in order ("Unnamed client" for a client with
///   none), with nothing in flight, then captures; `[]` waits for none. This is how a script
///   waits for a client another process connects.
/// - `{"client": "codex"}` chooses a client in the segmented choice by its `luxforge-mcp config`
///   id and captures.
/// - `"copy"` presses Copy and captures; the frame records the text copied.
/// - `{"disconnect": "Claude Code via MCP"}` presses Disconnect on the first row with that label
///   and waits until `session.disconnect` has answered and the list read after it no longer shows
///   that row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentsStep {
    Listed(Vec<String>),
    Client(String),
    Copy,
    Disconnect(String),
}

/// The clients an agents `client` step names, as `luxforge-mcp config` takes them.
pub const AGENT_CLIENTS: [&str; 5] = ["claude-code", "claude-desktop", "codex", "cursor", "json"];

impl AgentsStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Client(id) if !AGENT_CLIENTS.contains(&id.as_str()) => Err(format!(
                "agents client must be one of {}, not {id:?}",
                AGENT_CLIENTS.join(", ")
            )),
            Self::Disconnect(label) => text(label, "agents disconnect label"),
            Self::Listed(labels) => labels
                .iter()
                .try_for_each(|label| text(label, "agents listed label")),
            _ => Ok(()),
        }
    }
}

/// One usage statistics gesture, through the messages the notice and the Privacy tab send. Only a
/// launch with explicit usage statistics test eligibility shows either, and only such a launch
/// takes these steps, but for an `await` whose one condition is `edited`, which reads nothing of
/// statistics.
///
/// - `"notice"` waits for the startup claim to settle — its notice on screen, or the claim's answer
///   not to show it — and captures.
/// - `{"answer": "share"}` or `{"answer": "decline"}` presses one of the notice's buttons; Share
///   waits for `usage.set` to answer. The notice must be on screen.
/// - `{"share": true}` turns the Privacy tab's switch on or off and waits for `usage.set`. The
///   sheet must be open at Privacy.
/// - `{"details": true}` opens or closes the Privacy tab's What is sent section.
///
/// Two more exist for a launch's statistics delivery, and only with a test receiver:
///
/// - `{"advance": 660}` moves the statistics worker's clock forward by that many seconds (at most
///   [`MAX_USAGE_ADVANCE_S`]) and wakes it, so a window falls due without real waiting; event times
///   stay real. It captures at once.
/// - `{"await": {"accepted": 1}}` reads `usage.read` again every evidence tick until each condition
///   it names holds, then captures: at least `attempts` batches handed to the transport, at least
///   `accepted` accepted, collection `effective` or not, or, with `edited`, the open photograph at
///   a newer revision than when the step began, which another client's edit brings through the
///   event sync. It fails after `timeout_ms` (default and most [`MAX_USAGE_AWAIT_MS`]). This is
///   how a script waits for what an outside client or the receiver does meanwhile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum UsageStep {
    Notice,
    Answer(NoticeAnswer),
    Share(bool),
    Details(bool),
    Advance(u64),
    Await(UsageAwait),
}

/// The longest one usage `advance` step may move the statistics clock: an hour.
pub const MAX_USAGE_ADVANCE_S: u64 = 3_600;
/// The longest one usage `await` step may wait.
pub const MAX_USAGE_AWAIT_MS: u64 = 30_000;

/// What a usage `await` step waits for; every condition it names must hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageAwait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl UsageAwait {
    /// Whether its one condition is `edited`: it waits for another client's edit of the open
    /// photograph and reads nothing of statistics, so a launch without test eligibility takes it.
    pub fn edited_only(&self) -> bool {
        self.edited
            && self.attempts.is_none()
            && self.accepted.is_none()
            && self.effective.is_none()
    }
}

impl UsageStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Advance(seconds) if !(1..=MAX_USAGE_ADVANCE_S).contains(seconds) => Err(format!(
                "usage advance takes whole seconds from 1 to {MAX_USAGE_ADVANCE_S}"
            )),
            Self::Await(wait) => {
                if wait.attempts.is_none()
                    && wait.accepted.is_none()
                    && wait.effective.is_none()
                    && !wait.edited
                {
                    return Err("usage await needs at least one condition".into());
                }
                match wait.timeout_ms {
                    Some(ms) if !(1..=MAX_USAGE_AWAIT_MS).contains(&ms) => Err(format!(
                        "usage await timeout_ms takes an integer from 1 to {MAX_USAGE_AWAIT_MS}"
                    )),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }
}

/// A scripted device of an `--evidence-devices` run, by the name its fixture gives it:
/// `{"device": {"connect": "X100VI"}}` plugs it in and is captured once Select's Cameras and
/// cards lists it, counted, and, while Select is shown, the connection notice offers it;
/// `{"device": {"disconnect": "X100VI"}}` unplugs it and is captured once its row has left;
/// `{"device": {"copy_all": "/absolute/folder"}}` chooses that folder for the title bar's Copy all
/// to folder…, in place of the native dialog, and is captured once its notice says what it came to.
/// Each frame records the owner's own `device.list` and every call each scripted device served.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceStep {
    Connect(String),
    Disconnect(String),
    CopyAll(std::path::PathBuf),
}

/// One step on automatic updates, spelled `{"update": "offer"}`, `{"update": "check"}` or
/// `{"update": {"notice": "later"}}`:
///
/// - `offer` waits until the update offer is on screen, as a check the update port made at launch
///   brings it through the event sync, then captures; an offer already shown is captured at once.
/// - `check` presses Settings › General's Check now, as the palette's Check for Updates does, and
///   captures once `update.check` has answered.
/// - `notice` presses one of the offer's buttons — `release_notes`, `install`, `download`, `later`
///   or `skip` — and captures once its call has answered; the offer must show that button.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum UpdateStep {
    Offer,
    Check,
    Notice(UpdateButton),
}

/// One of the update offer's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateButton {
    ReleaseNotes,
    Install,
    Download,
    Later,
    Skip,
}

impl UpdateButton {
    /// The name the step and a frame's state use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReleaseNotes => "release_notes",
            Self::Install => "install",
            Self::Download => "download",
            Self::Later => "later",
            Self::Skip => "skip",
        }
    }
}

/// One of the usage statistics notice's two buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeAnswer {
    Share,
    Decline,
}

/// Open the command palette with this query, or open it, run the query and run its first match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaletteStep {
    Query(String),
    Run(String),
}

/// One Export gesture: `{"menu": true}` presses the title bar's Export button, which opens its
/// menu; `{"file": {"name": "a.jpg", "keep_metadata": true}}` exports the displayed entry to that
/// file in the run's evidence directory, the name standing in for the save dialog's answer, and
/// `"reference": true` exports it as the palette's Export reference render… does. The step captures
/// once the export has ended, or, with `"background": true`, once it has started, leaving it to run
/// under the steps after it.
///
/// The Export sheet's gestures, each sent through the message its control sends:
/// `{"sheet": {}}` opens it as `Cmd+E` does (`{"sheet": {"reference": true}}` as the palette's
/// Export reference render… does), and a batch sheet is opened by Select's Export N…;
/// `{"preset": "Print"}` presses a preset card; `{"edit": {...}}` changes settings
/// ([`SheetEdit`]); `{"save_preset": "Name"}` saves the settings as a new preset,
/// `{"update_preset": true}` presses Update "Name"…, `{"delete_preset": "Name"}` chooses Delete on
/// that card's menu; `{"write": {}}` presses Export, capturing once the export ends (or, with
/// `"background": true`, once the Performance section lists it running when the section is open,
/// and once the status bar shows its progress bar when it is not); `{"close": true}` presses
/// Cancel; `{"scroll_end": true}` scrolls its settings to their end, bringing Save to into view.
/// `{"again": {}}` is Export again and `{"with_preset": {"name": "Web"}}` a menu preset row,
/// each captured as `write` is. `{"bar": true}` presses the status bar's export progress,
/// capturing once the Performance section it opens lists the export running.
/// `{"progressed": {"ms": 10000}}` asks nothing of the editor and captures once the status bar's
/// export progress stands above where it stood when the step started, or at `ms`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportStep {
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Menu,
    File(ExportFile),
    Sheet(SheetOpen),
    Preset(String),
    Edit(Box<SheetEdit>),
    SavePreset(String),
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    UpdatePreset,
    DeletePreset(String),
    Write(ExportWrite),
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Close,
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    ScrollEnd,
    Again(ExportWrite),
    WithPreset(PresetWrite),
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Bar,
    Progressed(ExportProgressed),
}

/// Wait for a running export's progress to rise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportProgressed {
    /// The longest the step waits, from its start.
    pub ms: u64,
}

/// Open the Export sheet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetOpen {
    /// As the palette's Export reference render… opens it: its Export sends `reference: true`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reference: bool,
}

/// How an export a step starts is captured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportWrite {
    /// Capture once the export shows running rather than once it ends: listed by the Performance
    /// section when it is open, else as the status bar's progress bar. It runs on under the steps
    /// after this one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

/// Export with preset, by the preset's name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetWrite {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

/// Where the sheet saves to: Original's folder, or Choose… answered in place of the native
/// folder dialog with the run's evidence directory or with a folder by its path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SheetFolder {
    Original,
    Evidence,
    Path(String),
}

/// Changes to the open sheet's settings, each sent as its control sends it, in the order the
/// fields are declared. A field left out is not touched.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetEdit {
    /// `jpeg`, `webp` or `tiff`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// `full`, `long_edge` or `within`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Typed into the long edge, width and height fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_edge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<String>,
    /// Set print size on or off, then the density typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print_size: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimise: Option<bool>,
    /// `full` or `half`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chroma: Option<String>,
    /// Limit file size on or off, then the kilobytes typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_kb: Option<String>,
    /// 8 or 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    /// Sharpen: `none`, `screen`, `matte` or `glossy`, then its amount, `low`, `standard` or
    /// `high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharpen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharpen_amount: Option<String>,
    /// `none`, `copyright`, `no_location` or `all`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<SheetFolder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}

impl SheetEdit {
    fn validate(&self) -> Result<(), String> {
        let one_of = |value: &Option<String>, field: &str, allowed: &[&str]| match value {
            Some(value) if !allowed.contains(&value.as_str()) => {
                Err(format!("export edit {field} takes one of {allowed:?}"))
            }
            _ => Ok(()),
        };
        one_of(&self.format, "format", &["jpeg", "webp", "tiff"])?;
        one_of(&self.size, "size", &["full", "long_edge", "within"])?;
        one_of(&self.chroma, "chroma", &["full", "half"])?;
        one_of(
            &self.sharpen,
            "sharpen",
            &["none", "screen", "matte", "glossy"],
        )?;
        one_of(
            &self.sharpen_amount,
            "sharpen_amount",
            &["low", "standard", "high"],
        )?;
        one_of(
            &self.metadata,
            "metadata",
            &["none", "copyright", "no_location", "all"],
        )?;
        if let Some(SheetFolder::Path(path)) = &self.folder {
            text(path, "export edit folder path")?;
        }
        match self.bit_depth {
            Some(8 | 16) | None => Ok(()),
            Some(_) => Err("export edit bit_depth takes 8 or 16".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportFile {
    /// A file name, without any directory: the export is written beside the run's frames.
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_metadata: bool,
    /// Ask for the reference renderer's export, `export.write`'s `reference: true`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reference: bool,
    /// Capture once the export has started rather than once it has ended: it runs on under the
    /// steps after this one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

impl ExportStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Menu
            | Self::Sheet(_)
            | Self::UpdatePreset
            | Self::Write(_)
            | Self::Close
            | Self::ScrollEnd
            | Self::Again(_)
            | Self::Bar => Ok(()),
            Self::Preset(name) | Self::SavePreset(name) | Self::DeletePreset(name) => {
                text(name, "export preset name")
            }
            Self::WithPreset(write) => text(&write.name, "export preset name"),
            Self::Progressed(progressed) => {
                if (1..=MAX_WAIT_MS).contains(&progressed.ms) {
                    Ok(())
                } else {
                    Err(format!(
                        "export progressed ms takes an integer from 1 to {MAX_WAIT_MS}"
                    ))
                }
            }
            Self::Edit(edit) => edit.validate(),
            Self::File(file) => {
                text(&file.name, "export file name")?;
                let plain = std::path::Path::new(&file.name)
                    .file_name()
                    .is_some_and(|name| name == file.name.as_str());
                if !plain || file.name.contains(['/', '\\']) {
                    return Err("export file name takes a file name, not a path".into());
                }
                Ok(())
            }
        }
    }
}

/// One library preset, by its exact name, and by its group when two groups hold that name. A step
/// that matches no row, or more than one, fails rather than guessing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetPick {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl PresetPick {
    fn validate(&self) -> Result<(), String> {
        text(&self.name, "preset name")?;
        optional_text(self.group.as_deref(), "preset group")
    }
}

/// The theme a `theme` step chooses: by its id, which a built-in theme's is known ahead, or by its
/// name, which an imported theme's id is not. Exactly one is given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemePick {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ThemePick {
    fn validate(&self) -> Result<(), String> {
        match (&self.id, &self.name) {
            (Some(id), None) => text(id, "theme id"),
            (None, Some(name)) => text(name, "theme name"),
            _ => Err("theme takes exactly one of id and name".into()),
        }
    }
}

/// Copy, chooser, paste and selection gestures. Shortcut variants run through the key table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum CopySettingsStep {
    Copy,
    Chooser,
    Check {
        group: String,
        checked: bool,
    },
    None,
    Chosen,
    Paste,
    Previous,
    Confirm,
    Cancel,
    SelectAll,
    /// The filmstrip's Auto Sync button.
    AutoSync,
    Cell {
        index: usize,
        command: bool,
        shift: bool,
    },
    Report,
}
impl CopySettingsStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Check { group, .. } => text(group, "copy settings group"),
            Self::Cell { index, .. } if *index >= 50_000 => {
                Err("copy settings cell must be below 50000".into())
            }
            _ => Ok(()),
        }
    }
}

/// The create form as a script fills it: the name, the group when it is not the default, and the
/// labels of exactly the checkboxes to leave checked, and the identities of the analysis steps to
/// check (`auto-tone`). Without `submit` the form is left open and filled, so its frame shows the
/// form itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetCreateStep {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analysis: Vec<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub groups: Vec<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub submit: bool,
}

impl PresetCreateStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.name, "preset_create name")?;
        optional_text(self.group.as_deref(), "preset_create group")?;
        self.groups
            .iter()
            .try_for_each(|label| text(label, "preset_create groups"))?;
        self.analysis
            .iter()
            .try_for_each(|id| text(id, "preset_create analysis"))
    }
}

/// One gesture on a module's task control or the consent notice: which module, what, and whether
/// its frame waits for the jobs it starts. A module's settings, profiles, secrets, grants and
/// resources are set through `api` steps, as any client sets them.
///
/// On the wire the gesture is one key beside `module` and `wait`:
/// `{"module": M, "consent": "allow", "wait": false}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "CapabilityWire", into = "CapabilityWire")]
pub struct CapabilityStep {
    pub module: String,
    pub action: CapabilityAction,
    /// `false` captures while a job the step started is still running.
    pub wait: bool,
}

/// What a capability step does, each through the message its control sends.
#[derive(Clone, Debug, PartialEq)]
pub enum CapabilityAction {
    /// Press the task control of this task.
    Task(String),
    /// Allow (`true`) or Don't allow on the open consent notice.
    Consent(bool),
    /// Apply the newest task result that declares an apply action.
    Apply,
    /// Capture once every job the desktop tracks for the module has finished.
    Settle,
    /// Press Remove on the Settings sheet Models tab's row that holds this resource.
    Remove(String),
    /// Press Unload now on this model's row of the Models tab's loaded models.
    Unload(String),
    /// Press Download\u{2026} on the Models tab's row that holds this resource, which opens the
    /// setup sheet of the smallest setup holding it.
    Download(String),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityWire {
    module: String,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    wait: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<TaskWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consent: Option<Consent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    apply: Option<True>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settle: Option<True>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remove: Option<ResourceWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unload: Option<ResourceWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download: Option<ResourceWire>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceWire {
    resource: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskWire {
    task: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Consent {
    Allow,
    Deny,
}

/// The gesture keys of a capability step, of which a step takes exactly one.
const CAPABILITY_GESTURES: &str = "task, consent, apply, settle, remove, unload or download";

impl TryFrom<CapabilityWire> for CapabilityStep {
    type Error = String;

    fn try_from(wire: CapabilityWire) -> Result<Self, String> {
        let mut actions = [
            wire.task.map(|task| CapabilityAction::Task(task.task)),
            wire.consent
                .map(|consent| CapabilityAction::Consent(matches!(consent, Consent::Allow))),
            wire.apply.map(|_| CapabilityAction::Apply),
            wire.settle.map(|_| CapabilityAction::Settle),
            wire.remove
                .map(|remove| CapabilityAction::Remove(remove.resource)),
            wire.unload
                .map(|unload| CapabilityAction::Unload(unload.resource)),
            wire.download
                .map(|download| CapabilityAction::Download(download.resource)),
        ]
        .into_iter()
        .flatten();
        let (Some(action), None) = (actions.next(), actions.next()) else {
            return Err(format!(
                "capability takes exactly one of {CAPABILITY_GESTURES}"
            ));
        };
        Ok(Self {
            module: wire.module,
            action,
            wait: wire.wait,
        })
    }
}

impl From<CapabilityStep> for CapabilityWire {
    fn from(step: CapabilityStep) -> Self {
        let mut wire = Self {
            module: step.module,
            wait: step.wait,
            task: None,
            consent: None,
            apply: None,
            settle: None,
            remove: None,
            unload: None,
            download: None,
        };
        match step.action {
            CapabilityAction::Task(task) => wire.task = Some(TaskWire { task }),
            CapabilityAction::Consent(allow) => {
                wire.consent = Some(if allow { Consent::Allow } else { Consent::Deny });
            }
            CapabilityAction::Apply => wire.apply = Some(True),
            CapabilityAction::Settle => wire.settle = Some(True),
            CapabilityAction::Remove(resource) => wire.remove = Some(ResourceWire { resource }),
            CapabilityAction::Unload(resource) => wire.unload = Some(ResourceWire { resource }),
            CapabilityAction::Download(resource) => {
                wire.download = Some(ResourceWire { resource });
            }
        }
        wire
    }
}

impl CapabilityStep {
    fn validate(&self) -> Result<(), String> {
        text(&self.module, "capability module")?;
        match &self.action {
            CapabilityAction::Task(task) => text(task, "capability task"),
            CapabilityAction::Remove(resource) => text(resource, "capability remove resource"),
            CapabilityAction::Unload(resource) => text(resource, "capability unload resource"),
            CapabilityAction::Download(resource) => text(resource, "capability download resource"),
            _ => Ok(()),
        }
    }
}

/// How a script names a mask, a component or a stroke.
///
/// `mask.create-<kind>` assigns the identity, so a script that creates a mask in one step has no
/// identity to write into the next one. The display name the host gave it — `Mask 1`, `Linear 1` —
/// is what a script written before the run can put there instead, resolved against the listing the
/// editor is holding when the step runs; a name that matches nothing, or more than one row, fails
/// the step rather than guessing. A position in the list is the third spelling, for the steps that
/// drive the panel as a pointer does, where the row and not its name is what the gesture means.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "an identity, {\"name\": \"…\"} or a position in the list"
)]
pub enum Reference {
    /// The identity itself, written as a plain string.
    Id(String),
    /// The name the host gave it, written as `{"name": "…"}`.
    Name { name: String },
    /// A position in the list the panel shows, written as a bare integer.
    Index(usize),
}

impl Reference {
    /// A reference by the name the host gave it.
    pub fn name(name: impl Into<String>) -> Self {
        Self::Name { name: name.into() }
    }

    /// A reference read from a request's own parameters, checked as a step's is.
    pub fn from_value(value: Value) -> Result<Self, String> {
        let reference: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        reference.validate()?;
        Ok(reference)
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Id(id) => text(id, "an identity"),
            Self::Name { name } => text(name, "a reference's name"),
            Self::Index(_) => Ok(()),
        }
    }
}

/// The prefix of the method a module's task is started by.
pub const TASK_METHOD_PREFIX: &str = "task.";

/// A job named by the task that started it: the value of an `api` or `agent` step's `job_id`
/// written `{"started_by": "task.generate-proof-patches"}`, which is the job the run's latest step
/// calling that task started. A `task.*` step settles only once its job has ended, so the job a
/// reference names has its result, or its candidates, by the time the step naming it runs. An
/// identity written as a plain string is sent as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobReference {
    pub started_by: String,
}

impl JobReference {
    /// The reference `params` hold in `job_id`, when they hold one rather than an identity; an
    /// error for a `job_id` that is neither, or a reference to a method that is not a task.
    pub fn of(params: &Map<String, Value>) -> Result<Option<Self>, String> {
        let Some(value) = params.get("job_id") else {
            return Ok(None);
        };
        if value.is_string() {
            return Ok(None);
        }
        let reference: Self = serde_json::from_value(value.clone()).map_err(|error| {
            format!("job_id takes an identity or {{\"started_by\": \"task.…\"}}: {error}")
        })?;
        match reference.started_by.strip_prefix(TASK_METHOD_PREFIX) {
            Some(task) if !task.trim().is_empty() => Ok(Some(reference)),
            _ => Err(format!(
                "job_id's started_by names a task method ({TASK_METHOD_PREFIX}…), not {}",
                reference.started_by
            )),
        }
    }
}

fn optional_reference(reference: Option<&Reference>) -> Result<(), String> {
    reference.map_or(Ok(()), Reference::validate)
}

/// What one `mask` step does to the Masks panel or to the shape on the canvas.
///
/// Each verb is one of the panel's own gestures, so a script drives it through exactly the messages
/// a pointer sends and the requests that reach the owner are the panel's own. Geometry travels in
/// normalized content coordinates, which is exactly what the canvas publishes after mapping the
/// pointer through `render.transform`'s affine.
///
/// One verb per step, and one captured frame per step, so a frame is evidence of one thing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MaskStep {
    /// Open one mask, as clicking its row does.
    Select(Reference),
    /// Select one component of the open mask, which shows its number fields and, for a gradient,
    /// rests its handles on the canvas for a `drag`, or clear the selection with `null`. A
    /// gradient's step waits for the content map its handles are drawn and placed by.
    SelectComponent(Option<Reference>),
    /// Put the pointer on that component's row, or take it off the list with `null`. While a row
    /// is hovered the overlay shows that component's own contribution instead of the composed mask.
    Hover(Option<Reference>),
    /// Press one mask's eye, which shows or hides that mask's overlay. Per-client view state: the
    /// mask still applies to the picture either way.
    Eye(Reference),
    /// Open the New mask or the Add component kind menu, as its button does. An `Escape` key step
    /// puts it away again; a kind from it is the `new`, `add` or `paint` step the choice starts.
    Menu(KindMenuStep),
    /// The mode the next Add gesture will use, chosen before the gesture as the Add row does.
    Mode(String),
    /// Begin a gesture that creates a mask whose first component is of this kind.
    New(String),
    /// Begin a gesture that adds a component of this kind to the open mask, in the chosen mode.
    Add(String),
    /// Arm the brush: on nothing, which paints a new mask; on the open mask, which puts a further
    /// brush on it in the chosen mode; or on one component, which appends to that brush.
    Paint(PaintStep),
    /// One change to the brush the next stroke will be drawn with.
    Brush(BrushStep),
    /// Paint one stroke into the open gesture: a press, a move per position and, unless the step
    /// says to leave it down, a release that commits it as **one** history entry.
    Stroke {
        points: Vec<[f64; 2]>,
        #[serde(default = "yes")]
        release: bool,
        /// Send one position per this many milliseconds, in real time, instead of the whole path in
        /// one update, which is what a **latency** measurement needs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interval_ms: Option<u64>,
        /// Wait for each position's own drafted frame to reach the screen before sending the next
        /// one, instead of trusting `interval_ms` alone to outrun the render pipeline. A host under
        /// load can take longer than the interval to answer a position, and every later position
        /// then supersedes the one before it reaches the screen — a latency measurement that
        /// depends on at least one paired frame needs this held to true rather than assumed.
        /// Rejected without `interval_ms`, since it paces nothing on its own.
        #[serde(default, skip_serializing_if = "is_false")]
        settle_between: bool,
    },
    /// A whole shape drawn in one stroke: the press at `from`, the pointer at `to`. The pointer is
    /// still down afterwards, exactly as it is mid-drag, so the release that commits it is a step of
    /// its own.
    Sweep { from: [f64; 2], to: [f64; 2] },
    /// The pointer lifted, which commits a gradient's drag as one history entry. A release that
    /// placed nothing sends nothing.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Release,
    /// A press on one drawn handle, the points it is dragged through, and its release: the open
    /// gesture's handle, or the selected gradient's resting one, whose release commits the drag
    /// as one history entry.
    Drag {
        handle: DragHandle,
        points: Vec<[f64; 2]>,
        /// Leave the pointer down after the last point, so the drag's drafted frames are captured
        /// while it is held; an `apply` commits it, or a later drag continues it.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        release: bool,
    },
    /// The draft bar's Done: commit a drag still held down as one history entry, or put the tool in
    /// hand down.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Apply,
    /// Discard the open gesture.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Cancel,
    /// The Changed elsewhere notice's Reapply, retaining the stroke or shape while obtaining the
    /// current entry's pointer map before another canvas input.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Reapply,
    /// One component row's own list edit, on the row it names rather than on whichever component
    /// happens to be selected.
    Row(MaskRow),
    /// Enter or leave the host's own canvas pick for the selected component's kind, which is what
    /// the panel's Pick button does.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Pick,
    /// Open the selected component's help sheet, as the help button beside its Pick does. An
    /// `Escape` or `Return` key step puts it away again.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Help,
    /// Object picking: choose Masks › Object, pick with whichever tool is picking (Masks › Object
    /// or Corrections › Object), or recompute or keep a model component.
    Object(ObjectStep),
}

impl MaskStep {
    /// A stroke through `points`, sent in one update and released unless `release` is false.
    pub fn stroke(points: impl Into<Vec<[f64; 2]>>, release: bool) -> Self {
        Self::Stroke {
            points: points.into(),
            release,
            interval_ms: None,
            settle_between: false,
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Select(reference) | Self::Eye(reference) => reference.validate(),
            Self::Menu(_) => Ok(()),
            Self::SelectComponent(reference) | Self::Hover(reference) => {
                optional_reference(reference.as_ref())
            }
            Self::Mode(word) => text(word, "mask mode"),
            Self::New(kind) | Self::Add(kind) => text(kind, "a mask component kind"),
            Self::Paint(PaintStep::Component(reference)) => reference.validate(),
            Self::Paint(_) => Ok(()),
            Self::Brush(brush) => brush.validate(),
            Self::Stroke {
                points,
                interval_ms,
                settle_between,
                ..
            } => {
                if points.is_empty() {
                    return Err("mask stroke needs at least one point".into());
                }
                points
                    .iter()
                    .try_for_each(|point| content_point(*point, "mask stroke point"))?;
                positive(*interval_ms, "mask stroke interval_ms")?;
                if *settle_between && interval_ms.is_none() {
                    return Err("mask stroke settle_between needs interval_ms".into());
                }
                Ok(())
            }
            Self::Sweep { from, to } => {
                content_point(*from, "mask sweep from")?;
                content_point(*to, "mask sweep to")
            }
            Self::Drag { points, .. } => {
                if points.is_empty() {
                    return Err("mask drag needs at least one point".into());
                }
                points
                    .iter()
                    .try_for_each(|point| content_point(*point, "mask drag point"))
            }
            Self::Row(row) => row.validate(),
            Self::Object(step) => step.validate(),
            Self::Release
            | Self::Apply
            | Self::Cancel
            | Self::Reapply
            | Self::Pick
            | Self::Help => Ok(()),
        }
    }
}

/// One Masks › Object gesture (`docs/design/ai-tools-workspace.md`, "Object in the Masks panel"):
/// the Select group's Object… from a kind menu, a gesture on the photograph while it picks, or a
/// model row's Recompute or Keep. Each is the message its menu item, canvas, key or button sends.
///
/// On the wire: `{"object": {"choose": "new-mask"}}`, `{"object": {"click": [x, y]}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ObjectStep {
    /// Object… from the New mask or the Add component menu: enters picking with the object finder
    /// installed, and opens its setup sheet without.
    Choose(KindMenuStep),
    /// The pointer over the photograph at that position with no button down, or off it with
    /// `null`: the object under it is outlined once its pick answers.
    Hover(Option<[f64; 2]>),
    /// A press and its release at one position: a click, which selects the outlined object.
    Click([f64; 2]),
    /// A click with `⇧` held: Corrections › Object adds the outlined object to its selection.
    ShiftClick([f64; 2]),
    /// A click with `⌥` held: Corrections › Object takes the selected object there away.
    AltClick([f64; 2]),
    /// A press, a move through each position and a release: a loose drag, whose stroke the picker
    /// decides One, Several or Nothing about.
    Drag(Vec<[f64; 2]>),
    /// A press on the numbered pin, counted from 1.
    Pin(usize),
    /// Use N, as Return does while pins are up.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Use,
    /// Escape while picking.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Escape,
    /// Return while picking with no pins up: Corrections › Object hands a stroke that found nothing
    /// to Remove, or generates.
    #[serde(deserialize_with = "only_true", serialize_with = "write_true")]
    Done,
    /// Recompute on that model component's row.
    Recompute(Reference),
    /// Keep on that model component's row.
    Keep(Reference),
}

impl ObjectStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Hover(Some(point))
            | Self::Click(point)
            | Self::ShiftClick(point)
            | Self::AltClick(point) => content_point(*point, "object point"),
            Self::Drag(points) => {
                if points.len() < 2 {
                    return Err("an object drag needs at least two points".into());
                }
                points
                    .iter()
                    .try_for_each(|point| content_point(*point, "object drag point"))
            }
            Self::Pin(number) if *number == 0 => Err("object pins are counted from 1".into()),
            Self::Recompute(reference) | Self::Keep(reference) => reference.validate(),
            _ => Ok(()),
        }
    }
}

/// One drawn handle of a gesture's figure, by the name the design draws it under. The create
/// gesture's own grab is not among them: it is not drawn, and a sweep is how a script uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DragHandle {
    #[serde(rename = "start")]
    Start,
    #[serde(rename = "middle")]
    Middle,
    #[serde(rename = "end")]
    End,
    #[serde(rename = "centre")]
    Centre,
    #[serde(rename = "radius+x")]
    RadiusPlusX,
    #[serde(rename = "radius-x")]
    RadiusMinusX,
    #[serde(rename = "radius+y")]
    RadiusPlusY,
    #[serde(rename = "radius-y")]
    RadiusMinusY,
    #[serde(rename = "rotation")]
    Rotation,
    #[serde(rename = "feather")]
    Feather,
}

/// Which of the Masks panel's two kind menus a `menu` step opens: `"new-mask"` or
/// `"add-component"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KindMenuStep {
    /// The New mask menu: a kind chosen from it becomes a new mask's first component.
    NewMask,
    /// The Add component menu under the open mask: a kind chosen from it is added in the chosen
    /// mode.
    AddComponent,
}

/// What the next stroke will land on, named before the gesture rather than guessed from where the
/// pointer went down: `"new-mask"`, `"new-brush"` or `{"component": REF}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PaintStep {
    /// A new mask whose first component is an add brush.
    NewMask,
    /// A further brush on the open mask, in the mode the Add row has chosen.
    NewBrush,
    /// Another stroke on that component of the open mask.
    Component(Reference),
}

/// One change to the brush, each field named exactly as `mask.add-stroke` declares it. A script sets
/// what it means to set rather than counting key presses, and the held modifier is its own field
/// because it is a hold and not a latch.
///
/// There is no density: it would make coverage depend on stamp spacing and therefore on
/// resolution. Flow is the per-stroke amount, and a script naming a density is refused as an
/// unknown field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrushStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feather: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erase: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erase_held: Option<bool>,
    /// Hold the next stroke to the colour under the brush where it begins. The script sets the flag
    /// and never a colour: the host reads the pixel the masked operation receives at the stroke's
    /// first position, exactly as it does for a pointer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_to_colour: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour_refine: Option<f64>,
    /// `[FIELD, STEPS]`: move one declared field by that many of its own declared steps, which is
    /// what a bracket key does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge: Option<(String, f64)>,
}

impl BrushStep {
    fn validate(&self) -> Result<(), String> {
        if *self == Self::default() {
            return Err(
                "mask brush takes size, feather, flow, erase, erase_held, limit_to_colour, \
                 colour_refine or nudge: [FIELD, STEPS]"
                    .into(),
            );
        }
        if let Some((field, _)) = &self.nudge {
            text(field, "mask brush nudge field")?;
        }
        Ok(())
    }
}

/// One component row's control, by the row it belongs to and the one value it changes:
/// `{"component": REF, "mode": "subtract"}`, or `"invert": true`, `"index": N`, `"delete": true` or
/// `"delete_stroke": REF`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RowWire", into = "RowWire")]
pub struct MaskRow {
    pub component: Reference,
    pub edit: RowStep,
}

/// What one component row's control does, before its row is resolved to an identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowStep {
    Mode(String),
    Invert(bool),
    Move(usize),
    Delete,
    /// Remove one of this component's strokes, named the same three ways every other object in a
    /// script is: its content address, the label the row shows — `Stroke 1` — or its position in
    /// the list.
    DeleteStroke(Reference),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowWire {
    component: Reference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invert: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete: Option<True>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete_stroke: Option<Reference>,
}

impl TryFrom<RowWire> for MaskRow {
    type Error = String;

    fn try_from(wire: RowWire) -> Result<Self, String> {
        let edits = [
            wire.mode.map(RowStep::Mode),
            wire.invert.map(RowStep::Invert),
            wire.index.map(RowStep::Move),
            wire.delete.map(|True| RowStep::Delete),
            wire.delete_stroke.map(RowStep::DeleteStroke),
        ];
        let mut edits = edits.into_iter().flatten();
        match (edits.next(), edits.next()) {
            (Some(edit), None) => Ok(Self {
                component: wire.component,
                edit,
            }),
            _ => Err(
                "mask row takes a component and one of mode, invert, index, delete or delete_stroke"
                    .into(),
            ),
        }
    }
}

impl From<MaskRow> for RowWire {
    fn from(row: MaskRow) -> Self {
        let mut wire = Self {
            component: row.component,
            mode: None,
            invert: None,
            index: None,
            delete: None,
            delete_stroke: None,
        };
        match row.edit {
            RowStep::Mode(mode) => wire.mode = Some(mode),
            RowStep::Invert(invert) => wire.invert = Some(invert),
            RowStep::Move(index) => wire.index = Some(index),
            RowStep::Delete => wire.delete = Some(True),
            RowStep::DeleteStroke(stroke) => wire.delete_stroke = Some(stroke),
        }
        wire
    }
}

impl MaskRow {
    fn validate(&self) -> Result<(), String> {
        self.component.validate()?;
        match &self.edit {
            RowStep::Mode(mode) => text(mode, "mask row mode"),
            RowStep::DeleteStroke(stroke) => stroke.validate(),
            _ => Ok(()),
        }
    }
}

/// The most view positions one `agent_pick` names.
pub const MAX_AGENT_PICKS: usize = 64;

/// One gesture on the Select workspace, each sent through the message the control or the key table
/// sends, and captured once nothing Select asked the owner for is still in flight.
///
/// `{"switch": "select"}` presses the title bar's workspace switch. `{"source": "All photographs"}`
/// presses the On disk or Catalog row showing that name. `{"arrow":
/// {"direction": "right", "extend": true}}` presses an arrow key through the key table, Shift held
/// when `extend`. `{"choose": {"menu": "group", "item": "Day"}}` opens a chip's or the sort's menu
/// and chooses the item labelled so, or presses a pick segment (`pick`). `{"click": {"position":
/// 5, "shift": true}}` presses the grid cell showing that view position. `{"agent_pick":
/// {"positions": [5]}}` has a second client registered on the same owner pick the files at those
/// view positions with `pick.set` (`"picked": false` clears them); the step waits until the
/// desktop has evaluated its view again, which it learns of only through its own event sync.
/// `{"folder": "/path"}` browses that folder on disk as Browse a folder… does, bypassing only the
/// native dialog: the index lane reads it and the step waits until it is viewed. `{"library":
/// "undo"}` presses `Cmd+Z` (`"redo"`: `Shift+Cmd+Z`) through the key table: library undo or redo
/// of the desktop's own changes. `{"pick_all": {"position": 12}}` presses the Pick all action of
/// the bracket holding that view position. `P` itself is a `key` step. Each waits until the view
/// the change made stale has been evaluated again. `{"add_folder": "/path"}` adds that folder to the
/// indexed folders as Add a folder… does, bypassing only the native dialog, and waits until its
/// listing has ended and the indexed folders have been read again.
///
/// Long-running work: `{"first_look": "/path"}` browses that folder the same way and waits, while
/// its first look is still being read, until the view shows its progress sheet. `"continue_in_background"`
/// presses the sheet's Continue in background and waits until the sheet is gone with its job still
/// in the status bar and in the Performance section as a row that can be cancelled.
/// `"cancel_work"` presses Cancel on the Performance section's first such row and waits until the
/// job has ended on the activity board, the view that waited on it has heard, and the section has
/// read the board again.
///
/// HDR merges: `{"merge": {"position": 0}}` presses the Merge HDR action of the bracket holding
/// that view position, as its header does. It opens the merge preview sheet and is captured once
/// the sheet draws the preview's revision, its picture decoded, or fails with the sheet's refusal.
/// With `"last_settings": true` it is ⌥-clicked: the merge starts at once with the last HDR
/// merge's settings, and it is captured once the merge's pending row shows the job's first
/// progress, or fails with the reason when the merge is refused or has already ended.
/// `{"merge_menu": 3}` right-clicks the grid cell showing that view position, as the grid does:
/// over a selection of frames it opens the selection's merge menu, which plans each kind it offers
/// at once, and is captured once every plan has answered. `{"merge_choose": {"kind":
/// "panorama"}}` (or `"hdr"`) presses that kind's Merge item on the open menu, or fails with the
/// reason it is disabled; it is captured as a header's Merge HDR is, the sheet drawing its
/// preview, and with `"last_settings": true` it is pressed with ⌥ held, merging at once with the
/// kind's remembered settings.
/// `{"merge_preview": {"alignment": "off"}}` (`"deghost"`, each `"auto"` or `"off"`) changes the
/// open sheet's setting and is captured once the revision of the new settings is drawn;
/// `{"merge_preview": {"boundary_warp": 60}}` drags a panorama's Boundary Warp to that amount and
/// lets it go, captured the same way;
/// `{"merge_preview": {"overlay": true}}` turns Show deghost overlay on or off, and
/// `{"merge_preview": {"frame_outlines": true}}` and `{"merge_preview": {"crop_coverage": true}}`
/// a panorama's Frame outlines and Crop and coverage, each captured at once;
/// `{"merge_preview": "merge"}` presses the sheet's Merge and is captured as a header's ⌥-click
/// is; `{"merge_preview": "cancel"}` presses Cancel and is captured once the sheet is gone and its
/// preview closed. `"merged"` is captured once the merge this
/// desktop started has ended ready and the view it read again holds its result, selected, with
/// nothing Select asked for still in flight, its previews among it; a failed
/// or cancelled merge fails it with the row's words.
///
/// `"introduction"` presses the title bar's ?, which shows the Select introduction again, and is
/// captured at once; it fails while Select is not shown or the sheet is already open. Return and
/// Escape close it through `key` steps.
///
/// `{"notice": "browse"}` presses the connection notice's Browse, which reads the card or device
/// it offers and views it, and is captured once Select has settled on that view; `{"notice":
/// "not_now"}` presses Not now and is captured once the notice is gone. Either fails while no
/// notice is shown, and Browse while the notice offers none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SelectStep {
    Switch(SelectWorkspace),
    Source(String),
    Folder(String),
    Arrow {
        direction: ArrowKey,
        #[serde(default, skip_serializing_if = "is_false")]
        extend: bool,
    },
    Choose {
        menu: SelectMenu,
        item: String,
    },
    Click {
        position: u32,
        #[serde(default, skip_serializing_if = "is_false")]
        shift: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        command: bool,
    },
    AgentPick {
        positions: Vec<u32>,
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        picked: bool,
    },
    Library(LibraryKey),
    PickAll {
        position: u32,
    },
    FirstLook(String),
    ContinueInBackground,
    CancelWork,
    AddFolder(String),
    Merge {
        position: u32,
        #[serde(default, skip_serializing_if = "is_false")]
        last_settings: bool,
    },
    MergeMenu(u32),
    MergeChoose {
        kind: MergeChoice,
        #[serde(default, skip_serializing_if = "is_false")]
        last_settings: bool,
    },
    MergePreview(MergePreviewStep),
    Merged,
    Introduction,
    Notice(NoticeButton),
}

/// A button of the connection notice a card or a camera connected while Select was shown gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeButton {
    Browse,
    NotNow,
}

/// The kind of merge a `merge_choose` step presses on the selection's merge menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeChoice {
    Hdr,
    Panorama,
}

/// The most a panorama's Boundary Warp is dragged to.
pub const MAX_BOUNDARY_WARP: u8 = 100;

/// A gesture on the open merge preview sheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MergePreviewStep {
    Alignment(MergeToggle),
    Deghost(MergeToggle),
    BoundaryWarp(u8),
    Overlay(bool),
    FrameOutlines(bool),
    CropCoverage(bool),
    Merge,
    Cancel,
}

/// Alignment's or deghosting's choice on the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeToggle {
    Auto,
    Off,
}

/// Library undo or redo, as `Cmd+Z` and `Shift+Cmd+Z` press them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryKey {
    Undo,
    Redo,
}

/// A workspace the switch shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectWorkspace {
    Select,
    Develop,
}

/// An arrow key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrowKey {
    Left,
    Right,
    Up,
    Down,
}

/// What a `choose` step chooses from: the pick segments, or the Camera, Kind or Group chip's menu,
/// or the floating strip's sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectMenu {
    Pick,
    Camera,
    Kind,
    Group,
    Sort,
}

impl SelectStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Source(name) => text(name, "select source"),
            Self::Folder(path) => text(path, "select folder"),
            Self::FirstLook(path) => text(path, "select first_look"),
            Self::AddFolder(path) => text(path, "select add_folder"),
            Self::Choose { item, .. } => text(item, "select choose item"),
            Self::AgentPick { positions, .. } => {
                if positions.is_empty() || positions.len() > MAX_AGENT_PICKS {
                    return Err(format!(
                        "select agent_pick names 1 to {MAX_AGENT_PICKS} positions"
                    ));
                }
                Ok(())
            }
            Self::MergePreview(MergePreviewStep::BoundaryWarp(amount))
                if *amount > MAX_BOUNDARY_WARP =>
            {
                Err(format!(
                    "select merge_preview boundary_warp takes an integer from 0 to {MAX_BOUNDARY_WARP}"
                ))
            }
            Self::Switch(_)
            | Self::Arrow { .. }
            | Self::Click { .. }
            | Self::Library(_)
            | Self::PickAll { .. }
            | Self::ContinueInBackground
            | Self::CancelWork
            | Self::Merge { .. }
            | Self::MergeMenu(_)
            | Self::MergeChoose { .. }
            | Self::MergePreview(_)
            | Self::Merged
            | Self::Introduction
            | Self::Notice(_) => Ok(()),
        }
    }
}

/// The most presses one loupe `arrows` step sends.
pub const MAX_LOUPE_ARROWS: u32 = 240;

/// One gesture on the Select workspace's loupe that its timing needs, beside the `select` and `key`
/// steps that open it and step it.
///
/// `{"arrows": {"direction": "right", "count": 30, "interval_ms": 30}}` waits until the loupe's
/// look-ahead is warm — every frame it wants, the one on screen and the ones ahead, decoded at the
/// size it is drawn at, or with nothing more to wait for — then presses the arrow `count` times
/// through the key table, `interval_ms` apart, the first a press and the rest the key's repeats as
/// a held key sends them, and is captured once Select has nothing in flight after the last. One
/// press takes no interval. `{"pointer": [0.25, 0.3]}` moves the pointer over the loupe's picture
/// to those fractions of it, as the pointer does, and is captured once Select has nothing in
/// flight: with the focus check on, once the region under the pointer has landed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LoupeStep {
    Arrows(LoupeArrows),
    Pointer([f32; 2]),
}

/// A loupe `arrows` step: which arrow, how many presses and how far apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoupeArrows {
    pub direction: ArrowKey,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
}

impl LoupeStep {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Arrows(arrows) => {
                if !(1..=MAX_LOUPE_ARROWS).contains(&arrows.count) {
                    return Err(format!(
                        "loupe arrows count takes an integer from 1 to {MAX_LOUPE_ARROWS}"
                    ));
                }
                match (arrows.count, arrows.interval_ms) {
                    (1, None) => Ok(()),
                    (1, Some(_)) => Err("one loupe arrow press takes no interval_ms".into()),
                    (_, Some(interval)) if (1..=1000).contains(&interval) => Ok(()),
                    _ => Err(
                        "loupe arrows of more than one press need interval_ms from 1 to 1000"
                            .into(),
                    ),
                }
            }
            Self::Pointer([x, y]) => {
                unit(f64::from(*x), "loupe pointer x")?;
                unit(f64::from(*y), "loupe pointer y")
            }
        }
    }
}

/// The most display frames one `grid_scroll` step scrolls for.
pub const MAX_GRID_SCROLL_FRAMES: u32 = 1000;

/// `{"px_per_frame": 60, "frames": 240}` scrolls the Select grid down by `px_per_frame` logical
/// pixels on each of the next `frames` display frames (1 to 1000), sending the offset the grid's
/// scrollable publishes, as a steady trackpad scroll does, and is captured once Select has nothing
/// in flight after the last, or after the frame that reached the end of the grid.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridScrollStep {
    pub px_per_frame: f32,
    pub frames: u32,
}

impl GridScrollStep {
    fn validate(&self) -> Result<(), String> {
        if !(self.px_per_frame.is_finite() && (1.0..=2000.0).contains(&self.px_per_frame)) {
            return Err("grid_scroll px_per_frame takes a number from 1 to 2000".into());
        }
        if !(1..=MAX_GRID_SCROLL_FRAMES).contains(&self.frames) {
            return Err(format!(
                "grid_scroll frames takes an integer from 1 to {MAX_GRID_SCROLL_FRAMES}"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

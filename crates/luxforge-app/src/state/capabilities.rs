//! Module capabilities as the desktop knows them, and the models its tools panel, the consent
//! notice and evidence are derived from. Everything here is plain data: the owner's own answers
//! (`module.settings.read`, `module.status`, `job.read`, a `consent-required` failure) and the
//! text a person is typing into a setting. Nothing here calls the owner, and nothing decides what
//! the host accepts: every value is validated by the core when it is sent.
//!
//! The block is generated from the descriptor, so any module that declares settings, resources or
//! tasks gets the same surface: one row per resource, a settings form of the module-level fields
//! drawn with the tool panel's own control kinds, and one status line; a fill module's models are
//! not drawn here but as its setup in the Corrections band ([`crate::state::fill_setup`]). What it does not draw — provider
//! profiles, secrets, grants — is reached through the `module.*` methods every client calls.
use crate::state::{
    Inputs,
    canvas::{Notice, NoticeAction, NoticeIcon, NoticeTone},
    fill_setup::{self, SetupModel},
    number::{NumberSpec, number_text},
    settings::{resource_offered, task_offered},
};
use luxforge_core::{
    AssetId, Control, EditorState, ModuleDescriptor, ParameterKind,
    capabilities::{
        consent::Disclosure,
        descriptor::{AdapterCost, CapabilityKind, ResourceDescriptor, TaskDescriptor},
        grants::{GrantKind, PermissionCounts},
        resources::{ResourceRow, ResourceState},
        settings::{FieldRead, ProfileStatus, SettingsRead, SettingsState},
        setups::{SetupDisclosure, SetupRow},
    },
    flags::FlagList,
    jobs::{JobRecord, JobStatus},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The most jobs one module's state keeps; finished ones go first.
const MAX_TRACKED: usize = 16;

/// A module the capability surface applies to: it declares settings, resources or tasks.
pub(crate) fn declares(module: &ModuleDescriptor) -> bool {
    module.settings.is_some() || !module.resources.is_empty() || !module.tasks.is_empty()
}

/// A module the desktop draws a capability block for: it declares settings, or a resource or task
/// that is not behind an experiment flag that is off. A module whose every resource and task waits
/// on such a flag shows nothing until it is on.
pub(crate) fn declares_offered(module: &ModuleDescriptor, flags: Option<&FlagList>) -> bool {
    module.settings.is_some()
        || module
            .resources
            .iter()
            .any(|resource| resource_offered(flags, resource))
        || module.tasks.iter().any(|task| task_offered(flags, task))
}

/// `module.status` as the desktop reads it: every declared resource, how many grants and denials
/// are recorded, and the module's recent jobs; for a module that holds models, its resident set
/// and this machine's memory. The settings are read in full through `module.settings.read`
/// instead.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct ModuleStatus {
    #[serde(default)]
    pub(crate) resources: Vec<ResourceRow>,
    /// Every setup the module declares, with its state ([`crate::state::fill_setup`]).
    #[serde(default)]
    pub(crate) setups: Vec<SetupRow>,
    #[serde(default)]
    pub(crate) permissions: PermissionCounts,
    #[serde(default)]
    pub(crate) jobs: Vec<JobRecord>,
    /// A fill module's tiers (`fill_tiers`): whether each is offered now and why not, and its
    /// models' files ([`crate::state::remove`]). Empty for every other module.
    #[serde(default)]
    pub(crate) fill_tiers: Vec<crate::state::remove::FillTier>,
    #[serde(default)]
    pub(crate) runtime: Option<RuntimeStatus>,
    #[serde(default)]
    pub(crate) machine: Option<MachineStatus>,
}

/// `module.status`'s `runtime`: the host's resident set as this module holds it, and the bytes
/// every module's loaded models hold against the host's budget.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub(crate) struct RuntimeStatus {
    #[serde(default)]
    pub(crate) held_bytes: u64,
    #[serde(default)]
    pub(crate) budget_bytes: u64,
    /// The host has a runtime to load models with.
    #[serde(default)]
    pub(crate) available: bool,
    #[serde(default)]
    pub(crate) models: Vec<ResidentModel>,
}

/// One of the module's models that is loaded or loading.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct ResidentModel {
    pub(crate) resource_id: String,
    /// `loaded` or `loading`.
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) resident_bytes: u64,
    #[serde(default)]
    pub(crate) placement: Option<luxforge_core::inference::Placement>,
    #[serde(default)]
    pub(crate) in_use: bool,
}

/// `module.status`'s `machine`: this machine's memory as the host was told it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub(crate) struct MachineStatus {
    #[serde(default)]
    pub(crate) memory_bytes: Option<u64>,
}

/// `error.data.consent` of a `consent-required` failure: the scope a grant would cover, exactly as
/// the core named it, and what the person is told before deciding.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Consent {
    pub(crate) module_id: String,
    pub(crate) capability: String,
    pub(crate) kind: GrantKind,
    /// Kept as the core sent it, so Allow grants exactly this scope and nothing wider.
    pub(crate) scope: Value,
    pub(crate) disclosure: Disclosure,
    #[serde(default)]
    pub(crate) denied: bool,
}

/// `error.data.consent` of a `consent-required` refusal of `module.setup.install`: every grant
/// the setup still needs, each scope exactly as the core named it, and the disclosure summed over
/// the missing parts that the setup sheet states.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct SetupConsent {
    pub(crate) module_id: String,
    pub(crate) setup: String,
    pub(crate) grants: Vec<SetupGrant>,
    pub(crate) disclosure: SetupDisclosure,
    /// A denial of one of the grants is recorded.
    #[serde(default)]
    pub(crate) denied: bool,
}

/// One grant a setup install still needs.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct SetupGrant {
    pub(crate) capability: String,
    /// Kept as the core sent it, so Download grants exactly this scope and nothing wider.
    pub(crate) scope: Value,
    #[serde(default)]
    pub(crate) denied: bool,
}

impl SetupConsent {
    /// The requests the sheet's Download (`allow`) or Not now sends, in order, exactly as Copy as
    /// JSON request copies them: a grant or a denial of each scope, then, after Download, the
    /// setup install asked again. `mutation` makes each envelope.
    pub(crate) fn requests(&self, allow: bool, mut mutation: impl FnMut() -> Value) -> Vec<Value> {
        let method = if allow {
            luxforge_core::capabilities::grants::GRANT
        } else {
            luxforge_core::capabilities::grants::DENY
        };
        let mut requests: Vec<Value> = self
            .grants
            .iter()
            .map(|grant| {
                json!({"method": method, "params": {
                    "module_id": self.module_id, "capability": grant.capability,
                    "scope": grant.scope, "mutation": mutation(),
                }})
            })
            .collect();
        if allow {
            requests.extend(
                fill_setup::SetupAction::Install {
                    module_id: self.module_id.clone(),
                    setup: self.setup.clone(),
                }
                .requests(mutation),
            );
        }
        requests
    }
}

/// One operation the desktop asks the owner for, as plain data: the app layer turns it into the
/// owner requests an independent JSON client sends. A settings write carries the settings
/// revision it was made against, so a stale one is refused as a conflict rather than applied.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Operation {
    /// Read the module's settings and status.
    Load,
    /// Read the module's status alone.
    Refresh,
    /// Write one module-level setting.
    Set {
        field: String,
        value: Value,
        revision: u64,
    },
    Install {
        resource: String,
    },
    Remove {
        resource: String,
    },
    /// Release one loaded model of the module at once: `module.runtime.unload`.
    Unload {
        resource: String,
    },
    Cancel {
        job: String,
    },
    /// Install what a setup lacks: `module.setup.install`.
    InstallSetup {
        setup: String,
    },
    /// Stop each of these jobs, a setup's installs: one `job.cancel` each.
    CancelJobs {
        jobs: Vec<String>,
    },
    /// Remove each of these resources, a Models tab part's: one `module.resource.remove` each.
    RemoveResources {
        resources: Vec<String>,
    },
    RunTask {
        task: String,
        asset: Option<AssetId>,
        profile: Option<String>,
    },
    /// The person's answer to a consent notice: Allow grants exactly the scope and retries the
    /// operation that was refused, once; Don't allow records the denial.
    Consent {
        allow: bool,
        consent: Box<Consent>,
        retry: Option<Box<Operation>>,
    },
    /// The person's answer to the setup sheet: Download grants every scope and asks for the setup
    /// again, once; Not now denies each.
    SetupConsent {
        allow: bool,
        consent: Box<SetupConsent>,
    },
}

impl Operation {
    /// A short name for events and evidence; never a value.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Refresh => "refresh",
            Self::Set { .. } => "set",
            Self::Install { .. } => "install",
            Self::Remove { .. } => "remove",
            Self::Unload { .. } => "unload",
            Self::Cancel { .. } => "cancel",
            Self::InstallSetup { .. } => "install-setup",
            Self::CancelJobs { .. } => "cancel-setup",
            Self::RemoveResources { .. } => "remove-part",
            Self::RunTask { .. } => "task",
            Self::Consent { allow: true, .. } | Self::SetupConsent { allow: true, .. } => "allow",
            Self::Consent { allow: false, .. } | Self::SetupConsent { allow: false, .. } => "deny",
        }
    }
}

/// Where one run of a task has got to. A run belongs to the asset it was started for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TaskPhase {
    /// A one-step control's task waits for this missing resource, which is being asked for or
    /// downloaded, and runs once it is installed.
    Installing(String),
    /// The request is in flight.
    Requesting,
    /// The core asked for consent; the notice is open.
    Consent,
    /// A job was queued; its progress is the tracked job's.
    Job(String),
    Succeeded {
        job: String,
        artifacts: Vec<String>,
        result: Value,
    },
    Failed {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TaskRun {
    /// The asset the run was for, when the task takes one.
    pub(crate) asset: Option<AssetId>,
    pub(crate) profile: Option<String>,
    pub(crate) phase: TaskPhase,
    /// The result was sent to be applied, which a one-step control does once.
    pub(crate) applied: bool,
}

/// One capability notice the desktop has open: the core's consent request and the operation Allow
/// retries.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenConsent {
    pub(crate) consent: Consent,
    pub(crate) retry: Option<Operation>,
}

/// What the desktop knows about one module's capabilities.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ModuleCapabilities {
    pub(crate) settings: Option<SettingsRead>,
    pub(crate) status: Option<ModuleStatus>,
    /// Text being typed into a setting, by setting id, until it is committed or abandoned.
    pub(crate) edits: BTreeMap<String, String>,
    /// The block's one status line: why the last read or operation failed, or that the settings
    /// changed elsewhere and were read again.
    pub(crate) message: Option<String>,
    /// The capability jobs the desktop started and the module's live ones, oldest first.
    pub(crate) jobs: Vec<JobRecord>,
    /// The newest run of each task, by task id.
    pub(crate) tasks: BTreeMap<String, TaskRun>,
    /// The task last chosen among one-step controls that offer a choice, and the photo whose own
    /// version it stands over until it is made there.
    pub(crate) chosen: Option<(Option<AssetId>, String)>,
    /// Owner requests in flight for this module.
    pub(crate) pending: u32,
    /// The jobs this desktop's last install of each setup queued, by setup, as `(resource, job)`:
    /// what that setup's one bar covers.
    pub(crate) installs: BTreeMap<String, Vec<(String, String)>>,
}

/// The state of a module nothing has been read for yet.
static UNREAD: ModuleCapabilities = ModuleCapabilities {
    settings: None,
    status: None,
    edits: BTreeMap::new(),
    message: None,
    jobs: Vec::new(),
    tasks: BTreeMap::new(),
    chosen: None,
    pending: 0,
    installs: BTreeMap::new(),
};

impl ModuleCapabilities {
    /// Some tracked job is still queued or running.
    pub(crate) fn live(&self) -> bool {
        self.jobs.iter().any(|job| !job.status.is_finished())
    }

    /// Record what the owner said about a job: replace a tracked one, and start tracking one that
    /// is still live or that this desktop started (`started`), whatever its status. At most
    /// [`MAX_TRACKED`] are kept, finished ones going first, oldest first.
    pub(crate) fn track(&mut self, record: JobRecord, started: bool) {
        match self.jobs.iter_mut().find(|job| job.job_id == record.job_id) {
            Some(tracked) => *tracked = record,
            None if started || !record.status.is_finished() => self.jobs.push(record),
            None => return,
        }
        while self.jobs.len() > MAX_TRACKED {
            match self.jobs.iter().position(|job| job.status.is_finished()) {
                Some(oldest) => {
                    self.jobs.remove(oldest);
                }
                None => break,
            }
        }
    }

    /// The settings revision a write is made against.
    pub(crate) fn revision(&self) -> Option<u64> {
        self.settings.as_ref().map(|settings| settings.revision)
    }

    /// The counts `module.status` reported.
    pub(crate) fn permission_counts(&self) -> PermissionCounts {
        self.status
            .as_ref()
            .map(|status| status.permissions)
            .unwrap_or_default()
    }
}

/// Every capability-declaring module the desktop has loaded, and the one consent it asks for: the
/// consent notice or the setup sheet. At most one is open: a second refusal replaces it, because
/// the operation it answers has itself been replaced.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CapabilityStore {
    pub(crate) modules: BTreeMap<String, ModuleCapabilities>,
    pub(crate) consent: Option<OpenConsent>,
    /// The setup sheet's consent, while it is open.
    pub(crate) setup_consent: Option<SetupConsent>,
}

impl CapabilityStore {
    /// A consent notice or the setup sheet is open.
    pub(crate) fn asking(&self) -> bool {
        self.consent.is_some() || self.setup_consent.is_some()
    }

    /// Some tracked job anywhere is still queued or running: the one condition the job reader
    /// exists under.
    pub(crate) fn live(&self) -> bool {
        self.modules.values().any(ModuleCapabilities::live)
    }

    /// Every live job, with its module, in a stable order.
    pub(crate) fn live_jobs(&self) -> Vec<(String, String)> {
        self.modules
            .iter()
            .flat_map(|(module, state)| {
                state
                    .jobs
                    .iter()
                    .filter(|job| !job.status.is_finished())
                    .map(|job| (module.clone(), job.job_id.as_str().to_owned()))
            })
            .collect()
    }

    /// Whether a reader's record for a tracked live job changes nothing the desktop holds: the job
    /// is still queued or running and `record` equals the one `module` already tracks, so
    /// [`ModuleCapabilities::track`] would replace it with itself. A reader's first read of a job
    /// can be one, since a round trip tracked the job just before the reader started. Compared
    /// before the record is applied. An ended job, a job not tracked and any difference (progress
    /// included) answer `false`.
    pub(crate) fn tracks_exactly(&self, module: &str, record: &JobRecord) -> bool {
        !record.status.is_finished()
            && self
                .module(module)
                .jobs
                .iter()
                .find(|held| held.job_id == record.job_id)
                == Some(record)
    }

    /// Display-only progress can replace the latest held record without deriving a hidden UI.
    /// Every lifecycle, partial result, error and subject change still takes the normal route.
    pub(crate) fn only_progress_changed(&self, module: &str, record: &JobRecord) -> bool {
        !record.status.is_finished()
            && self
                .module(module)
                .jobs
                .iter()
                .find(|held| held.job_id == record.job_id)
                .is_some_and(|held| {
                    held.kind == record.kind
                        && held.status == record.status
                        && held.asset_id == record.asset_id
                        && held.module_id == record.module_id
                        && held.resource_id == record.resource_id
                        && held.identity == record.identity
                        && held.result == record.result
                        && held.error == record.error
                        && held.first_open == record.first_open
                        && held.request_id == record.request_id
                })
    }

    /// One module's state, or the state of a module nothing has been read for.
    pub(crate) fn module(&self, module: &str) -> &ModuleCapabilities {
        self.modules.get(module).unwrap_or(&UNREAD)
    }

    /// One module's state, created on first use.
    pub(crate) fn module_mut(&mut self, module: &str) -> &mut ModuleCapabilities {
        self.modules.entry(module.to_owned()).or_default()
    }
}

// ---- models -------------------------------------------------------------------------------------

/// A module's capability block, drawn above its controls.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CapabilityModel {
    pub(crate) module_id: String,
    /// Settings and status have not been read yet.
    pub(crate) loading: bool,
    /// Nothing is in flight for this module, so its buttons may send.
    pub(crate) enabled: bool,
    pub(crate) resources: Vec<ResourceRowModel>,
    /// The module-level settings, each drawn as the tools panel draws a control of its kind.
    pub(crate) fields: Vec<FieldModel>,
    /// The one status line: a failure, a conflict, or settings the module cannot use.
    pub(crate) status_line: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceAction {
    Download,
    Cancel,
    Remove,
}

/// One resource: its title, `v1 · 20 B · Installing 35%`, and the one action its state allows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResourceRowModel {
    pub(crate) id: String,
    pub(crate) title: String,
    /// Version and human size, e.g. `v1 · 20 B`.
    pub(crate) detail: String,
    /// `Not installed`, `Installing 35%`, `Installed` or `Failed: …`.
    pub(crate) state: String,
    pub(crate) progress: Option<f64>,
    pub(crate) action: ResourceAction,
    /// The install job Cancel stops.
    pub(crate) job: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FieldModel {
    pub(crate) field: String,
    /// A stable widget identity, so focus survives a redraw.
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: FieldKindModel,
}

/// A setting as one of the tool panel's control kinds. Secrets and every other kind are set
/// through `module.settings.*`, never drawn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FieldKindModel {
    /// A number or an integer: the formatted value, or the text while it is typed.
    Number {
        display: String,
        typing: Option<String>,
    },
    Toggle {
        on: bool,
    },
    Choice {
        options: Vec<String>,
        selected: Option<usize>,
    },
    /// Text or an endpoint, committed on Enter.
    Text {
        display: String,
        typing: Option<String>,
    },
}

/// The task control a module declares, with the state of its newest run on the open asset.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TaskControl {
    pub(crate) module_id: String,
    pub(crate) task: String,
    pub(crate) label: String,
    pub(crate) runnable: bool,
    pub(crate) reason: Option<String>,
    pub(crate) state: TaskControlState,
    /// Set on a control whose one press does everything the edit needs.
    pub(crate) one_step: Option<OneStep>,
}

/// What a one-step task control shows beside its button.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OneStep {
    /// The photo holds a result, so the section's other controls stand in place of the button.
    pub(crate) applied: bool,
    /// What the press does, and what it downloads first.
    pub(crate) note: String,
}

impl TaskControl {
    /// The photo already holds what a one-step control makes and no run has anything to say, so
    /// the control is not drawn.
    pub(crate) fn settled(&self) -> bool {
        self.one_step.as_ref().is_some_and(|step| step.applied)
            && matches!(
                self.state,
                TaskControlState::Idle | TaskControlState::Succeeded { .. }
            )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TaskControlState {
    Idle,
    Requesting,
    /// Waiting for the person's answer to the consent notice.
    Consent,
    Running {
        text: String,
        /// What is done, for a bar.
        fraction: Option<f64>,
        job: String,
    },
    Succeeded {
        summary: String,
        /// Apply's action and preset, when the task declares one.
        apply: Option<(String, Map<String, Value>)>,
    },
    Failed(String),
}

// ---- derivation ---------------------------------------------------------------------------------

/// The capability block of one module's section, or `None` for a module that declares nothing it
/// covers.
pub(crate) fn section(module: &ModuleDescriptor, inputs: &Inputs<'_>) -> Option<CapabilityModel> {
    let flags = inputs.settings.flags.as_ref();
    if !declares_offered(module, flags) {
        return None;
    }
    let state = inputs.capabilities.module(&module.id);
    // What a one-step control needs it downloads itself, and Settings › Models removes.
    let one_step = one_steps(module).next();
    let held: Vec<&str> = one_steps(module)
        .filter_map(|control| module.task(&control.task))
        .flat_map(|task| task_resources(module, task))
        .collect();
    // The fill module's setup is the Corrections band's: the resources it covers have no row.
    let setup = fill_setup::derive(module, state, flags);
    let covered = |id: &str| {
        setup
            .as_ref()
            .is_some_and(|setup| setup.covers.iter().any(|covered| covered == id))
    };
    let model = CapabilityModel {
        module_id: module.id.clone(),
        loading: state.settings.is_none() && state.status.is_none() && state.message.is_none(),
        enabled: state.pending == 0 && module.is_available(),
        resources: module
            .resources
            .iter()
            .filter(|declared| {
                resource_offered(flags, declared)
                    && !covered(&declared.id)
                    && !held.contains(&declared.id.as_str())
            })
            .map(|declared| resource_row(declared, state))
            .collect(),
        fields: settings_form(module, state),
        status_line: status_line(state),
    };
    // The one-step control says what went wrong itself, so a block with nothing else is not drawn.
    let bare = one_step.is_some() && model.resources.is_empty() && model.fields.is_empty();
    (!bare).then_some(model)
}

/// The one-step task controls a module declares: one, or one for each version it offers.
pub(crate) fn one_steps(
    module: &ModuleDescriptor,
) -> impl Iterator<Item = &luxforge_core::TaskControl> {
    one_steps_in(&module.controls)
}

/// The one-step task controls among `controls`, at any depth.
fn one_steps_in(controls: &[Control]) -> impl Iterator<Item = &luxforge_core::TaskControl> {
    super::control_tree::walk(controls).filter_map(|control| match control {
        Control::Task(task) if task.one_step => Some(task),
        _ => None,
    })
}

/// The switch between the versions a module's one-step tasks make, and the control of the one
/// chosen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TaskChoiceModel {
    /// Each version's task and label.
    pub(crate) options: Vec<(String, String)>,
    pub(crate) selected: usize,
    /// Nothing is being made, so another version can be chosen.
    pub(crate) enabled: bool,
    pub(crate) control: TaskControl,
}

/// The one-step controls of a module that offer a choice, drawn as one; `None` for a module whose
/// controls offer none.
pub(crate) fn task_choice(
    module: &ModuleDescriptor,
    inputs: &Inputs<'_>,
    enabled: bool,
) -> Option<TaskChoiceModel> {
    let controls: Vec<_> = one_steps(module)
        .filter(|control| control.choice.is_some())
        .collect();
    let models: Vec<_> = controls
        .iter()
        .map(|control| task_control(module, control, inputs, enabled))
        .collect();
    let busy = models.iter().position(|model| {
        !matches!(
            model.state,
            TaskControlState::Idle
                | TaskControlState::Succeeded { .. }
                | TaskControlState::Failed(_)
        )
    });
    let asset = inputs.document.state.as_ref().map(|state| &state.asset.id);
    let used = used_choice(module, inputs);
    let chosen = inputs
        .capabilities
        .module(&module.id)
        .chosen
        .as_ref()
        .filter(|(on, _)| used.is_none() || on.as_ref() == asset)
        .and_then(|(_, task)| controls.iter().position(|control| control.task == *task));
    let selected = busy.or(chosen).or(used).unwrap_or(0);
    let control = models.into_iter().nth(selected)?;
    Some(TaskChoiceModel {
        options: controls
            .iter()
            .filter_map(|control| {
                let choice = control.choice.as_ref()?;
                Some((control.task.clone(), choice.label.clone()))
            })
            .collect(),
        selected,
        enabled: enabled && busy.is_none(),
        control,
    })
}

/// Which of the versions a module offers the photo uses, when it holds one.
fn used_choice(module: &ModuleDescriptor, inputs: &Inputs<'_>) -> Option<usize> {
    one_steps(module)
        .filter_map(|control| Some((control, control.choice.as_ref()?)))
        .position(|(control, choice)| {
            holds_result(module, &control.task, inputs)
                && module
                    .task(&control.task)
                    .and_then(|task| task.apply.as_ref())
                    .and_then(|apply| inputs.fields.get(&apply.action, &choice.parameter))
                    .is_some_and(|held| held == choice.option)
        })
}

/// Whether this control stays out of a section whose one-step task the photo holds no result of
/// yet: every control but the task's own and the group that holds it.
pub(crate) fn waits_for_task(
    module: &ModuleDescriptor,
    control: &Control,
    inputs: &Inputs<'_>,
) -> bool {
    !matches!(control, Control::Task(_))
        && one_steps_in(std::slice::from_ref(control)).next().is_none()
        && one_steps(module).next().is_some()
        && !one_steps(module).any(|control| holds_result(module, &control.task, inputs))
}

/// The photo's stored values name a result of `task`.
fn holds_result(module: &ModuleDescriptor, task: &str, inputs: &Inputs<'_>) -> bool {
    module
        .task(task)
        .and_then(|task| task.apply.as_ref())
        .and_then(|apply| inputs.fields.get(&apply.action, &apply.parameter))
        .is_some_and(|held| !held.is_empty())
}

/// The message the last read or operation left, else why the stored settings cannot be used.
fn status_line(state: &ModuleCapabilities) -> Option<String> {
    state.message.clone().or_else(|| {
        let read = state.settings.as_ref()?;
        (read.state == SettingsState::Incompatible).then(|| {
            format!(
                "Incompatible settings: {}",
                read.error.as_deref().unwrap_or("reset them to continue")
            )
        })
    })
}

fn progress_percent(job: Option<&JobRecord>) -> String {
    match job.and_then(|job| job.progress.fraction) {
        Some(fraction) => format!(" {:.0}%", fraction.clamp(0.0, 1.0) * 100.0),
        None => String::new(),
    }
}

/// A tracked job by id, falling back to the status's own record of it.
pub(crate) fn job<'a>(state: &'a ModuleCapabilities, id: &str) -> Option<&'a JobRecord> {
    state
        .jobs
        .iter()
        .find(|job| job.job_id.as_str() == id)
        .or_else(|| {
            state
                .status
                .as_ref()?
                .jobs
                .iter()
                .find(|job| job.job_id.as_str() == id)
        })
}

fn resource_row(declared: &ResourceDescriptor, state: &ModuleCapabilities) -> ResourceRowModel {
    let row = state
        .status
        .as_ref()
        .and_then(|status| status.resources.iter().find(|row| row.id == declared.id));
    let resource_state = row.map_or(ResourceState::NotInstalled, |row| row.state);
    let job_id = row
        .and_then(|row| row.job_id.as_ref())
        .map(|id| id.as_str().to_owned())
        .filter(|_| resource_state == ResourceState::Installing);
    let running = job_id.as_deref().and_then(|id| job(state, id));
    let (text, progress, action) = match resource_state {
        ResourceState::NotInstalled => ("Not installed".into(), None, ResourceAction::Download),
        ResourceState::Installing => (
            format!("Installing{}", progress_percent(running)),
            running.and_then(|job| job.progress.fraction),
            ResourceAction::Cancel,
        ),
        ResourceState::Installed => ("Installed".into(), None, ResourceAction::Remove),
        ResourceState::Failed => (
            match row.and_then(|row| row.error.as_ref()) {
                Some(error) => format!("Failed: {}", error.message),
                None => "Failed".into(),
            },
            None,
            ResourceAction::Download,
        ),
    };
    ResourceRowModel {
        id: declared.id.clone(),
        title: declared.title.clone(),
        detail: resource_detail(&declared.version, declared.total_bytes()),
        state: text,
        progress,
        action,
        job: job_id,
    }
}

/// A resource row's version and size: `v1 · 20 B`. A version that names its files
/// (`klein-4b-q4_0-…`) is too long for the tools panel, so the row gives only the size and
/// Settings › Models shows the version in full.
pub(crate) fn resource_detail(version: &str, bytes: u64) -> String {
    let size = human_bytes(bytes);
    if version.starts_with(|c: char| c.is_ascii_digit()) {
        format!("{} · {size}", version_label(version))
    } else {
        size
    }
}

/// A resource's version as a row shows it: `v1` for a number, and a version that names its files
/// (`klein-4b-q4_0-…`) as it is.
pub(crate) fn version_label(version: &str) -> String {
    if version.starts_with(|c: char| c.is_ascii_digit()) {
        format!("v{version}")
    } else {
        version.to_owned()
    }
}

/// A byte count in the largest unit that keeps it at least one: `20 B`, `1.5 KB`, `2.3 GB`.
pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A stable widget identity for one module-level setting.
fn field_id(module: &str, field: &str) -> String {
    format!("luxforge.setting.{module}.{field}")
}

/// The module-level settings as the tools panel's control kinds, once they have been read. A
/// number reads as a module control's number does, from the same parameter declaration.
fn settings_form(module: &ModuleDescriptor, state: &ModuleCapabilities) -> Vec<FieldModel> {
    let (Some(declared), Some(read)) = (module.settings.as_ref(), state.settings.as_ref()) else {
        return Vec::new();
    };
    declared
        .fields
        .iter()
        .filter_map(|field| {
            let value = match read.fields.get(field.id()) {
                Some(FieldRead::Value { value, .. }) => Some(value),
                _ => None,
            };
            let typing = state.edits.get(field.id()).cloned();
            let kind = match field.kind() {
                ParameterKind::Number { .. } => {
                    let spec = NumberSpec::of(&field.parameter);
                    FieldKindModel::Number {
                        display: value
                            .and_then(Value::as_f64)
                            .map(|value| {
                                spec.map_or_else(|| number_text(value), |spec| spec.format(value))
                            })
                            .unwrap_or_default(),
                        typing,
                    }
                }
                ParameterKind::Integer { .. } => FieldKindModel::Number {
                    display: value
                        .and_then(Value::as_i64)
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    typing,
                },
                ParameterKind::Boolean => FieldKindModel::Toggle {
                    on: value.and_then(Value::as_bool).unwrap_or(false),
                },
                ParameterKind::Enum { options } => FieldKindModel::Choice {
                    selected: value
                        .and_then(Value::as_str)
                        .and_then(|chosen| options.iter().position(|option| option == chosen)),
                    options: options.clone(),
                },
                ParameterKind::String { .. } | ParameterKind::Endpoint { .. } => {
                    FieldKindModel::Text {
                        display: value.and_then(Value::as_str).unwrap_or_default().to_owned(),
                        typing,
                    }
                }
                _ => return None,
            };
            Some(FieldModel {
                field: field.id().to_owned(),
                id: field_id(&module.id, field.id()),
                label: field.label.clone(),
                kind,
            })
        })
        .collect()
}

/// The open asset's current recipe references this artifact.
fn applied(open: Option<&EditorState>, artifact: &str) -> bool {
    open.is_some_and(|open| {
        open.current_entry
            .snapshot
            .recipe
            .layers
            .iter()
            .any(|layer| layer.artifacts.iter().any(|id| id.as_str() == artifact))
    })
}

/// A disclosure line starts with a capital, whatever the module wrote.
pub(crate) fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// The first resource `task` uses that the module's status says is not installed. Its row in the
/// section downloads it, or a one-step control's own press.
pub(crate) fn missing_resource<'a>(
    module: &ModuleDescriptor,
    task: &TaskDescriptor,
    state: &'a ModuleCapabilities,
) -> Option<&'a ResourceRow> {
    let status = state.status.as_ref()?;
    task_resources(module, task)
        .filter_map(|resource| status.resources.iter().find(|row| row.id == *resource))
        .find(|row| row.state != ResourceState::Installed)
}

/// The resources `task` uses through its capabilities.
fn task_resources<'a>(
    module: &'a ModuleDescriptor,
    task: &'a TaskDescriptor,
) -> impl Iterator<Item = &'a str> {
    module
        .capabilities
        .iter()
        .filter(|capability| task.uses.contains(&capability.id))
        .filter_map(|capability| match &capability.kind {
            CapabilityKind::LocalRuntime { resource, .. }
            | CapabilityKind::DownloadArtifact { resource } => Some(resource.as_str()),
            _ => None,
        })
}

/// What a one-step control says under its button: the module's hint, and the download the first
/// press starts with.
fn one_step_note(
    module: &ModuleDescriptor,
    control: &luxforge_core::TaskControl,
    state: &ModuleCapabilities,
) -> String {
    let task = module.task(&control.task);
    let mut note = match &control.choice {
        Some(choice) => choice.note.clone(),
        None => module.hint.as_deref().map(sentence).unwrap_or_default(),
    };
    let size = task
        .and_then(|task| missing_resource(module, task, state))
        .and_then(|row| module.resources.iter().find(|held| held.id == row.id))
        .map(|resource| human_bytes(resource.total_bytes()));
    if let Some(size) = size {
        note.push_str(&format!(" The first use downloads a {size} model."));
    }
    note.trim_start().to_owned()
}

/// The task control of one declared `task` control: the button and the state of its newest run on
/// the open asset.
pub(crate) fn task_control(
    module: &ModuleDescriptor,
    control: &luxforge_core::TaskControl,
    inputs: &Inputs<'_>,
    enabled: bool,
) -> TaskControl {
    let (task, label) = (control.task.as_str(), control.label.as_str());
    let state = inputs.capabilities.module(&module.id);
    let declared = module.task(task);
    let asset = inputs.document.state.as_ref().map(|state| &state.asset.id);
    let run = state
        .tasks
        .get(task)
        .filter(|run| run.asset.is_none() || run.asset.as_ref() == asset);
    let consent_open = inputs
        .capabilities
        .consent
        .as_ref()
        .is_some_and(|open| open.consent.module_id == module.id);
    let state_model = match run.map(|run| &run.phase) {
        None => TaskControlState::Idle,
        Some(TaskPhase::Requesting) => TaskControlState::Requesting,
        Some(TaskPhase::Installing(_)) if consent_open => TaskControlState::Consent,
        Some(TaskPhase::Installing(resource)) => {
            let row = state
                .status
                .as_ref()
                .and_then(|status| status.resources.iter().find(|row| row.id == *resource));
            match row.and_then(|row| row.job_id.as_ref()) {
                None => TaskControlState::Requesting,
                Some(id) => TaskControlState::Running {
                    text: "Downloading the model".into(),
                    fraction: job(state, id.as_str()).and_then(|job| job.progress.fraction),
                    job: id.as_str().to_owned(),
                },
            }
        }
        Some(TaskPhase::Consent) if consent_open => TaskControlState::Consent,
        Some(TaskPhase::Consent) => TaskControlState::Idle,
        Some(TaskPhase::Job(id)) if control.one_step => {
            let progress = job(state, id).map(|job| &job.progress);
            TaskControlState::Running {
                text: progress
                    .and_then(|progress| progress.message.as_deref())
                    .map_or_else(|| "Starting".into(), capitalised),
                fraction: progress.and_then(|progress| progress.fraction),
                job: id.clone(),
            }
        }
        Some(TaskPhase::Job(id)) => {
            let record = job(state, id);
            TaskControlState::Running {
                text: format!(
                    "{}{}{}",
                    match record.map(|job| job.status) {
                        Some(JobStatus::Queued) => "Queued",
                        _ => "Running",
                    },
                    progress_percent(record),
                    record
                        .and_then(|job| job.progress.message.as_deref())
                        .map(|message| format!(" · {message}"))
                        .unwrap_or_default()
                ),
                fraction: record.and_then(|job| job.progress.fraction),
                job: id.clone(),
            }
        }
        // Sent to be applied: either on its way into the photo, or since undone or reset.
        Some(TaskPhase::Succeeded { .. }) if control.one_step && run.is_some_and(|r| r.applied) => {
            if enabled {
                TaskControlState::Idle
            } else {
                TaskControlState::Requesting
            }
        }
        Some(TaskPhase::Succeeded { artifacts, .. }) => {
            // Once the current recipe references the result, Apply would change nothing.
            let applied = artifacts
                .first()
                .is_some_and(|artifact| applied(inputs.document.state.as_ref(), artifact));
            TaskControlState::Succeeded {
                summary: match (artifacts.first(), applied) {
                    (Some(_), true) => "Applied".into(),
                    (Some(_), false) if declared.is_some_and(|task| task.apply.is_some()) => {
                        "Ready to apply".into()
                    }
                    _ => "Done".into(),
                },
                apply: declared
                    .and_then(|task| task.apply.as_ref())
                    .zip(artifacts.first())
                    .filter(|_| !applied)
                    .map(|(apply, artifact)| {
                        (
                            apply.action.clone(),
                            [(apply.parameter.clone(), Value::from(artifact.clone()))]
                                .into_iter()
                                .collect(),
                        )
                    }),
            }
        }
        Some(TaskPhase::Failed { message, .. }) if control.one_step => {
            TaskControlState::Failed(sentence(message))
        }
        Some(TaskPhase::Failed { code, message }) => {
            TaskControlState::Failed(format!("{code}: {message}"))
        }
    };
    let takes_profile = declared.is_some_and(|task| task.profile);
    let reason = if declared.is_none() {
        Some(format!("{} declares no task {task}", module.title))
    } else if declared.is_some_and(|task| task.asset) && inputs.document.state.is_none() {
        Some("No photo is open".into())
    } else if takes_profile && task_profile(state, takes_profile).is_none() {
        let label = module
            .settings
            .as_ref()
            .and_then(|settings| settings.profiles.as_ref())
            .map_or("profile", |profiles| profiles.label.as_str());
        Some(format!(
            "No {label} profile yet: create one with module.profile.create"
        ))
    } else if let Some(missing) = declared
        .filter(|_| !control.one_step)
        .and_then(|task| missing_resource(module, task, state))
    {
        Some(match missing.state {
            ResourceState::Installing => "Available once the download finishes".into(),
            _ => "Needs the download above first".into(),
        })
    } else if matches!(
        state_model,
        TaskControlState::Requesting | TaskControlState::Running { .. } | TaskControlState::Consent
    ) {
        Some("The task is already running".into())
    } else {
        None
    };
    TaskControl {
        module_id: module.id.clone(),
        task: task.to_owned(),
        label: label.to_owned(),
        runnable: enabled && state.pending == 0 && reason.is_none(),
        reason,
        state: state_model,
        one_step: control.one_step.then(|| OneStep {
            applied: holds_result(module, task, inputs),
            note: one_step_note(module, control, state),
        }),
    }
}

/// The profile a task run sends: the first ready one, else the first profile so the core can say
/// what it lacks. `None` when the task takes no profile or none exists. Another profile is chosen
/// by sending `task.<id>` with its `profile_id`.
pub(crate) fn task_profile(state: &ModuleCapabilities, takes_profile: bool) -> Option<String> {
    if !takes_profile {
        return None;
    }
    let profiles = state
        .settings
        .as_ref()
        .map(|settings| settings.profiles.as_slice())
        .unwrap_or_default();
    profiles
        .iter()
        .find(|profile| profile.status == ProfileStatus::Ready)
        .or_else(|| profiles.first())
        .map(|profile| profile.id.clone())
}

/// The consent notice over the canvas, when a capability operation the desktop started was refused
/// for want of consent. It is not modal: the rest of the workspace stays usable.
///
/// A download says what it is for in the person's words and what it costs them (its size, where it
/// comes from, and any limit its licence puts on their results) and leaves the resource's name,
/// files, version, storage and licence to Settings › Models and the API's full disclosure. A
/// purpose written `Lead: sentence` is the title and the first line, as `Set up AI editing?`.
/// Sending photo data says where it goes, what is sent and kept, and whether it may cost money.
///
/// A setup asks through the setup sheet instead ([`crate::state::setup_sheet`]); a resource's own
/// download, which only a client installing one resource meets, asks here.
pub(crate) fn consent_notice(inputs: &Inputs<'_>) -> Option<Notice> {
    let open = inputs.capabilities.consent.as_ref()?;
    let consent = &open.consent;
    let disclosure = &consent.disclosure;
    let (title, mut lines, actions) = match consent.kind {
        GrantKind::DownloadArtifact => {
            let (title, purpose) = match disclosure.purpose.split_once(": ") {
                Some((lead, rest)) => (format!("{lead}?"), sentence(rest)),
                None => (
                    format!("Allow {} to download?", disclosure.module),
                    sentence(&disclosure.purpose),
                ),
            };
            let mut facts = Vec::new();
            if let Some(bytes) = disclosure.bytes {
                facts.push(format!("{} download", human_bytes(bytes)));
            }
            let hosts = hosts(disclosure);
            if !hosts.is_empty() {
                facts.push(format!("from {}", hosts.join(" and ")));
            }
            facts.push(cost(disclosure.cost).into());
            let mut lines = vec![purpose, capitalised(&facts.join(" · "))];
            lines.extend(disclosure.use_restriction.as_deref().map(sentence));
            // A machine below the download's memory minimum is told so, as the host answers it,
            // and offered no Download: the install would be refused.
            let minimum = disclosure
                .requirements
                .as_ref()
                .and_then(|requirements| requirements.min_memory_bytes);
            match minimum.filter(|_| disclosure.fits == Some(false)) {
                Some(minimum) => {
                    let machine = if cfg!(target_os = "macos") {
                        "Mac"
                    } else {
                        "computer"
                    };
                    lines.push(format!(
                        "It needs {} of memory, more than this {machine} has.",
                        crate::state::models::memory_text(minimum)
                    ));
                    (
                        title,
                        lines,
                        vec![("Close".into(), NoticeAction::DenyConsent)],
                    )
                }
                None => (
                    title,
                    lines,
                    vec![
                        ("Not now".into(), NoticeAction::DenyConsent),
                        ("Download".into(), NoticeAction::AllowConsent),
                    ],
                ),
            }
        }
        GrantKind::RemoteImageRequest => {
            let mut lines = vec![sentence(&disclosure.purpose)];
            if let Some(destination) = &disclosure.destination {
                lines.push(format!("To {destination}"));
            }
            let data = capitalised(&disclosure.data);
            lines.push(match disclosure.bytes {
                Some(bytes) => format!("{data} · {}", human_bytes(bytes)),
                None => data,
            });
            if let Some(retention) = &disclosure.retention {
                lines.push(format!("Retention: {retention}"));
            }
            lines.push(cost(disclosure.cost).into());
            (
                format!("Allow {} to send photo data?", disclosure.module),
                lines,
                vec![
                    ("Don't allow".into(), NoticeAction::DenyConsent),
                    ("Allow".into(), NoticeAction::AllowConsent),
                ],
            )
        }
    };
    if consent.denied {
        lines.push("You declined this before.".into());
    }
    Some(Notice {
        tone: NoticeTone::Warning,
        icon: NoticeIcon::Information,
        title,
        body: lines.join("\n"),
        actions,
    })
}

/// The hosts a download comes from, each once, in the order the disclosure names them.
pub(crate) fn hosts(disclosure: &Disclosure) -> Vec<&str> {
    unique_hosts(
        disclosure
            .destination
            .iter()
            .chain(&disclosure.further_origins),
    )
}

/// The hosts these URLs or origins name, each once, in order.
pub(crate) fn unique_hosts<'a>(urls: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    urls.map(|url| host(url))
        .fold(Vec::new(), |mut hosts, host| {
            if !hosts.contains(&host) {
                hosts.push(host);
            }
            hosts
        })
}

/// A disclosure's text as a sentence: capitalised, with its full stop.
pub(crate) fn sentence(text: &str) -> String {
    let text = capitalised(text.trim());
    if text.ends_with(['.', '!', '?']) {
        text
    } else {
        format!("{text}.")
    }
}

/// The host a URL or origin names, as a person reads it: `huggingface.co`.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

pub(crate) fn cost(cost: AdapterCost) -> &'static str {
    match cost {
        AdapterCost::Free => "Free",
        AdapterCost::Paid => "May cost money",
        AdapterCost::Unknown => "Cost unknown",
    }
}

// ---- evidence -----------------------------------------------------------------------------------

/// What a captured frame's state reports for every capability-declaring module: the settings as
/// the core read them (a secret only as whether it is present), each resource, the jobs, each
/// task's newest run on the open asset, the permission counts, a fill module's setup, the open
/// consent notice and the status line. It never holds a secret: none reaches this store.
pub(crate) fn summary(
    store: &CapabilityStore,
    modules: &[ModuleDescriptor],
    open: Option<&EditorState>,
    flags: Option<&FlagList>,
) -> Value {
    Value::Object(
        modules
            .iter()
            .filter(|module| declares(module))
            .map(|module| {
                (
                    module.id.clone(),
                    module_summary(module, store, open, flags),
                )
            })
            .collect(),
    )
}

fn module_summary(
    module: &ModuleDescriptor,
    store: &CapabilityStore,
    open: Option<&EditorState>,
    flags: Option<&FlagList>,
) -> Value {
    let state = store.module(&module.id);
    let asset = open.map(|open| &open.asset.id);
    let resources: Vec<Value> = module
        .resources
        .iter()
        .map(|declared| {
            let row = resource_row(declared, state);
            json!({
                "id": row.id,
                "state": state
                    .status
                    .as_ref()
                    .and_then(|status| status.resources.iter().find(|listed| listed.id == row.id))
                    .map_or(ResourceState::NotInstalled, |listed| listed.state),
                "progress": row.progress,
                "text": row.state,
            })
        })
        .collect();
    let jobs: Vec<Value> = state
        .jobs
        .iter()
        .map(|job| {
            json!({
                "job_id": job.job_id,
                "kind": job.kind,
                "status": job.status,
                "progress": job.progress,
                "error": job.error,
            })
        })
        .collect();
    let tasks: Map<String, Value> = state
        .tasks
        .iter()
        .filter(|(_, run)| run.asset.is_none() || run.asset.as_ref() == asset)
        .map(|(task, run)| {
            let applies = module.task(task).and_then(|task| task.apply.as_ref());
            let mut summary = match &run.phase {
                TaskPhase::Requesting => json!({"status": "requesting"}),
                TaskPhase::Installing(resource) => {
                    json!({"status": "installing", "resource": resource})
                }
                TaskPhase::Consent => json!({"status": "consent"}),
                TaskPhase::Job(id) => {
                    let record = job(state, id);
                    json!({
                        "status": record.map(|job| job.status),
                        "job_id": id,
                        "progress": record.map(|job| &job.progress),
                    })
                }
                TaskPhase::Succeeded {
                    job,
                    artifacts,
                    result,
                } => json!({
                    // The shared job vocabulary's word for success, so a task's summary reads the
                    // same status word whether it is still in flight (`TaskPhase::Job` passes the
                    // capability job's own `status` through) or has settled here.
                    "status": "ready",
                    "job_id": job,
                    "artifact": artifacts.first(),
                    "artifacts": artifacts,
                    "apply_available": applies.is_some() && !artifacts.is_empty(),
                    "applied": artifacts.first().is_some_and(|artifact| applied(open, artifact)),
                    "result": result,
                }),
                TaskPhase::Failed { code, message } => json!({
                    "status": "failed",
                    "error": {"code": code, "message": message},
                }),
            };
            summary["asset_id"] = json!(run.asset);
            summary["profile_id"] = json!(run.profile);
            (task.clone(), summary)
        })
        .collect();
    let counts = state.permission_counts();
    let consent = store
        .consent
        .as_ref()
        .filter(|open| open.consent.module_id == module.id)
        .map(|open| {
            json!({
                "capability": open.consent.capability,
                "kind": open.consent.kind,
                "scope": open.consent.scope,
                "denied": open.consent.denied,
                "retry": open.retry.as_ref().map(Operation::name),
            })
        })
        .or_else(|| {
            store
                .setup_consent
                .as_ref()
                .filter(|open| open.module_id == module.id)
                .map(|open| {
                    json!({
                        "setup": open.setup,
                        "grants": open.grants.iter().map(|grant| json!({
                            "capability": grant.capability, "scope": grant.scope,
                            "denied": grant.denied,
                        })).collect::<Vec<_>>(),
                        "denied": open.denied,
                        "retry": "install-setup",
                    })
                })
        });
    json!({
        "loaded": state.settings.is_some() || state.status.is_some(),
        "pending": state.pending,
        "settings": state.settings,
        "resources": resources,
        "jobs": jobs,
        "tasks": tasks,
        "permissions": {
            "live": counts.live,
            "revoked": counts.revoked,
            "denials": counts.denials,
        },
        "setup": fill_setup::derive(module, state, flags).as_ref().map(SetupModel::summary),
        "setups": fill_setup::summary(module, state, flags),
        "consent": consent,
        "status_line": status_line(state),
    })
}

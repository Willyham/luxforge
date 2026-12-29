//! The method table: every host method is one entry with its declared parameters, notes and
//! handler, and every module action, query and task resolves to a generated method from the same
//! registry, so discovery, event emission and dispatch cannot drift apart.
//!
//! A handler is a service handler, which the editor service answers with the caller's session, or
//! an owner handler, which the catalog owner answers from its own state: its jobs, its event log,
//! the capability host and the activity board. A handler that only forwards to one operation is
//! written inline in its entry. The catalog owner finds a method here, checks its mutation envelope
//! once ([`Envelope::check`]), calls its handler and records the event a change announces, which a
//! mutating service handler reports beside its answer ([`Mutated`]); nothing is routed any other
//! way.
use super::{
    ClientAuthority, ClientSession, CropGuides, MASK_MODE, MAX_VIEW_SELECTIONS, MaskOverlayColour,
    MaskOverlayMode, POINTER_MODE, PROTOCOL, ReferencePhoto, ViewSelection,
    owner::{self, Call, Owner},
    params::{self, Envelope, HostParams, NoParams, ParamSchema, RevisionOf, host_params, parse},
};
#[cfg(test)]
use crate::ErrorKind;
use crate::{
    ActionRef, AnalysisSelection, ArtifactId, AssetId, ComponentId, CorrectionId, DraftId,
    EditorService, EntryId, Error, HistorySelection, MAX_PRESET_BYTES, MAX_PRESET_NAME, MaskId,
    ModuleRegistry, Mutation, MutationOutcome, MutationResult, ParameterDescriptor, PixelSample,
    PresetId, Zoom,
    capabilities::{
        grants,
        host::{
            self, ClearSecretParams, CreateProfileParams, DenyParams, GrantParams, InstallParams,
            LoadParams, ModuleParams, PermissionList, RemoveProfileParams, ResetParams,
            ResourceParams, RevokeParams, SetParams, SetSecretParams, SetupInstallParams,
            TASK_PREFIX, UnloadParams,
        },
        resources, runtime, settings,
    },
    editor::{MAX_HISTORY_PAGE, MAX_VERSION_NAME, PointPlan},
    jobs::{JOB_CANCEL, JOB_READ, JOB_WAIT},
    path,
    presets::MAX_PRESET_GROUP,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// A method the editor service answers with the caller's session that changes nothing the owner
/// announces: a read, or a change to the caller's own session. It is handed its request's
/// parameters, which it may take what it keeps out of rather than copy, as `draft.set` takes a
/// brush tick's path; whatever it does not keep it puts back, because a call that parks a pixel
/// read runs again from the same request.
pub(super) type ServiceHandler =
    fn(&mut EditorService, &mut ClientSession, &mut Value) -> Result<Value, Error>;

/// A mutating method the editor service answers with the caller's session. It reports what it
/// changed beside its answer ([`Mutated`]), so nothing reads that back out of the answer.
pub(super) type MutatingHandler =
    fn(&mut EditorService, &mut ClientSession, &Value) -> Result<Mutated, Error>;

/// A method the editor service plans with the caller's session, whose answer may be evaluated
/// after the catalog owner has moved on: [`Planned`].
pub(super) type PlannedHandler =
    fn(&mut EditorService, &mut ClientSession, &Value) -> Result<Planned, Error>;

/// A method the catalog owner answers from its own state.
pub(super) type OwnerHandler = fn(&mut Owner, &Call<'_>) -> Result<Value, Error>;

pub(super) enum Handler {
    Service(ServiceHandler),
    Mutating(MutatingHandler),
    Planned(PlannedHandler),
    Owner(OwnerHandler),
}

/// What a mutating service method changed, as its handler reports it. The catalog owner announces
/// a change from this alone, with the revision named here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Changed {
    /// Nothing: a read, a no-op, or a retry a request log answered, whose first attempt announced
    /// the change.
    Nothing,
    /// Something, and the revision it left when it changed an asset.
    Something { revision: Option<u64> },
}

/// A mutating service method's answer and what it changed.
pub(super) struct Mutated {
    pub value: Value,
    pub changed: Changed,
}

impl Mutated {
    /// A change to an asset's history, whose retry the catalog's request log answers: it changed
    /// something unless it was a no-op or that retry, and it left the asset at its revision.
    fn asset(result: &MutationResult, answer: impl Serialize) -> Result<Self, Error> {
        let changed = if result.outcome == MutationOutcome::NoOp || result.deduplicated {
            Changed::Nothing
        } else {
            Changed::Something {
                revision: Some(result.revision),
            }
        };
        Ok(Self {
            value: value(answer)?,
            changed,
        })
    }

    /// A change to something without a revision, whose declared request store answers retries
    /// before the handler runs: it changed something unless its outcome is a no-op.
    fn unrevised(outcome: MutationOutcome, answer: impl Serialize) -> Result<Self, Error> {
        let changed = match outcome {
            MutationOutcome::NoOp => Changed::Nothing,
            _ => Changed::Something { revision: None },
        };
        Ok(Self {
            value: value(answer)?,
            changed,
        })
    }
}

/// What a planned service method answers: a value, or a read of pixels — a point sample, or a
/// query that reads pixels — planned on the catalog owner in `O(layers)` and read by whoever holds
/// it. The owner hands every read to its tile service, which reads no pixel on its thread; a
/// caller without one reads it with the reference renderer where it stands. A planned method
/// carries no mutation envelope, so no request table waits for its answer.
pub(super) enum Planned {
    Value(Value),
    Sample(Box<PointPlan>),
    Query(Box<crate::editor::pixels::QueryPlan>),
    /// A module's worker query, which the host's query worker answers.
    Worker(Box<crate::capabilities::host::WorkerQuery>),
}

#[cfg(test)]
impl Planned {
    /// The answer, reading a planned sample or query here with the reference renderer.
    pub(super) fn answer(self) -> Result<Value, Error> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Sample(plan) => sample_value((*plan).evaluate()?),
            Self::Query(plan) => {
                plan.evaluate(&crate::tiles::ReferenceReads, &crate::Cancel::never())
            }
            Self::Worker(query) => Err(Error::internal(format!(
                "worker query {} is answered by the host's query worker",
                query.query_id
            ))),
        }
    }
}

pub(super) struct MethodSpec {
    pub name: &'static str,
    /// The parameters, generated with the struct the handler parses.
    pub params: &'static ParamSchema,
    pub notes: &'static str,
    pub handler: Handler,
    /// Who answers a retry of this method. A mutating entry names it after its notes, as
    /// `retries: Catalog`, `retries: Durable` or `retries: Owner`; an entry that names none changes nothing.
    pub retries: Retries,
    /// What it changes, as `schema.list` publishes it: every entry declares after its macro that
    /// it is a read, `.read()`, or that it changes something and whether that can be taken back,
    /// `.reversible()` or `.irreversible()`, and `.network()` when it can reach the network. A test
    /// refuses an entry that declares none, a mutating entry declared a read and a read declared
    /// to reach the network.
    pub effects: Effects,
    /// For a method only permission authority may call at all, declared `.permissions(refusal)`:
    /// the refusal a client without it gets. The catalog owner refuses such a call with this,
    /// before any handler runs, and `schema.list` marks the method `authority: "permissions"`
    /// from the same field, so the marker and the check cannot differ.
    pub permission_only: Option<&'static str>,
    /// The fields of the answer, as dotted paths, that hold the path of a JPEG the owner wrote
    /// for display, declared `.images(&[...])`: `schema.list` lists them as `images`.
    pub images: &'static [&'static str],
    /// For a method only a developer run serves, declared `.developer()`: outside developer mode
    /// it is absent, neither listed by `schema.list` nor found by dispatch, so calling it is an
    /// unknown method, as for any method this host does not have.
    pub developer_only: bool,
}

/// What a method changes ([`MethodSpec::effects`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Effects {
    pub change: Change,
    /// Whether the method can reach the network, which only a method that changes something
    /// declares.
    pub network: bool,
}

/// Whether a method changes anything, and whether the change can be taken back, as `schema.list`
/// publishes it in `read_only` and `reversible`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    /// Not declared: a test refuses a host entry left so, and `schema.list` lists it as a change
    /// that cannot be taken back, the conservative reading.
    Undeclared,
    /// A read: it changes no catalog, library, session, preference, flag, job or file state.
    /// Holding a wait is a read, and so is a call whose only effect is a derived, disposable
    /// record the owner would make anyway: a preview, an analysis report or the folder index.
    Nothing,
    /// It changes something. `reversible` says whether the change can be put back through the
    /// API: history undo or library undo, another call of the same method with the earlier
    /// value, removing exactly what the call created, or setting the caller's own session state
    /// again. False when the call discards something no call brings back or acts where Luxforge
    /// cannot take it back.
    Something { reversible: bool },
}

impl Effects {
    /// What an entry declares before it names anything.
    pub(super) const UNDECLARED: Self = Self {
        change: Change::Undeclared,
        network: false,
    };

    /// Whether the method changes nothing at all; `None` while undeclared.
    pub(super) fn read_only(self) -> Option<bool> {
        match self.change {
            Change::Undeclared => None,
            Change::Nothing => Some(true),
            Change::Something { .. } => Some(false),
        }
    }

    /// Whether the method's change can be taken back; `None` for a read or an undeclared entry.
    pub(super) fn reversible(self) -> Option<bool> {
        match self.change {
            Change::Something { reversible } => Some(reversible),
            Change::Undeclared | Change::Nothing => None,
        }
    }
}

impl MethodSpec {
    /// It changes nothing ([`Change::Nothing`]).
    const fn read(mut self) -> Self {
        self.effects.change = Change::Nothing;
        self
    }

    /// It changes something that can be taken back ([`Change::Something`]).
    const fn reversible(mut self) -> Self {
        self.effects.change = Change::Something { reversible: true };
        self
    }

    /// It changes something that cannot be taken back ([`Change::Something`]).
    const fn irreversible(mut self) -> Self {
        self.effects.change = Change::Something { reversible: false };
        self
    }

    /// It can reach the network.
    const fn network(mut self) -> Self {
        self.effects.network = true;
        self
    }

    /// Only permission authority may call it, and anyone else is refused with `refusal`
    /// ([`MethodSpec::permission_only`]).
    const fn permissions(mut self, refusal: &'static str) -> Self {
        self.permission_only = Some(refusal);
        self
    }

    /// The answer's fields that name a JPEG written for display ([`MethodSpec::images`]).
    const fn images(mut self, fields: &'static [&'static str]) -> Self {
        self.images = fields;
        self
    }

    /// Only a developer run serves it ([`MethodSpec::developer_only`]).
    const fn developer(mut self) -> Self {
        self.developer_only = true;
        self
    }

    /// Whether a host with `registry` serves it: every method, except a developer-only one
    /// outside developer mode.
    pub(super) fn served(&self, registry: &ModuleRegistry) -> bool {
        !self.developer_only || registry.is_developer()
    }
}

/// The fields of a ready job's `result` that hold the path of a JPEG the owner wrote for display,
/// per job kind: the preview jobs `preview.read` and `preview.region` start. `job.read` and
/// `job.wait` publish them as `job_images`. An export's output is never one: it is the person's
/// file, at full resolution, and not a picture written for display.
const JOB_IMAGES: &[(&str, &[&str])] = {
    use crate::catalog_types::jobs::{PREVIEW_EXTRACT, PREVIEW_REGION, PREVIEW_RENDER};
    &[
        (PREVIEW_EXTRACT.job_kind, &["path"]),
        (PREVIEW_RENDER.job_kind, &["path"]),
        (PREVIEW_REGION.job_kind, &["path"]),
    ]
};

/// Who answers a retried mutation, the same `request_id` with the same input, so that resending a
/// request whose answer was lost never changes anything twice. Each method declares it, and the
/// catalog owner reads nothing else to decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Retries {
    /// Nobody: the method changes nothing, so a repeat simply runs again.
    None,
    /// The catalog, from the request log it writes in the same transaction as an asset's change.
    /// The handler runs again and the catalog answers before it plans anything, durably across a
    /// restart.
    Catalog,
    /// The catalog owner's request table: a retry gets the first answer and the handler does not
    /// run. For a change with no request log of its own, and for one whose handler ends the state
    /// its request names, as `draft.commit` ends its draft, so a retry could not reach the
    /// catalog's log.
    Owner,
    /// Catalog-wide responses retained independently of asset history and the owner cache.
    Durable,
}

/// The retry route a table entry declares: [`Retries::None`] when it names none.
macro_rules! retries {
    () => {
        Retries::None
    };
    ($retries:ident) => {
        Retries::$retries
    };
}

/// One service method that changes nothing the owner announces. Its handler takes the struct its
/// schema was generated from, parsed from the request by the one parse function, so the two cannot
/// differ: a function, or a handler that only forwards, written inline as
/// `|service, session, params| expression`.
macro_rules! service {
    ($name:expr, $params:ty,
        |$service:pat_param, $session:pat_param, $parsed:pat_param| $body:expr,
        $notes:expr $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Service(|service, session, request| {
                let $parsed: $params = parse(request)?;
                let ($service, $session) = (service, session);
                $body
            }),
            retries: Retries::None,
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
    ($name:expr, $params:ty, $handler:path, $notes:expr $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Service(|service, session, request| {
                $handler(service, session, parse::<$params>(request)?)
            }),
            retries: Retries::None,
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
}

/// One mutating service method, parsed the same way, which reports what it changed and declares who
/// answers its retries.
macro_rules! mutating {
    ($name:expr, $params:ty, $handler:path, $notes:expr, retries: $retries:ident $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Mutating(|service, session, request| {
                $handler(service, session, parse::<$params>(request)?)
            }),
            retries: Retries::$retries,
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
}

/// One planned service method, parsed the same way.
macro_rules! planned {
    ($name:expr, $params:ty, $handler:path, $notes:expr $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Planned(|service, session, request| {
                $handler(service, session, parse::<$params>(request)?)
            }),
            retries: Retries::None,
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
}

/// One owner method, parsed the same way: a function, or a handler that only forwards to one
/// operation, written inline as `|owner, call, params| expression`, with the owner's fields
/// borrowed apart.
macro_rules! owner {
    ($name:expr, $params:ty,
        |$owner:pat_param, $call:pat_param, $parsed:pat_param| $body:expr,
        $notes:expr $(, retries: $retries:ident)? $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Owner(|owner, call| {
                let $parsed: $params = parse(&call.request.params)?;
                let ($owner, $call) = (owner, call);
                $body
            }),
            retries: retries!($($retries)?),
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
    // A handler whose request `before` checks first, before the parse: a check that must answer
    // a value the schema leaves out in its own words, as a merge kind with no provider is
    // `not-ready` rather than an enumeration's `validation`.
    ($name:expr, $params:ty, $handler:path, before: $before:path, $notes:expr
        $(, retries: $retries:ident)? $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Owner(|owner, call| {
                $before(&call.request.params)?;
                $handler(owner, call, parse::<$params>(&call.request.params)?)
            }),
            retries: retries!($($retries)?),
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
    ($name:expr, $params:ty, $handler:path, $notes:expr $(, retries: $retries:ident)? $(,)?) => {
        MethodSpec {
            name: $name,
            params: &<$params as HostParams>::SCHEMA,
            notes: $notes,
            handler: Handler::Owner(|owner, call| {
                $handler(owner, call, parse::<$params>(&call.request.params)?)
            }),
            retries: retries!($($retries)?),
            effects: Effects::UNDECLARED,
            permission_only: None,
            images: &[],
            developer_only: false,
        }
    };
}

pub(super) const METHODS: &[MethodSpec] = &[
    service!(
        "schema.list",
        NoParams,
        |service, _, _| Ok(schemas(service.registry())),
        "protocol identity and every method with its parameters; a generated method lists the source kinds its module applies to as sources when that is not every kind, and a parameter another module's control variant supersedes on a kind's global target lists superseded: [{source, by}], the field that is its one path there"
    )
    .read(),
    owner!(
        "preferences.read",
        NoParams,
        |owner, _, _| Ok(preference_values(
            &owner.host.preferences.read()?,
            owner.host.default_originals().as_deref()
        )),
        "user preferences outside the catalog, each with its default filled in where the person chose nothing: {performance_expanded (default false), auto_collapse_history (default true), auto_lens_profile (default true), raw_look (standard or neutral, default standard), mask_overlay_colour (green or white, default green), canvas_background (dark, black, grey or theme, the active theme's surround; default theme), interface_size (100, 110, 125 or 150 percent, default 100), catalog (the absolute path of the catalog file the desktop opens at its next launch, or null for the default catalog), originals_folder (the absolute path of the folder a Develop copies picks from cameras and cards into, default the Pictures folder's Luxforge folder, or null where the host knows no Pictures folder and none is chosen), workspace ({state_panel, tools_panel, thirds, clip_shadows, clip_highlights}, default the workspace's defaults), brush ({size, feather, flow}, or null for the neutral brush), window ({width, height, x, y} in the system's points, or null for the default frame), export_last ({settings, preset_id} of the last export the person started that succeeded: ExportSettings as schema.list's export_settings describes and the preset they came from or null; or null before any; Export again exports with it), hdr_merge ({alignment, deghost} of the last HDR merge, which the desktop's option-click merges with, or null for the defaults), panorama_merge ({projection, boundary_warp} of the last panorama merge, which the desktop's option-click merges with, or null for the defaults), theme (the active theme's id, default luxforge.dark, which theme.list answers as active), theme_follows_omarchy (default true: where Omarchy runs, the desktop makes Omarchy's current theme the active one when the library holds it), update_checks (default true), update_install_automatically (default false), update_ask_to_move (default true), select_introduction_seen (default false: the desktop shows the Select introduction the first time Select is shown), develop_last ({catalog_id, folder_id, asset_id} of where the desktop left Develop: the catalog folder it held and the photograph open there, either null, with catalog_id as catalog.info answers it; or null before any; a desktop launched with no file to open over that catalog opens Develop again on the photograph with the folder in its filmstrip while the catalog holds them), update_skipped_version (the version update.skip stored, or null; preferences.set cannot change or reset it), usage_statistics (the protected usage statistics consent record, {prompt_shown, enabled, disclosure_version?, installation_id?}, {prompt_shown: false, enabled: false} when absent; never its image key; preferences.set cannot change or reset it, only usage.set and usage.prompt.claim write it), module_layout ({disabled?, order?: {adjustments?, tools?}}, the person's module layout exactly as stored, or null when nothing is chosen; module.layout.read answers it against the registered modules; preferences.set cannot change or reset it, only module.enable, module.disable, module.order.set and module.layout.reset write it)}; reads no pixels, changes no history and creates no file; malformed or unsupported preferences are refused without rewriting them"
    )
    .read(),
    owner!(
        "preferences.set",
        owner::PreferencesSet,
        owner::preferences_set,
        "persist the preferences named through one bounded atomic user-settings write, leaving the others as they were; null removes a stored value so the preference follows its default: performance_expanded, the Performance section's expanded state; auto_collapse_history, whether an edit that sets the same control as the entry before it, by the same actor, collapses that entry so history keeps one row for the chain, or none when the control returns to where the chain began, with collapsed entries kept and listed by history.list on request, applying to edits from now on and rewriting no history; auto_lens_profile, whether a photograph's first preparation commits a new RAW photo's detected lens profile as its first-open entry, applying to first preparations from now on and never changing a photograph whose head has moved; raw_look, standard or neutral, the look a new RAW photograph's Original starts from, applying to photographs created from now on and changing no saved recipe; mask_overlay_colour, green or white; canvas_background, dark, black, grey or theme, the active theme's surround; interface_size, 100, 110, 125 or 150 percent; catalog, the absolute path of the catalog file the desktop opens at its next launch, which moves no file; originals_folder, the absolute path of the folder a Develop copies picks from cameras and cards into from the next Develop, which moves no file; workspace, the remembered {state_panel, tools_panel, thirds, clip_shadows, clip_highlights}; brush, the remembered {size, feather, flow} within the ranges mask.add-stroke declares; window, the remembered {width, height, x, y} in the system's points, width and height within 320..=16384; export_last, the remembered {settings, preset_id} of the last export the person started that succeeded, settings checked as export.write checks them and preset_id 1..=64 printable characters or null; hdr_merge, the remembered {alignment, deghost} of the last HDR merge, each auto or off; panorama_merge, the remembered {projection, boundary_warp} of the last panorama merge, projection auto, perspective, cylindrical or spherical and boundary_warp within 0..=100; theme, the id of a theme the library holds (an unknown id is refused, and luxforge.dark is stored as no choice); theme_follows_omarchy, whether the desktop, where Omarchy runs, makes Omarchy's current theme the active one at launch, when its window gains focus and when this turns on, if the library holds a theme imported from or bundled as that Omarchy folder, so a client choosing a theme should turn it off as the desktop's own choice does; update_checks, whether a release build checks for updates at launch and then daily; update_install_automatically, whether an update downloads in the background and installs at the next ordinary quit, which applies only while update_checks is on and never to an update that changes the catalog format; a change to either reaches the update port at once; update_ask_to_move, whether a macOS release build launched outside Applications asks to move itself there, false being the question's Don't ask again; select_introduction_seen, whether the person closed the Select introduction, null or false showing it again at the desktop's next launch and true skipping it; develop_last, the remembered {catalog_id, folder_id, asset_id} of where the desktop left Develop, catalog_id 1..=64 printable characters and folder_id and asset_id identities or null, not both null, which need not exist; a path need not exist; a bad value is refused by name and writes nothing; a change to auto_collapse_history, auto_lens_profile, raw_look, mask_overlay_colour, canvas_background, interface_size, catalog, originals_folder, theme, theme_follows_omarchy, update_checks, update_install_automatically or update_ask_to_move is announced; no preference changes a rendered or exported byte; the protected usage_statistics record, update_skipped_version and module_layout are not parameters: no value, null or reset here changes them, and only usage.set and usage.prompt.claim, update.skip, and the module layout methods write them; returns every preference as preferences.read does; needs a configured application preference directory"
    )
    .reversible(),
    owner!(
        "flags.list",
        NoParams,
        owner::flags_list,
        "the feature flags this host lists and the person's choices: {flags: [{id, title, description, kind (toggle, choice or number), applies (live or launch), requires?, options? [{value, label}], min?, max?, step?, default, value, stored, active?, override?, error?}], unrecognized}; value is what a live flag reads now and a launch flag's next desktop launch reads; stored says the person chose it; requires names the toggle a flag refines, which it changes nothing without, and a client lists it only while that toggle is on; active and override are a launch flag's value for this launch and what forced it, on a host the desktop started; error says why a stored value that does not fit is not used, and the flag follows its default; unrecognized names stored values no listed flag claims, which are kept; a flag never changes pixels; reads no catalog and creates no file; the proof flags are listed only by a host that serves the test modules"
    )
    .read(),
    owner!(
        "flags.set",
        owner::FlagsSet,
        owner::flags_set,
        "store one feature flag's value outside the catalog, checked against its kind, or remove the stored value for a null or absent value so the flag follows its default; answers as flags.list does; a changed value is announced in the event log; leaves every other stored value, recognized or not, untouched; a launch flag takes effect at the next desktop launch; changes no recipe, history or render; needs a configured application preference directory"
    )
    .reversible(),
    // Optional usage statistics consent: the protected `usage_statistics` record in
    // `preferences.json` and the process-wide runtime ([`crate::usage::consent`]). None of these
    // reads a catalog or a photograph or makes a network request.
    owner!(
        "usage.read",
        NoParams,
        owner::usage::read,
        "{prompt_shown, enabled, effective, disclosure_version, destination, release, installation_id, session_id, reason, limits, diagnostics}: prompt_shown and enabled are the stored record (absent reads as false and false; null when the preferences cannot be read); effective says whether this process is collecting now; disclosure_version is the disclosure this build describes, which an enable must name; destination is where an eligible launch sends (the production endpoint without a query, the hosted test endpoint with exactly ?tenant=test for visible debug/unrevisioned/Developer launches, or an explicit test receiver); release is <version>+<first 12 hex characters of the embedded clean source revision>, the synthetic 0.0.0+000000e71de5 for unrevisioned developer/evidence reporting, or null when unavailable; installation_id is the stored random UUIDv4 while the stored choice is on, else null; session_id is null until the statistics worker starts a session; reason is null while effective, else one of choice (not opted in, opted out, or stopped in this process), launch-mode (a hidden, background, evidence, test or headless launch), build (no embedded clean source revision), inactive-destination (production reporting is switched off), unreadable-configuration (the preferences cannot be read or hold a record this build cannot use) or changed-disclosure (consent was given to another disclosure); limits is the delivery contract {window_events, batch_bytes, attempt_interval_s, flush_after_s, window_age_s}; diagnostics is the statistics worker's bounded local state {recorded, dropped (by producers, by the body limit or in windows discarded unsent), sent, attempts, accepted, delivery: {state: ready, cooldown or suspended, reason: null, failure or rate-limited for a cooldown, redirect, rejected, refused, unavailable, build or device for a suspension}}, all zero and ready until a worker reports; never the image key, buffered events, file contents or network error text; reads one small file, writes nothing, makes no network request and is not itself counted as usage"
    )
    .read(),
    owner!(
        "usage.prompt.claim",
        owner::usage::UsageClaim,
        owner::usage::claim,
        "{show_prompt, state, deduplicated}: only a client with permission authority may, otherwise forbidden; in an eligible launch, atomically records prompt_shown: true with sharing off in preferences.json under the preferences lock before answering show_prompt: true to exactly one claimant, across processes sharing the configuration; a record already claimed, answered or enabled, an ineligible launch (which writes nothing) and a retried request answer show_prompt: false; state is usage.read's answer as it is now; a preferences file that cannot be read or written is an error and is kept unchanged; a claim that wrote is announced",
        retries: Owner,
    )
    .permissions("claiming the usage statistics notice needs permission authority")
    .irreversible(),
    owner!(
        "usage.set",
        owner::usage::UsageSet,
        owner::usage::set,
        "{outcome, state, deduplicated}: enabled true opts in, which needs permission authority (otherwise forbidden), disclosure_version equal to the current one usage.read answers, and an eligible launch (otherwise not-ready naming the reason); it is saved first and takes effect only once saved, creating a fresh random installation ID and image key unless the record already is consent to this disclosure (then a no-op that keeps them); enabled false opts out and any client may: collection in this process stops before the write is attempted, a saved opt-out removes the installation ID and image key, and a failed write leaves this process off and is an error whose data.state reports the stored record as it really is; disclosure_version is refused with false; either saved choice also records prompt_shown: true, so no automatic notice follows; outcome is applied or no-op; state is usage.read's answer as it is now, also for a retried request, which never applies again, so an enable a later opt-out revoked stays revoked; the actor or same-user socket access never grants consent; a change is announced",
        retries: Owner,
    )
    .irreversible(),
    // Automatic updates ([`crate::update`]): the owner validates, and the host's update port carries
    // out the platform's mechanism off the owner. None reads a catalog or a photograph, and none
    // makes a network request on the owner; a host without a port checks nothing.
    owner!(
        "update.status",
        NoParams,
        owner::update::read,
        "{mechanism, reason, current, checks, install_automatically, checking, last_check, available, progress, ready, install_requested, error, skipped_version, can_move_to_applications}: mechanism is sparkle, linux-payload, linux-notify (the installation cannot replace itself; an update is offered as its release page) or unavailable, when reason names why: development-build, headless (no updater, as luxforge-json), no-update-key, outside-applications or read-only-install (more may be added); current is {version, build}, build null without an updater; checks and install_automatically are the update_checks and update_install_automatically preferences; checking says a check runs now; last_check is {at_ms, outcome (up-to-date, found or failed)} or null; available is the newest release, release candidates included, {version, build, notes_url, catalog_format, catalog_format_change (it reads and writes another catalog format than this build, so it needs a new catalog and is never installed automatically), prerelease, skipped (update.skip named its version, so it is not offered), installs_automatically (it downloads in the background and installs at the next ordinary quit: checks and install_automatically on, not skipped and no catalog format change)}, or null; progress is the download's {received, total} while it runs; ready says it is downloaded and verified; install_requested says update.install was accepted; error is the last failure in words; a change the updater reports other than download progress is announced as an update.status event; reads one small file and the updater's state, and makes no network request"
    )
    .read(),
    owner!(
        "update.check",
        NoParams,
        owner::update::check,
        "check the update feed now and answer update.status's answer once the check has ended, its outcome in last_check; the check runs on the updater's own worker, so neither the owner nor the caller's thread waits on the network: the call is held until the check ends or 60 seconds pass, whichever is first, and joins a check already running rather than start another; a caller that may not wait, and one past 8 held calls, is answered at once with checking true, and reads update.status or waits for the update.status event; any client may; with the update_checks preference off a check still runs when asked; not-ready with data.reason naming the reason when the mechanism is unavailable, and nothing is checked"
    )
    .network()
    .reversible(),
    owner!(
        "update.install",
        owner::update::UpdateRequest,
        owner::update::install,
        "{outcome: requested, status}: install the available update and relaunch, through the desktop's ordinary quit path: drafts follow their usual rules, the catalog is closed, and only then does the platform's mechanism replace the app and start the new version; an update that changes the catalog format installs when asked here, never automatically; only a client with permission authority may, otherwise forbidden; not-ready with data.reason when the mechanism is unavailable (its reason), cannot replace itself (notify-only) or has no update available (no-update); conflict while an export, batch export, HDR merge, develop of picks, batch settings, module install or removal or task runs, naming each job in the message and in data.jobs [{job_id, kind}]; the updater's own refusal is answered as it is; an accepted request is announced",
        retries: Owner,
    )
    .permissions("installing an update needs permission authority")
    .irreversible()
    .network(),
    owner!(
        "update.skip",
        owner::update::UpdateSkip,
        owner::update::skip,
        "{outcome, status}: stop offering this version: stored as update_skipped_version in the user preferences through one locked write and handed to the updater, so update.status marks an available update of that version skipped and it is never installed automatically; a later version is offered as usual; any client may; outcome is applied, or no-op when that version was already skipped; a change is announced; needs a configured application preference directory"
    )
    .irreversible(),
    owner!(
        "update.move-to-applications",
        owner::update::UpdateMove,
        owner::update::move_to_applications,
        "{outcome: requested, status}: macOS only: copy the app into /Applications, or ~/Applications when that is not writable, verify the copy's signature, clear its quarantine, and relaunch it from there through the same quit path as update.install, then move the original to the Trash or eject the disk image it ran from; only a client with permission authority may, otherwise forbidden; not-ready with data.reason not-supported unless update.status says can_move_to_applications; conflict naming the running jobs as update.install does; a Luxforge already in the destination goes to the Trash only with replace true, and is otherwise refused as conflict with data.reason existing-app and data.path; the updater's own refusal is answered as it is",
        retries: Owner,
    )
    .permissions("moving into Applications needs permission authority")
    .irreversible(),
    // The theme library, outside every catalog: `themes.json` beside the preferences. No theme
    // method reads or writes a catalog or changes a photograph.
    owner!(
        "theme.list",
        NoParams,
        owner::themes::list,
        "{themes, active, unrecognized}: every theme the library holds, built-in themes first (luxforge.dark, then the 22 bundled Omarchy themes, omarchy.<slug> for each of Omarchy's built-in themes: omarchy.tokyo-night, omarchy.catppuccin, omarchy.catppuccin-latte, omarchy.gruvbox, omarchy.nord and omarchy.everforest, then the other sixteen by slug, whose origin names the Omarchy commit their colors.toml came from), then stored themes by name ignoring case, each {id, name, mode (dark or light), origin ({kind: built-in}, {kind: luxforge} or {kind: omarchy, folder, form (omarchy4, omarchy3 or alacritty), commit?}), built_in, swatches {surround, background, surface, text, accent}, report {derived, explicit, moved, shortened, neutralised, accent_close, unused (an Omarchy theme's unused keys)}, adjusted (an own ink was moved to its floor)}; active is the theme preferences.read answers; unrecognized lists each stored record this build cannot read, {id, name, reason}, which is kept and never rewritten; reads no catalog and creates no file"
    )
    .read(),
    owner!(
        "theme.read",
        owner::themes::ThemeParams,
        owner::themes::read,
        "{theme}: {id, name, mode, roles (as given), tokens (the explicit ones), origin, built_in, resolved (every token's colour), report (the full resolution report: given, derived, explicit, moved, shortened, surround, rail_backdrop, accent, and for an Omarchy theme omarchy {form, mode, mode_source (mode-key, theme-type-key, light-mode-file or background-brightness), roles [{role, key, value}] (each role and the Omarchy key it came from, before any move), derived [{role, key, value, reason}] (the control when lighter_background equals the background: equals-background), unused [{file, key, value, reason}] (unknown-key, gradient, replaced, empty or not-a-colour)}), adjusted, actor, created_ms, updated_ms, source ({file name: text}, the files read kept verbatim; a bundled theme's vendored colors.toml)}; actor and the times are null for a built-in theme; an unknown id is validation, and a stored record this build cannot read is incompatible with its reason"
    )
    .read(),
    owner!(
        "theme.inspect",
        owner::themes::ThemeInspect,
        owner::themes::inspect,
        "dry run of theme.import that stores nothing: {theme, report}, theme having theme.read's shape with id, actor and the times null and no source; the name rules apply, but not the library's uniqueness or size"
    )
    .read(),
    owner!(
        "theme.import",
        owner::themes::ThemeImport,
        owner::themes::import,
        "{theme, report, deduplicated}: store a theme from a Luxforge theme document (format luxforge, its text as content; resolved by a document's rules, so a missed contrast floor or a surround past the chroma bound is refused) or an Omarchy theme folder (format omarchy, its files as files and the folder's own name as folder: only colors.toml, alacritty.toml (read when there is no colors.toml) and light.mode are taken, and any other file name is refused as validation; the palette is resolved as Omarchy's resolver resolves it, and its mode, background, dark_background (the surround, held to the chroma bound), lighter_background (the control, derived instead when it equals the background), foreground (the text) and accent become roles; an own ink that misses its floor is moved and reported; a theme the reader cannot read is unsupported-input with the reader's coded error as data; named after folder as Omarchy lists it unless name is given, and refused with neither), with mutation.actor as its actor and the imported text kept verbatim; name overrides the theme's own; a name is 1..64 printable characters after trimming and unique ignoring case across every theme, a built-in one's included (a duplicate is a conflict, and nothing is renamed or replaced); the library holds at most 128 themes of at most 8 KiB each, source included, in at most 1 MiB (resource-limit); each file is at most 64 KiB; theme has theme.read's shape without source; a refused import stores nothing",
        retries: Owner,
    )
    .reversible(),
    owner!(
        "theme.export",
        owner::themes::ThemeParams,
        owner::themes::export,
        "{file_name, content}: the theme, a built-in one included, as a Luxforge theme document named <name>.lftheme, which theme.import reads back to the same tokens; an imported theme whose inks were moved is written as it resolved"
    )
    .read(),
    owner!(
        "theme.delete",
        owner::themes::ThemeDelete,
        owner::themes::delete,
        "{outcome, deleted, deduplicated}: remove a stored theme, or a stored record this build cannot read, by id: applied and true when it was there, no-op and false when it was not; a built-in theme is refused as validation and the active theme as a conflict, by name",
        retries: Owner,
    )
    .irreversible(),
    // The one job table belongs to the catalog owner, so the owner answers for every kind.
    owner!(
        JOB_READ,
        owner::JobParams,
        owner::job_read,
        "{job_id, kind, status, ownership, progress: {fraction?, message?}, asset_id?, module_id?, resource_id?, identity?, result?, error?: {code, message, data?}, request_id?, candidates?} for a job of any kind: prepare, develop, artifacts and collect (source work), analysis, install, remove and task (capability work), export, or the catalog's long-running work (listing, previews, developing picks, checking and finding originals, and batches); status is queued, running, ready, failed, cancelled or superseded; result is present only when ready: the prepared asset's state, a collection's counts, the analysis report, the capability job's value or the written export; ownership is clients for a job that belongs to the clients that requested it (source work, an analysis, a shared preview read or render): only they read it, and it stops when the last of them still interested cancels it or disconnects, so a client that closes its connection stops such a job unless another client still wants it; ownership is catalog for every other job: any client reads and cancels it, and no disconnect touches it; the owner keeps the last 64 finished source jobs, 32 of each other kind and 8 analysis reports; a task job lists candidates: [{candidate, state (live, accepted or released), released? (budget, released, cancelled or closed), width, height, bytes, rect [x, y, width, height] in content pixels, preview {width, height}, asset_id, revision, label, provenance}], the candidate patches it published, read with job.read-candidate and released with job.release-candidates; a task job holds at most 4 candidates of at most 64 MiB each (patch and preview) and every job's live candidates at most 1 GiB together, past which the oldest finished job's live candidates are released (budget); a cancel releases a task job's candidates (cancelled), finished or not, a forgotten job takes its candidates with it, and no disconnect touches them"
    )
    .read(),
    // The activity board belongs to the catalog owner, whose workers publish to it, so the owner
    // answers from it: one lock and a copy, nothing rendered or read.
    owner!(
        "activity.list",
        NoParams,
        owner::activity_list,
        "{sequence, active, recent, untracked}: the host's running work oldest first, and up to 16 recent entries that ran at least 250 ms, newest first; each entry has id, kind, label and elapsed_ms, or outcome (completed, cancelled or failed), duration_ms and ended_ms_ago, plus detail, asset_id, phase, progress {fraction, message} and job_id when known; job_id names the job job.read also answers, with the same status; sequence changes exactly when the contents do; needs no asset, takes no parameters, mutates nothing and emits no event"
    )
    .read(),
    owner!(
        "job.adopt",
        owner::JobParams,
        owner::job_adopt,
        "selects the ready result of this client's latest source.prepare as its current photograph, answering {asset, session}: the state it prepared and the session; a job that is not the client's latest preparation (one it asked for since supersedes it) is conflict, one still preparing is preparation-required naming it, a failed one is its error; opening a file is pick.develop of it (targets its path, into [], confirm_removable, as the person chose it), then source.prepare of the photograph the Develop answers, then job.adopt"
    )
    .reversible(),
    owner!(
        JOB_WAIT,
        owner::JobWaitParams,
        owner::job_wait,
        "{change, job}: job.read record with a job-specific change token. Without after, after a changed token, or for a terminal job, answers immediately; otherwise holds until observable progress, partial result, lifecycle, removal or access changes. timeout_ms is optional (0..30000); omitted has no deadline or polling. Same ownership as job.read. At most 32 held waits globally and 16 per client; exhaustion returns resource-limit. Disconnect or asynchronous reader cancellation releases the held wait. Tokens belong to this retained job and owner process; progress does not enter the catalog mutation log"
    )
    .read(),
    owner!(
        JOB_CANCEL,
        owner::JobParams,
        owner::job_cancel,
        "a source or analysis job: this client leaves it and still reads its outcome, and the work stops only when no other client wants it; a capability or export job: stops it for every client, a queued job never starts and a running one stops at its next checkpoint (an export removes its temporary file); a task job's live candidates are released (cancelled) whether it is running or finished, one an accept holds once that accept settles; a finished job is otherwise unchanged, so a repeated cancel changes nothing; returns the job as job.read does"
    )
    .irreversible(),
    owner!(
        owner::candidates::READ_CANDIDATE,
        owner::candidates::ReadCandidate,
        owner::candidates::read_candidate,
        "{job_id, candidate, part, width, height, format, offset, length, total, data}: one chunk of a live candidate of a task job, data being base64 of length bytes from offset of the part's total; the preview part is width × height RGB 8-bit sRGB (format rgb8-srgb), the patch part width × height RGBA IEEE half floats little-endian, RGB linear sRGB (D65) and A the coverage 0..1, not premultiplied (format rgba16f-le); a chunk is at most 786432 bytes (768 KiB) and is read off the catalog owner; same ownership as job.read; a job that is not a task, or a number it never published, is validation; a candidate that is accepted or released, before or while the chunk is read, is conflict with data {state, released}; a file that is missing or the wrong length is source-unavailable; mutates nothing and emits no event"
    )
    .read(),
    owner!(
        owner::candidates::RELEASE_CANDIDATES,
        owner::candidates::ReleaseCandidates,
        owner::candidates::release_candidates,
        "{job_id, outcome, released, candidates, deduplicated}: releases the named live candidates of a task job, or every one, deleting their files; released lists the numbers released now and candidates the job's candidates as job.read lists them, each released one with released: released; a candidate already accepted or released is left as it is (outcome no-op when nothing was released); a candidate an accept holds refuses the whole request as conflict, and a number the job never published as validation, releasing nothing; same ownership as job.read; a release that released something is announced",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        "source.prepare",
        owner::SourcePrepare,
        owner::source_prepare,
        "queues signature-verified preparation of a photograph's original — to open it after it is developed, after a reopen or after cache eviction — answering {job_id, status}; job.adopt takes its ready result as the client's current photograph; a photograph whose head has never moved has its first-open entries (a RAW's detected lens profile) committed after its Original when its preparation completes, and job.read lists them under first_open"
    )
    .reversible(),
    service!(
        "asset.state",
        AssetParams,
        |service, _, p| value(service.state(&p.asset_id)?),
        "current entry, revision and redo path"
    )
    .read(),
    service!(
        "source.inspect",
        SourceInspect,
        |service, _, p| service.inspect_source(&p.asset_id, p.entry_id.as_ref()),
        "persisted source identity, RAW interpretation, dimensions and preparation readiness without decoding; capture is null until the verified source is prepared, then {make, model, lens_make, lens_model, aperture, exposure_seconds, iso, focal_mm, focal_35mm, captured_at}, with null for missing or invalid EXIF fields; recipe.describe supplies the selected entry's output dimensions"
    )
    .read(),
    service!(
        "history.list",
        HistoryList,
        |service, _, p| value(service.history_rows(
            &p.asset_id,
            p.before_sequence,
            p.limit.unwrap_or(DEFAULT_HISTORY_PAGE),
            p.collapsed.unwrap_or(false)
        )?),
        "chronological entry rows newest first, including abandoned branches: identity, sequence, action, label, actor, time, undo parent and restore target, without the stack; entries auto-collapse hid are left out unless collapsed is true, when each is listed with collapsed: true; history.inspect reads one whole entry"
    )
    .read(),
    service!(
        "history.inspect",
        EntryParams,
        |service, _, p| value(service.entry(&p.asset_id, &p.entry_id)?),
        "one entry with its complete immutable stack"
    )
    .read(),
    service!(
        "history.lineage",
        HistoryLineage,
        |service, _, p| value(service.lineage(
            &p.asset_id,
            p.entry_id.as_ref(),
            p.limit.unwrap_or(DEFAULT_HISTORY_PAGE)
        )?),
        "undo-parent chain newest first; next_entry_id continues a longer chain"
    )
    .read(),
    service!(
        "recipe.describe",
        RecipeDescribe,
        |service, _, p| value(service.describe_entry(&p.asset_id, p.entry_id.as_ref())?),
        "an entry's stored layers in order with their module, title, summary, values, availability, whether each is neutral (changes nothing, by its module's own rule), input_stage, the {width, height} the layer receives from the layers before it (null after a layer whose output cannot be known), and input_orientation, the {mirror, turns} the orientation layers before it gave that stage (null with input_stage); then output_stage and output_orientation, what a layer appended to the stack would receive; reads and compiles payloads only and renders nothing"
    )
    .read(),
    owner!(
        "module.list",
        owner::module_layout::ModuleList,
        owner::module_layout::list,
        "every registered module descriptor with its effects, actions, parameters, controls and canvas declaration: the mode's title, shortcut letter and optional icon name, from the vocabulary an action control's icon uses. An action may declare a shortcut, the chord a client binds to running it with no parameters, written Command+U, Command+Shift+C or Command+Option+V (Command is ⌘ on macOS and Control elsewhere). An effect lists the source kinds it may exist on as sources, omitted when it is every kind; a module applies to a photo when any of its effects does or it declares none, and asset_id keeps only the modules that apply to that asset's kind. A number, action or picker control, and a group's reset, may list variants [{source, module, control | reset}]: what another module provides in its place on the global target of a photo of that kind, returned unresolved; each module also lists origin (built-in for a module linked into this build), placements [{toolset}] (where its interface appears, derived from what its descriptor declares: adjustments, a tools panel section; corrections, a Corrections band kind; masking, a mask kind; tools, a mode strip canvas takeover; none for a processing-only module) and enabled, the person's switch module.layout.read reads (true for a locked module, and for every module when the preferences cannot be read); a descriptor's toolset is the module's home, where Settings lists its switch, and locked {reason} marks a module that is always on; the layout never changes a descriptor, a method or a render, and schema.list lists the same descriptors without origin, placements or enabled"
    )
    .read(),
    // The person's module layout, `module_layout` in `preferences.json` outside every catalog:
    // presentation only, never read by planning, rendering, presets or `schema.list`.
    owner!(
        "module.layout.read",
        NoParams,
        owner::module_layout::read,
        "{toolsets: [{toolset, order, default}], disabled, unrecognized}: the person's module layout; toolsets holds the orderable toolsets, adjustments (the tools panel's sections) and tools (the mode strip's canvas takeovers, after the host's pointer and Mask, which are not part of the order), each with its placements in the person's order and in the default order (registry order, except that the strip's brush workspaces come before its crop frames); a toolset nobody reordered follows its default, and a module registered since an order was stored takes its default place, after the neighbour that precedes it in the default order; disabled lists the registered modules the person turned off, in registry order; unrecognized lists the ids the stored layout names that this host does not register, sorted, which every write keeps; an off module stays registered, so its photos render, sample and export as before and its methods answer; reads no catalog and creates no file; malformed or unsupported preferences are refused without rewriting them"
    )
    .read(),
    owner!(
        "module.enable",
        owner::module_layout::LayoutModule,
        owner::module_layout::enable,
        "turn a registered module on in the person's layout through one locked write of the user preferences, removing its stored entry; answers as module.layout.read does; a locked module is refused as validation with its reason, and an id this host does not register by name; a change is announced as one module.layout event under the request; changes no recipe, history or render; needs a configured application preference directory"
    )
    .reversible(),
    owner!(
        "module.disable",
        owner::module_layout::LayoutModule,
        owner::module_layout::disable,
        "turn a registered module off in the person's layout through one locked write of the user preferences: a client offers no section, strip entry, kind, palette entry, letter or chord for it, while the module stays registered, so every photo that uses it renders, samples and exports as before and its methods still answer; answers as module.layout.read does; a locked module is refused as validation with its reason, and an id this host does not register by name; at most 64 modules are stored off; a change is announced as one module.layout event under the request; changes no recipe, history or render; needs a configured application preference directory"
    )
    .reversible(),
    owner!(
        "module.order.set",
        owner::module_layout::LayoutOrder,
        owner::module_layout::order_set,
        "store the person's order of one orderable toolset, adjustments or tools, through one locked write of the user preferences; order must name every module module.layout.read lists in that toolset exactly once, and anything else is refused as validation by name; a move up, down, to the top or to the bottom is computed by the client and sent as the whole order; the default order stores no choice; unrecognized ids stored in that toolset keep their stored positions; answers as module.layout.read does; a change is announced as one module.layout event under the request; never changes the registry's order, a processing order or a render; needs a configured application preference directory"
    )
    .reversible(),
    owner!(
        "module.layout.reset",
        owner::module_layout::LayoutReset,
        owner::module_layout::reset,
        "restore one toolset's default order, or without toolset every order and every module's switch, through one locked write of the user preferences; what the stored layout names that this host does not register is kept; an ordinary write, which a client undoes by writing back what module.layout.read answered before it; answers as module.layout.read does; a change is announced as one module.layout event under the request; needs a configured application preference directory"
    )
    .reversible(),
    // Installed external modules: `modules.json` and the package store under the data root,
    // outside every catalog. Packages are read, checked and copied off the owner, and every write
    // takes effect at the next launch.
    owner!(
        "module.package.inspect",
        owner::module_install::PackagePath,
        owner::module_install::inspect,
        "read and check a .lfmodule package without installing it, for the review sheet: {path, bytes, hash (sha256:<hex> of the file), manifest {api, id, name, title, hint, version, authors, license, repository, toolset, effect {id, stage, order, format}}, program (whether it ships a GPU program; without one it renders through the reference renderer), descriptor (the module it registers, as module.list lists one), placements [{toolset}], methods (the edit methods it adds), access {network: none, files: none}, reviewed (false: Luxforge has not reviewed it), installed (null, or what the store holds for its id now: {origin, title?, version?, hash?, format?, program?, path?}), already_installed (the store holds exactly this package), format_change (null, or {installed, package, notice} when its payload format differs from the installed version's: existing edits are unavailable until a version that reads them is installed), status (its load state as module.status's external answers it, or null)}; a package the reader refuses is a validation error whose data.refusal is archive, too-large, entries, outside-root, unexpected-entry, missing-file, content, manifest, api, identity, reserved-identity, toolset, stage, maskable, sources, table or component (the module engine would not load its component), and an identity, action or effect another module provides is refused with data.refusal collision; reads the file off the catalog owner and writes nothing"
    )
    .read(),
    owner!(
        "module.install",
        owner::module_install::PackagePath,
        owner::module_install::install,
        "install the .lfmodule package at path for the next launch, checked as module.package.inspect checks it: the exact bytes checked are copied into the module store under the data root and modules.json names them, replacing any installed package with the same id (the version it replaces is removed: there is no rollback store); answers {module, origin: community, outcome (installed, replaced, or unchanged when exactly this package is installed already), installed {title, version, hash, format, program}, previous (null, or the version replaced), format_change (null, or {installed, package, notice} when the payload formats differ: existing edits are unavailable until a version that reads them is installed), status (the load state: pending-relaunch until the next launch, as module.status's external answers it)}; the explicit call is the person's or agent's decision and needs no grant, since an adjustment module holds no capabilities; a module loaded from a folder is refused; a change is announced as one module.installed event under the request; refused not-ready without a module store"
    )
    .irreversible(),
    owner!(
        "module.uninstall",
        owner::module_install::StoredModule,
        owner::module_install::uninstall,
        "uninstall the installed package module at the next launch: modules.json no longer names it and its stored package is removed, while this launch keeps running it; photos keep every layer of it, and from the next launch rendering, sampling, appending and export refuse them with the unavailable effect until a version that reads them is installed again; answers {module, removed {title, version, hash, format, program}, status (pending-relaunch while this launch still runs it, else null)}; an id the store does not hold, or a module loaded from a folder, is refused as validation by name; announced as one module.installed event under the request; refused not-ready without a module store"
    )
    .irreversible(),
    owner!(
        "module.package.list",
        NoParams,
        owner::module_install::list,
        "{modules: [{module, origin (community or folder), state (loaded, pending-relaunch: the store names something other than what this launch read, or nothing, and the next launch applies it, or failed: this launch read it and it did not load, with reason), reason?, installed (what the next launch loads, {title?, version?, hash?, format?, program?, path?}, or null once uninstalled), running (what this launch read, or null for a module stored since it started), program {state, adapter?, reason?}: its GPU program, state none (the package ships none), unchecked (not validated or probed: this host draws nothing on a GPU, or this launch did not load the package), refused with reason (it did not validate), pending (validated, probed at its first use), probing, enabled with adapter (drawn on the GPU) or disabled with adapter and reason (outside the probe's limits or not run); every state but enabled renders through the reference renderer}], pending_relaunch, store {state: ready, unreadable with reason (modules.json is kept unchanged and every write is refused), or unconfigured}, launch_problem (why this launch could not read modules.json, or null)}: every external module this launch read or the store holds now, folder modules only in developer mode; reads modules.json and nothing else"
    )
    .read(),
    owner!(
        "module.folder.load",
        owner::module_install::FolderPath,
        owner::module_install::folder_load,
        "developer mode only: load the unpacked module in the folder at path at the next developer launch, checked as a package is; the store keeps the folder's canonical path, and every developer launch reads the folder again, so a rebuilt module loads at the next relaunch; answers {module, origin: folder, outcome (loaded, replaced: another folder of the same id, or unchanged), path, read {title, version, hash, format, program}, previous (the folder replaced, or null), status}; an installed package of the same id is refused; a change is announced as one module.installed event under the request; never writes in the folder"
    )
    .reversible()
    .developer(),
    owner!(
        "module.folder.remove",
        owner::module_install::StoredModule,
        owner::module_install::folder_remove,
        "developer mode only: stop loading a folder module at the next developer launch, leaving the folder untouched; answers {module, path, status}; an id not loaded from a folder is refused as validation by name; announced as one module.installed event under the request"
    )
    .reversible()
    .developer(),
    // Module settings are answered by the catalog owner, which holds the capability host: the
    // settings directory and the secret store. They are user-level, outside every catalog, and
    // never create history entries.
    owner!(
        settings::READ,
        ModuleParams,
        |owner, _, params| owner.host.read(owner.service.registry(), params),
        "{module_id, schema, revision, state, fields, profiles}: each field's value, default, source (user or default) and validity, a secret field as {secret_present} only, and each profile's status (ready, incomplete, missing-credentials or incompatible); state is ready, incomplete or incompatible"
    )
    .read(),
    owner!(
        settings::SET,
        SetParams,
        |owner, call, params| {
            owner.host.settings_set(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "validates the named non-secret fields against their declared parameters (a module's settings.fields and settings.profiles.fields are parameter descriptors, checked exactly as an action's are) and commits them together; null returns a field to its default; an endpoint is stored as the URL the transport policy accepts; a secret field is refused; mutation.expected_revision is the module's settings revision; returns {outcome, revision, changed, settings}",
        retries: Owner,
    )
    .reversible(),
    owner!(
        settings::SET_SECRET,
        SetSecretParams,
        |owner, call, params| {
            owner.host.settings_set_secret(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "stores one secret field's value in the secure store and never echoes it; a retry is matched by the setting alone; not-ready names a locked or unavailable store and nothing is kept in plain text",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        settings::CLEAR_SECRET,
        ClearSecretParams,
        |owner, call, params| {
            owner.host.settings_clear_secret(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "removes only that secret from the secure store; an absent secret is a no-op",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        settings::RESET,
        ResetParams,
        |owner, call, params| {
            owner.host.settings_reset(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "deletes the module's stored values and profiles and clears their secrets; the one write an incompatible entry accepts; the revision keeps counting",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        settings::CREATE_PROFILE,
        CreateProfileParams,
        |owner, call, params| {
            owner.host.profile_create(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "a new empty provider profile of a declared adapter with a host-generated profile-<uuid> identity, at most the module's declared maximum; returns it as profile",
        retries: Owner,
    )
    .reversible(),
    owner!(
        settings::REMOVE_PROFILE,
        RemoveProfileParams,
        |owner, call, params| {
            owner.host.profile_remove(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "clears the profile's secrets and removes it and its values, revokes the profile's grants and returns the removed profile",
        retries: Owner,
    )
    .irreversible(),
    // Permissions, resources and capability jobs are answered by the catalog owner too: grants
    // live beside the settings, and the jobs and lanes live there.
    owner!(
        grants::GRANT,
        GrantParams,
        |owner, call, params| {
            owner.host.grant(
                &owner.service,
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "grants one exact scope of a declared capability; only a client with permission authority may, otherwise forbidden; scope is {resource, version, origin} for download-artifact (the declared version from the origin of its pinned URL) or {profile_id, adapter, origin, data, asset_id} for remote-image-request (an existing profile of that adapter whose endpoint has that origin, the capability's data class and an asset of this catalog); clears a matching denial; a scope that already has a live grant returns it as a no-op; returns {grant, outcome, deduplicated}",
        retries: Owner,
    )
    .permissions("granting a permission needs permission authority")
    .irreversible(),
    owner!(
        grants::DENY,
        DenyParams,
        |owner, call, params| {
            owner.host.deny(
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "records that the person did not allow one exact scope; the next consent-required for it reports denied: true; any client may; returns {denial, deduplicated}",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        grants::REVOKE,
        RevokeParams,
        |owner, call, params| {
            owner.host.revoke(
                &mut owner.jobs,
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "marks the grant revoked and cancels the queued and running jobs that depend on it with cancelled: permission revoked; never touches recipes, history or artifacts; any client may; returns {grant, outcome, cancelled_jobs, deduplicated}",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        grants::LIST,
        PermissionList,
        |owner, _, params| owner
            .host
            .list_permissions(owner.service.registry(), params),
        "{grants, denials}: every grant, revoked ones with {revoked: {ms, reason}}, and every recorded denial; none holds a secret"
    )
    .read(),
    owner!(
        host::STATUS,
        ModuleParams,
        owner::module_install::status,
        "{module_id, settings: {state, revision, missing}, resources, permissions: {live, revoked, denials}, jobs, setups?, runtime?, external?}; external, for an external module, is its load state as module.package.list lists it ({module, origin, state: loaded, pending-relaunch or failed, reason?, installed, running, program {state, adapter?, reason?}}), and an id only the module store knows, such as a package installed since launch, answers {module_id, external} alone;permissions counts the module's grants and denials, whose records module.permission.list returns; setups, for a module that declares them, is [{id, state, missing_bytes, staged_bytes, minimum_memory?, fits?, parts: [{name, state, bytes, missing_bytes, staged_bytes, minimum_memory?, resources: [{id, state, bytes, staged_bytes?, job_id?}]}], jobs: [{resource_id, job_id, status}], error?, reason?}], state installed, missing, installing, failed (error the first failure), unavailable (reason no-runtime: this host's inference runtime offers none of a missing part's backends) or cannot-run (reason memory: this machine is below minimum_memory, the largest of its parts'); runtime, for a module that declares local-runtime, is {available, held_bytes, budget_bytes, models: [{resource_id, capability, model, state (loaded or loading), resident_bytes, placement?, loaded_ms?, idle_ms?, in_use?}]}, the resident set as it stands, held_bytes and budget_bytes across every module; reads settings, stats installed markers and reads grants, and loads nothing"
    )
    .read(),
    owner!(
        resources::RESOURCE_LIST,
        ModuleParams,
        |owner, _, params| owner
            .host
            .resource_list(&owner.jobs, owner.service.registry(), params),
        "{resources: [{id, title, version, bytes, sha256, license, provenance, url, state, path?, installed_ms?, job_id?, error?}], storage: {root, used_bytes, quota_bytes}}; state is not-installed, installing, installed or failed; stats only, no hashing"
    )
    .read(),
    owner!(
        resources::INSTALL,
        InstallParams,
        |owner, call, params| {
            owner.host.install(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
            )
        },
        "queues a transfer-lane job that streams into staging, checks the pinned length and SHA-256, asks the module to check the format, checks the storage quota and only then installs; consent-required and resource-limit are reported before anything is queued: consent-required comes first on any machine, its disclosure carrying machine_memory_bytes and fits for a resource that declares a memory minimum, and with a grant held a machine below that minimum is refused resource-limit with data.requirements; an installed resource answers state: installed and a second request joins the running install; returns {module_id, resource_id, state, job_id?, status?, deduplicated}",
        retries: Owner,
    )
    .reversible()
    .network(),
    owner!(
        host::INSTALL_SETUP,
        SetupInstallParams,
        |owner, call, params| {
            owner.host.setup_install(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "installs everything a declared setup still needs, as one request: before anything is queued, a missing download-artifact grant of any resource it would install fails consent-required with data.consent {module_id, setup, grants: [{capability, kind, scope, denied}], disclosure: {module, setup, title, introduction, parts: [{name, purpose, bytes, installed, resources}], bytes, origins, licenses, use_restrictions, minimum_memory?, machine_memory_bytes?, fits?, downloads}, denied}, every missing scope listed so a client grants each with module.permission.grant and asks again; then a missing part this host's inference runtime cannot run, or a machine below the setup's memory minimum, fails not-ready naming it in data.requirements; then the storage quota and the transfer lane's room for every install it would queue are checked (resource-limit, nothing queued); then one module.resource.install job is queued per missing resource in declared order, an install already queued or running is joined and an installed resource skipped; returns {module_id, setup, jobs: [{resource_id, job_id, status}], deduplicated}, jobs empty when nothing is missing; each job is read and cancelled with job.read and job.cancel",
        retries: Owner,
    )
    .reversible()
    .network(),
    owner!(
        resources::REMOVE,
        ResourceParams,
        |owner, call, params| {
            owner.host.remove(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "queues a transfer-lane job that deletes the installed version, first releasing the model a local-runtime capability holds of it and cancelling its load; never touches a catalog, recipe or artifact; returns {module_id, resource_id, state, job_id?, status?, deduplicated}",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        runtime::LOAD,
        LoadParams,
        |owner, call, params| {
            owner.host.runtime_load(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
            )
        },
        "loads the model a local-runtime capability of the module holds, ahead of its first task (a tool's warm-up): a resident model answers state: loaded and counts as used now; a load already queued or running answers state: loading with its job; otherwise the host's local inference runtime (not-ready when this host has none), the installed resource (not-ready with data.requirements) and the resident budget (resource-limit, after releasing least recently used models no task holds) are checked and a module-lane job opens the model, never the owner; returns {module_id, resource_id, state, job_id?, status?}; the job's result is {module_id, resource_id, resident_bytes}; nothing else ever loads a model but a task that uses it"
    )
    .reversible(),
    owner!(
        runtime::UNLOAD,
        UnloadParams,
        |owner, call, params| {
            owner.host.runtime_unload(
                &mut owner.jobs,
                owner.service.registry(),
                params,
                &call.origin,
                &mut owner.announced,
            )
        },
        "releases the model of resource_id, or every model of the module (Unload now), at once, and cancels their queued or running loads with cancelled: unloaded; a task already using a model keeps it until the task ends; announced when something was released or cancelled; returns {module_id, unloaded: [resource_id], cancelled_jobs: [job_id]}"
    )
    .reversible(),
    mutating!(
        "history.undo",
        Navigate,
        history_undo,
        "moves current to its undo parent without adding an entry",
        retries: Catalog,
    )
    .reversible(),
    mutating!(
        "history.redo",
        Navigate,
        history_redo,
        "follows the persisted redo path",
        retries: Catalog,
    )
    .reversible(),
    mutating!(
        "history.restore",
        Restore,
        history_restore,
        "appends a restore action copying the entry's stack and returns the session to current",
        retries: Catalog,
    )
    .reversible(),
    mutating!(
        "version.create",
        VersionCreate,
        version_create,
        "names a retained entry; unique per asset ignoring case; no-op when the name already names that entry; records mutation.actor",
        retries: Durable,
    )
    .reversible(),
    mutating!(
        "version.delete",
        VersionDelete,
        version_delete,
        "removes the name only; the entry stays in history; no-op when absent",
        retries: Durable,
    )
    .reversible(),
    service!(
        "version.list",
        AssetParams,
        |service, _, p| Ok(json!({"versions": service.versions(&p.asset_id)?})),
        "saved versions in creation order with their entry sequence"
    )
    .read(),
    // The preset library is catalog data beside history. None of these methods renders, opens a
    // source or hashes pixels; applying a preset is edit.apply-settings or batch.apply-settings.
    service!(
        "preset.list",
        NoParams,
        |service, _, _| Ok(json!({"presets": service.presets()?})),
        "{presets: [{id, name, group, settings, origin, report, actor, created_ms, updated_ms, unavailable}]} sorted by group, then name, ignoring case; report is the import report's counts {mapped, neutral, unsupported, refused}, or null for a preset created in Luxforge; unavailable names the settings actions this registry cannot apply; no source_text"
    )
    .read(),
    service!(
        "preset.read",
        PresetParams,
        preset_read,
        "{preset}: one record with its full import report and source_text, the imported file's text kept verbatim, or null for a preset created in Luxforge"
    )
    .read(),
    mutating!(
        "preset.create",
        PresetCreate,
        preset_create,
        "{preset, deduplicated}: stores a settings set as a Luxforge preset with origin {kind: luxforge}, report null and mutation.actor as its actor; name is 1..128 and group 1..64 printable characters after trimming, the (group, name) pair is unique ignoring case (a duplicate is a conflict) and the library holds at most 1000 presets (resource-limit); every action and field is checked against the registry",
        retries: Durable,
    )
    .reversible(),
    service!(
        "preset.groups",
        PresetGroups,
        preset_groups,
        "{groups, analysis, photo?, parts?}: the settings groups a preset or Copy settings carries, derived from the registered modules' controls in registry order, and the analysis steps a set may carry. A group is {id, module, module_title, label, title, fields, per_photo, default_checked, unavailable?, kinds, overwritten_by?}: id is <module id>/<the group's id, or its label as a slug> (luxforge.basic/tone), or the module id for its controls outside any group; fields is the preset.capture fields value naming its controls; per_photo is the module's declaration that its values usually belong to one photograph (white balance), so default_checked is false for it and true for every other group; unavailable is the registry's refusal; kinds is, per source kind, {kind, captures, refused?, skipped?}: what capture reads for the group on a photo of that kind (a field a control variant supersedes there is captured as the variant's action, whole: {set-raw: true} for White balance on RAW), why capture refuses it there, and, per other target kind, {kind, all, reasons} for what applying a set captured there skips, by the apply rule (a module that does not apply to the target, a field superseded on it). overwritten_by names the analysis steps writing one of its fields. An analysis step is {id, module, module_title, label, title, writes, overwrites, unavailable?}, overwrites naming the groups a set carrying it cannot carry. With asset_id, photo is {asset_id, entry_id, kind} and each group adds state custom (a captured field differs from its declared default), original or refused, with reason, captured as preset.capture would capture its fields from that entry, and each step adds reason when capture would refuse it, and parts is what edit.apply-settings' paste origin can include from that entry, each {part: crop, perspective or masks, custom: whether it has any}; reads stored payloads only, so it opens no source and renders nothing"
    )
    .read(),
    service!(
        "preset.capture",
        PresetCapture,
        preset_capture,
        "{settings} read from one entry's stack: fields maps field-patch actions to an array of their parameter names or true for all of them, or groups names preset.groups group and analysis-step ids, resolved to the same fields, or changed_from names another entry and every field that differs between the two is read (exactly one of the three); a declared analysis action accepts true and captures an empty step (auto-tone: {}), without analysing this photo; overlap with fields that step overwrites is refused; each field takes the value of its module's one layer, or its declared default when the stack has none; two or more layers are validation: ambiguous; reads stored payloads only, so it opens no source and renders nothing; send the result to preset.create"
    )
    .read(),
    mutating!(
        "preset.update",
        PresetUpdate,
        preset_update,
        "{outcome, preset, deduplicated}: applied when the name, group or settings change, recording mutation.actor and updated_ms; no-op, with nothing written, when they do not; a rename onto another preset's (group, name) pair is a conflict; origin and report are kept",
        retries: Durable,
    )
    .reversible(),
    mutating!(
        "preset.delete",
        PresetDelete,
        preset_delete,
        "{outcome, deleted, deduplicated}: applied and true when the preset existed, no-op and false when it is absent; history entries that applied it are unchanged",
        retries: Durable,
    )
    .irreversible(),
    service!(
        "preset.export",
        PresetParams,
        |service, _, p| value(service.export_preset(&p.preset_id)?),
        "{file_name, content}: the preset as a Luxforge preset document named <name>.lfpreset, which preset.import reads back to the same name, group and settings"
    )
    .read(),
    service!(
        "preset.inspect",
        PresetInspect,
        |service, _, p| service.inspect_import(&p.content, p.file_name.as_deref()),
        "dry run of preset.import that stores nothing: {preset, report}, where preset has the record's shape with id, actor, created_ms and updated_ms null, the file's name and the file's group or Imported, and report is the full per-setting import report; a file that maps nothing still returns its report with empty settings"
    )
    .read(),
    mutating!(
        "preset.import",
        PresetImport,
        preset_import,
        "{preset, report, deduplicated}: reads the text of a Luxforge preset document, a Lightroom XMP preset or a .lrtemplate, at most 1 MiB, and stores its mapped settings with the text kept verbatim and mutation.actor as its actor; the library's name, uniqueness and size rules apply as for preset.create; a file that maps nothing is unsupported-input with the report counts, and a refused import stores nothing",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "preset.import-lut",
        owner::luts::ImportLut,
        owner::luts::import,
        "{preset, deduplicated}: reads a .cube file holding a 3D LUT of 2 to 65 points a side, keeps its table in the catalog as a derived artifact and stores a preset whose set-creative-profile names it, in group Profiles unless group says otherwise; apply it as any preset, with amount for its strength. The table is applied to sRGB-encoded colours; a one-dimensional table, a file that is not a .cube and one past 32 MiB are refused and store nothing; the library's name, uniqueness and size rules apply as for preset.create. The original file is not needed afterwards; reads the file off the catalog owner",
        retries: Durable,
    )
    .reversible(),
    service!(
        "preview.select",
        PreviewSelect,
        preview_select,
        "read-only session selection of one asset, kept per asset in session.preview.selections so a client may preview history on one photo while it edits another; an asset with a selection refuses edits from this client until it returns to current; the current entry selects current, not a historical preview, and returns only that asset; at most 16 assets have a selection at once (resource-limit past it); keep_geometry frames the selected entry with the geometry layers of the entry the session displays of that asset now, recorded as the selection's geometry_from, and the preview, render.sample, render.locate and render.transform of that asset's selection follow it; returns generation and session"
    )
    .reversible(),
    service!(
        "preview.compare",
        PreviewCompare,
        preview_compare,
        "per-client before/after slider; enabled=true fixes the displayed After entry and selects the Original framed by its geometry; enabled=false restores the previous selection; position-only updates move the divider without rendering or advancing generation; position is the Before fraction from 0 to 1, initially 0.5; refuses an open draft; returns generation and session; changes no history"
    )
    .reversible(),
    service!(
        "preview.return-current",
        NoParams,
        preview_return_current,
        "returns every asset to current; returns generation and session"
    )
    .reversible(),
    service!(
        "view.set",
        ViewSet,
        view_set,
        "this client's view: zoom and pan, stored as given in its session and changing no recipe, history, preview content or other client's view; pan is the scroll offset of the zoomed stage's top-left corner from the viewport's top-left, in the desktop's logical layout pixels, where a stage pixel spans percent / 100 / display scale of them (display scale is physical pixels per logical pixel); the desktop draws it clamped to 0..max(0, stage extent × that scale − viewport extent) per axis and centres an axis the stage fits, and ignores it at Fit; returns the session, whose preview.view holds the pan as stored"
    )
    .reversible(),
    service!(
        "workspace.set",
        WorkspaceSet,
        workspace_set,
        "per-client screen preference: panels, canvas mode, the thirds guide, the crop frame's guides, overlays, the photograph shown for reference and the view each declared tab row shows (views, keyed by module and group label path, checked against module.list's descriptors); needs no asset and changes no recipe, history or frame; a refused field writes nothing; returns the session"
    )
    .reversible(),
    owner!(
        "proof.set",
        owner::proofs::ProofSet,
        owner::proofs::set,
        "soft proof: draws this client's previews as a printer's or press's ICC profile prints them, by relative colorimetric intent with black point compensation, until proof.clear or the session ends; paper also shows the paper's white and the ink's black. RGB and CMYK profiles with conversions both ways, at most 16 MiB; the canvas shows sRGB, so a print's colours outside it are cut off. Changes no recipe, history, sample, analysis.request report or export, and stores nothing; returns the session, whose proof is {name, paper}; reads the file off the catalog owner",
    )
    .reversible(),
    owner!(
        "proof.clear",
        NoParams,
        owner::proofs::clear,
        "stop drawing this client's previews as a print (proof.set); nothing happens without one; returns the session",
    )
    .reversible(),
    // The connected clients (`docs/design/mcp.md`, "Core additions"), answered by the owner, which
    // registers every client: metadata only, never what a client asked.
    owner!(
        "session.identify",
        owner::clients::SessionIdentify,
        owner::clients::identify,
        "names the calling client for as long as it is connected, so the desktop's list of connected clients shows it (luxforge-ctl names itself luxforge-ctl); label is 1 to 64 characters, not all whitespace and without control characters; a later call replaces the label; returns {client_id, label}, client_id being this client's number as session.clients lists it; records a session.identify event naming client_id"
    )
    .reversible(),
    owner!(
        "session.clients",
        NoParams,
        owner::clients::list,
        "{clients: [{client_id, label?, authority, transport, connected_at, last_request_at?, requests}]}: every other client the owner serves, in the order they connected, without the caller and the desktop's own client; label is what the client named itself with session.identify, absent until it does; authority is edit or permissions; transport is loopback (a live-session connection such as luxforge-ctl's), stdio (a JSON-lines stream such as luxforge-json's) or desktop-internal (a client the host runs in its own process); connected_at and last_request_at are milliseconds since the Unix epoch, last_request_at absent before its first request; requests counts the requests the owner has taken from it; metadata only, never what a request asked or answered; changes nothing. The log records a transport client's connection as a session.connect event and its disconnection as a session.disconnect event, each with an empty request_id and naming client_id, so a reader follows the list with events.wait"
    )
    .read(),
    owner!(
        "session.disconnect",
        owner::clients::SessionDisconnect,
        owner::clients::disconnect,
        "permission authority only (the desktop's own client): closes another client's connection, the client_id session.clients lists; its session ends exactly as its own disconnection ends it: its draft ends, the clients jobs it alone wanted stop, and its held events.wait or job.wait is dropped; a live-session connection is closed at once, and a JSON-lines stream answers its next request protocol with data.reason disconnected and ends; an edit client is refused forbidden; the caller's own client_id, or one that is not connected (or the desktop's own), is refused validation naming the client; returns {client_id}; records a session.disconnect event under this request naming the disconnected client_id"
    )
    .permissions("disconnecting a client needs permission authority")
    .irreversible(),
    service!(
        "session.state",
        NoParams,
        |service, session, _| session_value(service, session),
        "this client's selection, view, workspace state (with the views its tab rows show) and session revision, and renderer {record, reason}: which renderer draws the desktop's picture on this machine, the same in every client's session and set by no method (schema.list's renderer block lists its values, and the reasons an export's result names in the same shape)"
    )
    .read(),
    service!(
        "resources.read",
        NoParams,
        |service, _, _| value(crate::resources::read(service.render_context())),
        "what the operating system accounts to this process: {monotonic_ns, cpu: {time_ns, logical_cpus}, memory: {kind, bytes, peak_bytes, resident_bytes}, gpu: {time_ns, allocated_bytes, unified_memory}, budgets: {colour_scratch, spatial} each {target_bytes, in_use_bytes, peak_bytes}}; times are nanoseconds and sizes bytes; memory.kind is footprint (macOS, Activity Monitor's Memory, including GPU allocations on unified memory), resident (Linux) or private (Windows); time counters are cumulative, so a rate comes from two reads: CPU percent of one core is 100 × Δcpu.time_ns / Δmonotonic_ns, up to 100 × logical_cpus, and GPU percent is the same over gpu.time_ns; monotonic_ns means something only as a difference; a counter the platform cannot give is omitted and its object's unavailable maps its key to the reason; takes no parameters, needs no asset, emits no event and changes nothing"
    )
    .read(),
    service!(
        "draft.begin",
        DraftBegin,
        draft_begin,
        "opens this client's one draft of that action, bound to the asset's current revision; refused while a draft is open or a historical entry is previewed, and, in its commit's words, for an action whose module does not apply to the asset's source kind"
    )
    .reversible(),
    // Written out rather than through `service!`, whose parse would copy the posted fields: this
    // handler takes them out of its request instead ([`draft_set`]).
    MethodSpec {
        name: "draft.set",
        params: &<DraftSet as HostParams>::SCHEMA,
        notes: "validates the named fields against the action's parameters and merges them into the draft; an invalid field, or one superseded on the draft's target (refused in its commit's words), changes nothing",
        handler: Handler::Service(draft_set),
        retries: Retries::None,
        effects: Effects {
            change: Change::Something { reversible: true },
            network: false,
        },
        permission_only: None,
        images: &[],
        developer_only: false,
    },
    service!(
        "draft.read",
        DraftParams,
        draft_read,
        "the draft with conflicted recomputed against the asset's current revision"
    )
    .read(),
    service!(
        "draft.cancel",
        DraftParams,
        draft_cancel,
        "ends the draft and commits nothing"
    )
    .reversible(),
    mutating!(
        "draft.commit",
        DraftCommit,
        draft_commit,
        "runs the draft's action with its accumulated fields and ends the draft; a conflicted draft or a mismatched expected_revision is refused and the draft is kept",
        retries: Owner,
    )
    .reversible(),
    service!(
        "draft.reapply",
        DraftParams,
        draft_reapply,
        "rebases the draft on the asset's current revision, keeping and revalidating only the fields this client set"
    )
    .reversible(),
    // Planned on the owner; every sample is read by the owner's tile service.
    planned!(
        "render.sample",
        RenderSample,
        render_sample,
        "one pixel of the session's selected entry, or of an open draft's effective recipe, read off the catalog owner by its tile service: on the desktop from a GPU tile render of the stack, the byte the picture shows there at 100%, and otherwise by the reference renderer, which through a spatial layer renders that layer's whole frame; names the entry and snapshot it was planned against and the renderer that drew it, {record: gpu or reference, reason}, the reason naming why the GPU did not; its response sequence is the event sequence when it was planned; resource-limit means too many pixel reads are already waiting"
    )
    .read(),
    service!(
        "render.locate",
        RenderLocate,
        render_locate,
        "the content pixel, the source after EXIF orientation, that one output pixel shows"
    )
    .read(),
    service!(
        "render.transform",
        RenderTransform,
        render_transform,
        "the identity-stamped geometry tail, {entry_id, snapshot_id, source_fingerprint, draft?, content, output, mapping, mapping_sha256}, in continuous pixel-center coordinates, so a gesture maps pointer positions between the content stage and the rendered image without asking per move; a draft whose base revision changed returns conflict until reapplied"
    )
    .read(),
    owner!(
        "events.since",
        owner::EventsSince,
        owner::events_since,
        "gap=true requires an asset.state refresh"
    )
    .read(),
    owner!(
        "events.wait",
        owner::EventsWait,
        owner::events_wait,
        "a long poll that answers as events.since does, {events, current_sequence, gap}, as soon as the log holds an event after `after` (one naming asset_id when it is given) or gap is true, and otherwise, when timeout_ms (0 to 30000, default 10000) passes, with no events; 0 answers at once; the owner holds the wait without blocking, at most one per client, so a second events.wait from a client answers its earlier one at once with what it has, and a disconnect drops it; a JSON connection serves one request at a time, so a client that waits on it uses a second connection for anything else"
    )
    .read(),
    // The analysis methods are answered by the catalog owner, because the job store, the worker
    // slots and every client's draft live there. They mutate nothing and emit no event.
    owner!(
        "analysis.request",
        owner::AnalysisRequest,
        owner::analysis_request,
        "queues the exact RGB histogram and output-clipping reduction of one evaluated stack and returns the job as job.read does, promptly, with the report as its result when one is already kept; target is {kind:current}, {kind:entry,entry_id} or {kind:draft,draft_id} for this client's own draft; identical identities share one job; only ready carries counts, so no status can be read as an empty histogram"
    )
    .read(),
    // Export (`docs/design/export.md`, `docs/design/export-settings.md`): the owner plans in
    // O(layers) and checks the settings, the folder and the destination; the render, encode and
    // write run on its export lane. The presets live beside the preferences.
    owner!(
        "export.plan",
        owner::export::ExportPlanParams,
        owner::export::plan,
        "{asset_id, entry_id, snapshot_id, stage: {width, height}, output: {width, height}, physical?: {inches: {width, height}, centimetres: {width, height}}, suggested, stem, name, estimate, notices: [{code, message, refuses, bytes?}], stale}: what an export of a saved entry, the current entry unless entry_id names another, with settings would be, rendering and preparing nothing; stage is the output stage of the entry's compiled recipe, after orientation, transforms and crop; output is the size settings.size gives it, scaled by one factor never above 1 and rounded to whole pixels; physical is the output's size at settings.pixels_per_inch, each to a hundredth, present only when a density is set; stem is what the file is named from, the original's stem or, for a merge's result, its first input's with -hdr or -pano, null when there is none; name is <stem><suffix>.<extension>, each run of whitespace in both made one -; suggested is the absolute path of name in settings.folder (each photograph's original's folder for original), counting up <stem><suffix>-2.<extension> and so on past taken names and reading at most 64, or null when every one is taken, the folder is missing or there is no stem; estimate is the bytes the encoder holds beyond the streamed bands, the encoders' own figures (an optimised JPEG's coefficient arrays, about 12 bytes an output pixel at 444 and 6 at 420; a size-limited JPEG's output frame at 4 bytes a pixel, those arrays when optimised and twice limit_bytes; a WebP's frame, libwebp's state, about 4 bytes a pixel or 11 optimised, and limit_bytes when set; 0 for a streamed JPEG or a TIFF); notices: large-image (not refusing, with bytes, the estimate) when an optimised JPEG, a size-limited output or a WebP is above 24,000,000 pixels, with no memory cap, webp-too-large (refusing) when a WebP side is above 16383 px, the format's limit, tiff-too-large (refusing) when a TIFF could pass the format's 4 GiB, folder-missing (refusing) when the folder is not an existing directory or a derived photograph names original; a refusing notice is what export.write and batch.export refuse with, validation with data.notice its code; stale lists the entry's stale frozen patches an export must acknowledge; a stack the host cannot evaluate is refused with its reason; settings are refused by name as schema.list's export_settings describes"
    )
    .read(),
    owner!(
        "export.write",
        owner::export::ExportWrite,
        owner::export::write_file,
        "writes one saved entry's exact render, the current entry unless entry_id names another, with settings, to a new file at destination: an absolute path whose extension matches settings.format (.jpg or .jpeg, .webp, .tif or .tiff, any case) and whose parent directory exists, at which nothing exists (conflict otherwise, and nothing is ever replaced); settings.folder and settings.suffix are what export.plan suggested destination from and are checked, but destination names the file; a notice export.plan shows as refusing is refused with validation and data.notice its code; every format, size, quality, chroma, optimise, size limit, sharpening, metadata level and density is written: settings.sharpen sharpens the output after resizing, at its own size, on luminance only and on its encoded codes, so it adds no colour fringes (the reference sharpens the codes of its output, the GPU in the last sweep of its cuts); a JPEG without a size limit and a TIFF take the output's rows as they render, while a size-limited JPEG and a WebP hold the output frame, a size limit searching quality, at most 8 attempts, for the best file of at most limit_bytes, and failing the job with validation and data.code limit-unreachable when quality 10 does not fit; settings.metadata chooses the original's supported EXIF fields written, in every format (none writes no EXIF; every other level also writes the structural fields), every file carries the sRGB profile, and settings.pixels_per_inch sets a JPEG's JFIF density and a TIFF's resolution tags, which size the file in viewers such as Preview and in print, null a unitless 1:1 aspect ratio, while a WebP carries no density; the GPU renders the output at its size in tiles that the encoder takes as they arrive, within the display limit of the reference renderer's export, identical run to run on one machine and driver and allowed a last-digit difference across machines, and reference: true asks for the reference renderer's export instead, the CPU render every GPU output is measured against; the reference also renders when the host has no GPU (luxforge-json), and when the GPU cannot render the stack, before or part-way through, which starts the export again from nothing so one file is never two renderers' pixels; while it runs, job.read's progress is determinate, in whole percent and never going back, its message the phase: rendering, resampling (the reference reducing the render to a smaller output, and sharpening it when settings.sharpen asks; the GPU resamples and sharpens within its tiles), encoding, optimising (an optimised JPEG's passes), limiting k/8 (a size limit's attempts) and writing; a ready job's result is {path, bytes, width, height, format, quality? (a JPEG's or WebP's, under a size limit the one the search chose; absent for a TIFF), optimised, metadata (the EXIF fields kept), renderer, acknowledged_stale}, renderer {record, reason} naming the renderer that wrote the file: {gpu, null}, or the reference with the reason it rendered (schema.list's renderer block), null on a host with no GPU; the entry is frozen when accepted, so later commits never change it; queues one job on the export lane (one running, four waiting, resource-limit beyond), read with job.read and cancelled with job.cancel, and returns {job_id, status, asset_id, entry_id, snapshot_id, destination, width, height, settings, reference, acknowledged_stale, deduplicated}; a retry with the same request id and parameters is answered from the stored answer and writes no second file; an unprepared source is preparation-required with its job; a finished export records an event",
        retries: Owner,
    )
    .irreversible(),
    owner!(
        "export.presets.list",
        NoParams,
        owner::export::presets_list,
        "{presets: [{preset_id, name, builtin, settings}]}: the built-in presets first, luxforge.web (Web: JPEG, long edge 2048 px, quality 80, optimised, 420, copyright, suffix -web), luxforge.print (Print: full-size JPEG, quality 95, 444, no_location, 300 ppi, suffix -print) and luxforge.master (Master: full-size 16-bit TIFF, lossless compression, all, 300 ppi, suffix -master), each saving to the original's folder, then the person's own by name ignoring case, from export-presets.json beside the preferences; settings are ExportSettings as schema.list's export_settings describes; a document this build cannot read is refused as incompatible, naming it, and kept unchanged; a host with no configured preference directory lists only the built-in presets; reads no catalog and creates no file"
    )
    .read(),
    owner!(
        "export.presets.create",
        owner::export::PresetCreate,
        owner::export::presets_create,
        "{preset, deduplicated}: store a preset of the person's own, {preset_id (export-preset-<32 hex>), name, builtin: false, settings}; name is 1..64 characters with no control character and no leading or trailing space, and unique ignoring case across every preset, built-in ones included (conflict otherwise); settings are checked as export.write checks their shape; at most 100 presets of the person's own (resource-limit); a document this build cannot read is refused as incompatible and kept unchanged; announced; needs a configured application preference directory",
        retries: Owner,
    )
    .reversible(),
    owner!(
        "export.presets.update",
        owner::export::PresetUpdate,
        owner::export::presets_update,
        "{preset, deduplicated}: rename a preset of the person's own, replace its settings, or both, under the rules export.presets.create applies; a built-in preset, or an id no preset has, is refused as validation; announced; needs a configured application preference directory",
        retries: Owner,
    )
    .reversible(),
    owner!(
        "export.presets.delete",
        owner::export::PresetDelete,
        owner::export::presets_delete,
        "{outcome, deleted, deduplicated}: remove a preset of the person's own: applied and true when it was there, no-op and false when it was not; a built-in preset is refused as validation; announced when it was there; needs a configured application preference directory",
        retries: Owner,
    )
    .irreversible(),
    service!(
        "artifact.status",
        NoParams,
        |service, _, _| service.artifact_status(),
        "the catalog's derived-artifact root and its state (absent, ready, missing or foreign), the catalog_id its manifest must name, and how many artifacts entries reference, how many a collection would remove and their recorded bytes; reads the manifest and counts rows only"
    )
    .read(),
    service!(
        "artifact.inspect",
        ArtifactInspect,
        |service, _, p| service.inspect_artifact(&p.artifact_id),
        "one artifact's record (hash, bytes, kind, dimensions, colour, publishing module, time), whether its file is present, missing or of the wrong length, how many entries reference it and whether a task of this process published it; stats only"
    )
    .read(),
    // Collection runs on the source worker and is read with job.read, so the catalog owner
    // answers it. It emits its event when the request is accepted.
    owner!(
        "artifact.collect",
        owner::Collect,
        owner::artifact_collect,
        "removes the rows of artifacts no entry references and no task of this process published, and of derived sources no photograph holds and no writer of this process published, then queues a source job that removes their files, object and source files without a row, staged files older than an hour and the candidate directories no task job of this process holds; nothing an entry or a photograph's source references is touched; returns {job_id, status, deduplicated} and the job result counts {rows, objects, temporary, source_rows, source_objects, candidates}",
        retries: Durable,
    )
    .irreversible(),
    // The catalog's methods. Each is declared once in `catalog_types::api` (its parameter struct,
    // answer, errors and notes) and registered here, naming the parameter struct and the handler by
    // path (`crate::catalog_types::api::PickSet`, `owner::library::pick_set`). A mutation declares
    // `retries: Owner`.
    // The index lane: volumes, folders on disk, indexed folders and listings.
    owner!(
        "volume.list",
        params::NoParams,
        owner::files::volume_list,
        "{volumes: [{volume: {id, mount_point, label, removable, platform_id?, last_seen_ms}, offline, card, startup}]}: the mounted volumes, the startup disk first, each with whether it is a card (a DCIM folder at its root), then the volumes the catalog knows that are not mounted, offline; answered from what the index lane last surveyed of each volume still in the mount table, which is read without waiting on any file system, so a volume mounted since appears on a later call"
    )
    .read(),
    owner!(
        "disk.folders",
        crate::catalog_types::api::DiskFoldersParams,
        owner::files::disk_folders,
        "{path, folders: [{name, path}], truncated}: the immediate subfolders of an absolute folder in name order, without hidden and system folders, packages, other applications' caches and Luxforge's own directories, following no link; at most 2,000 folders from 50,000 entries, truncated past them; validation for a file, a package or a cache; read on the index lane's query thread, resource-limit when 16 calls already wait for it"
    )
    .read(),
    owner!(
        "card.list",
        params::NoParams,
        owner::files::card_list,
        "{cards: [{volume, dcim, files?, cameras}]}: the mounted volumes with a DCIM folder at their root; files is what the last listing of the card found and cameras the bodies its headers name (at most 16)"
    )
    .read(),
    owner!(
        "device.list",
        params::NoParams,
        owner::files::device_list,
        "{supported, devices: [{device: {id, name, kind: camera|phone}, state: ready|listing|locked|unavailable, part_reads, readable, listing_complete, files?, cameras, hidden?: {count}, link?: {mbit_per_s, slow}}]}: the cameras and phones connected by cable, answered from what the device port's notifications last said, never by asking a device; a full card can take minutes to list, so a device is readable, browsed and refreshed, from the first files it reports, its state listing and listing_complete false while files and hidden count those found so far; supported says whether this platform reaches devices at all; none while the sources.devices flag is off, which starts no device port; part_reads is null until a device's session is open; files and cameras from its last listing (at most 16 bodies); hidden counts its items of kinds Luxforge does not list; link is the USB link it negotiated, in megabits per second, absent where the platform does not say, and slow a hint that a USB 3 cable plugged directly into this computer may be faster: linked at 480 or less, declaring USB 2.10 or later, with a USB 3 port here; a device connected or ready is listed as an index-refresh job once the index lane runs or a client has asked about the disk, as a card mounted is"
    )
    .read(),
    owner!(
        "device.sync",
        crate::catalog_types::api::DeviceSyncParams,
        owner::files::device_sync,
        "copies every file off the connected device device_id (an id of device.list) into folder as a device-sync job, answering {job_id, status, deduplicated} at once: photographs, videos and every other file the device's own listing reports but names starting with a dot, each at the device's own place under the folder (<folder>/DCIM/100_FUJI/DSCF0001.RAF); nothing is added to the catalog or the index, no pick changes, the device need not have been browsed, and nothing is written to, deleted from or changed on it; targets, when given, copies only the listed files it names, to the same places by the same rules: {kind: files, file_ids} exactly those, {kind: selection} the caller's selected rows and {kind: view} every file its view shows, each RAW file with the JPEG of its RAW+JPEG pair unless the view's filter keeps kinds [raw] only; a target the device no longer holds is a failure in the result; a file already there with the same length is skipped without reading the device, and anything else already there is a conflict, left as it is; each copy goes to a hidden temporary file in its folder, is flushed, given the device's date, read back and compared by SHA-256 with the bytes the device sent (a device without part reads fetches whole files, held to the listed length alone), and renamed without replacing anything; read at background priority in ranges of at most 4 MiB; the result is {device_id, folder, files, copied, skipped, not_copied, conflict_count, conflicts: [path], failed_count, failed: [{path, error}], bytes, stopped?}: files counts every file, or every one targets named, not_copied those neither copied nor skipped, conflicts and failed name the first 100 of each by their paths on the device, and stopped says why the copy ended early (the device disconnected or locked, or the folder's volume filled up or went away), the job then ending ready with what it copied; validation for a relative folder, for targets that name nothing or a file that is not this device's, and for a selection or view without a view; resource-limit past 50,000 targets; not-ready while the sources.devices flag is off; source-unavailable for a device not connected or locked; read-error for a folder that cannot be made or written; resource-limit, failing the job with nothing copied, when what is to be copied does not fit the folder's volume (data copy_bytes, available_bytes, folder); one job per device: the same folder and files answer the job already running, another folder or other files are conflict (data job_id, folder), as is a selection in a stale view; the job waits for a device still reporting its files to report them all, saying how many it has so far; its progress is a fraction by bytes and \"Copying N of M\"; job.cancel stops at the next range, deleting its temporary file and keeping every copy put in place; the job records one event as it ends, however it ends, naming its job_id"
    )
    .irreversible(),
    owner!(
        "card.sync",
        crate::catalog_types::api::CardSyncParams,
        owner::files::card_sync,
        "copies every file off the mounted card volume_id (a volume of card.list) into folder as a card-sync job, answering {job_id, status, deduplicated} at once, as device.sync copies a connected device but read straight from the volume: every regular file under the volume's root, photographs, videos and others, but names starting with a dot, whatever is inside a folder so named (.Spotlight-V100, .fseventsd, .Trashes) and System Volume Information, no link followed, each at the card's own place under the folder (<folder>/DCIM/100_FUJI/DSCF0001.RAF); nothing is added to the catalog or the index, no pick changes, the card need not have been browsed, and nothing is written to, deleted from or changed on it; targets, when given, copies only the listed files it names by the same rules: {kind: files, file_ids} exactly those, {kind: selection} the caller's selected rows and {kind: view} every file its view shows, each RAW file with the JPEG of its RAW+JPEG pair unless the view's filter keeps kinds [raw] only; a target the card no longer holds is a failure in the result; a file already there with the same length is skipped unread, and anything else already there is a conflict, left as it is; each copy goes to a hidden temporary file in its folder, is flushed, given the file's modification time, read back and compared by SHA-256 with the bytes read, and renamed without replacing anything; the result is device.sync's with volume_id in place of device_id: {volume_id, folder, files, copied, skipped, not_copied, conflict_count, conflicts: [path], failed_count, failed: [{path, error}], bytes, stopped?}, paths from the volume's root, a folder that could not be read among the failures, and stopped saying why the copy ended early (the card was taken out, or the folder's volume filled up or went away), the job then ending ready with what it copied; validation for a relative folder, one with a .. part or one on the card itself, for targets that name nothing or a file that is not on this card, and for a selection or view without a view; resource-limit past 50,000 targets, 500,000 files or 100,000 folders; source-unavailable for a card that is not mounted; read-error for a folder that cannot be made or written; resource-limit, failing the job with nothing copied, when what is to be copied does not fit the folder's volume (data copy_bytes, available_bytes, folder); one job per card: the same folder and files answer the job already running, another folder or other files are conflict (data job_id, folder), as is a selection in a stale view; its progress is a fraction by bytes and \"Copying N of M\"; job.cancel stops at the next 4 MiB, deleting its temporary file and keeping every copy put in place; the job records one event as it ends, however it ends, naming its job_id"
    )
    .irreversible(),
    owner!(
        "index.folders",
        params::NoParams,
        owner::files::index_folders,
        "{folders: [{path, volume_id, added_ms, actor, offline, files?, listed_ms?, watching, unwatched?, stale?}]}: the indexed folders in path order; offline when a folder is not there and its volume is not mounted; files and listed_ms from its last complete listing; watching when the platform's change notifications keep its rows current, else unwatched says why (not yet listed, offline, on a network volume, a platform limit); stale (omitted while false) when a listing the index lane ran on its own, an index-refresh job no request started, was cancelled or failed: the folder is listed again before its next change is applied and as the catalog next opens, and is current once a listing of it completes"
    )
    .read(),
    owner!(
        "index.refresh",
        crate::catalog_types::api::IndexRefresh,
        owner::files::index_refresh,
        "lists a source again — {kind: indexed-folder, path}, {kind: card, volume_id}, {kind: device, device_id}, {kind: folder, path} or {kind: all-indexed} — as an index-refresh job, answering {job_id, status, deduplicated} at once (a source already waiting or running answers its job); the job reads the headers of new and changed files only, carries moved files' rows, drops vanished ones and reports {roots, files, added, changed, moved, removed, unreadable, headers_read, offline?, missing?, hidden?, headers_pending?, listing_complete?}; a connected device still reporting its files is listed as it reports them, nothing being removed until it has reported them all, and a job that ends before then, to let other listings in, says listing_complete false and another follows without a request; a connected device is listed through its port, a row per supported file from its listing first, then its headers through ranged reads newest first, reconciling by its files' lengths and dates; hidden counts its items of other kinds, and headers_pending says why its headers wait (a device without part reads); follows no link, crosses no volume, skips packages, caches, hidden and system folders and Luxforge's own directories; resource-limit past 500,000 files or 16 waiting listings; source-unavailable for an offline or missing folder or card, or a device not connected, locked, that has reported no file yet, or that leaves mid-listing; progress on the activity board, cancelled with job.cancel keeping what was committed; each committed batch records one event naming the index_revision it left and the job_id, and the job one more as it ends, however it ends, naming its request, its job_id and the index_revision it left"
    )
    .read(),
    owner!(
        "index.add-folder",
        crate::catalog_types::api::IndexAddFolder,
        owner::files::index_add_folder,
        "adds a folder, with its subfolders, to the indexed folders as one library change and starts listing it, answering {change: {outcome, change?, items, deduplicated}, folder: {path, volume_id, added_ms, actor, offline, files?, listed_ms?}, job_id?}; a folder already indexed changes nothing; validation for a relative path, a file, a package, another application's cache or Luxforge's own directories; conflict, naming it in data.folder, for a folder inside or around an indexed one; library.undo removes it and forgets its rows",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "index.remove-folder",
        crate::catalog_types::api::IndexRemoveFolder,
        owner::files::index_remove_folder,
        "removes an indexed folder as one library change, answering {outcome, change?, items, deduplicated}: its listing stops and its rows are forgotten unless another root lists them; nothing on disk changes; a folder that is not indexed changes nothing; library.undo adds it back and lists it again",
        retries: Durable,
    )
    .reversible(),
    // The preview lane: previews and 100% regions.
    owner!(
        "preview.read",
        crate::catalog_types::api::PreviewRead,
        owner::previews::preview_read,
        "a cached preview's path, size, origin and whether it is approximate, or the job that makes it and the best preview cached meanwhile, with fallback_current saying whether that fallback shows what was asked for, edits included: a file's other stage, a photograph's same entry at another tier or renderer generation, or its camera preview while the entry is its Original, never an earlier entry's render or an edited entry's camera preview; a file's tiers are grid (at most 512 px, first its thumbnail stage, origin exif-thumbnail, then its embedded preview) and loupe (its largest embedded preview, at most 2560 px, never enlarged), every one upright; a RAW with no usable embedded preview is developed neutrally, one RAW at a time, for a visible or look-ahead request (origin developed) and is not-ready for a background one; the job (preview-extract) is shared by every request for the same file and tier and read by the clients that asked, its result is the preview, and a client's job.cancel or disconnect releases only its own interest: the task is removed or stopped once no request or view wants it, and another client's job.cancel is conflict while one waits; a file the index does not hold, or tier large, is validation; a file that cannot give the tier keeps its own error (a corrupt file invalid-input, a camera Luxforge cannot develop unsupported-input, naming why) and is answered at once until it changes; resource-limit past 20,000 queued tasks; a developed photograph's tiers ({kind: photo, asset_id, entry_id?}) are grid (512 px) and large (2048 px), rendered from its current or named entry at full resolution by the owner's tile service, the GPU on the desktop, or by the reference renderer, and area-averaged to the tier, renderer {record, reason} naming which as an export's result does (job preview-render, one per tier, shared and cancelled as a file's is, an edit's background re-render of a tier having its own job that any client may cancel, 2,000 renders waiting at most; its camera preview is the fallback until its first render); approximate is always false; renderer is present only on a photograph's rendered tier"
    )
    .images(&["preview.path", "fallback.path"])
    .read(),
    owner!(
        "preview.region",
        crate::catalog_types::api::PreviewRegion,
        owner::previews::preview_region,
        "starts a preview-region job and answers {job_id, status, deduplicated}; its result is {item, rect, frame, path, width, height, origin}: the 100% region of a file ({kind: file, file_id}) or of a developed photograph's original ({kind: photo, asset_id, entry_id?}), from the embedded full-size preview decoded for that rectangle alone (origin embedded; a JPEG original is its own) or from a neutral development of the frame, one RAW at a time, kept for the next region of the same frame (origin developed); rect is in the source's upright full-resolution pixels, or in frame when named, whose centre is mapped into the source's frame at 1:1; the answer's rect is clamped and in the answer's frame; path is a quality-95 JPEG valid until this client's next region; a client's next region cancels its previous one; regions run one at a time on their own worker, at most 9 waiting (resource-limit past it); a rectangle of no pixels, one starting outside its frame or past 32 MiB of pixels is refused; a changed or missing file is source-unavailable; job.cancel stops it"
    )
    .read(),
    // Picks and the library journal.
    owner!(
        "pick.set",
        crate::catalog_types::api::PickSet,
        owner::library::pick_set,
        "picks or clears files as one library change, answering {outcome, change?, items, deduplicated}; a pick keeps the file's path and signature with its actor, request and time until it is developed or cleared, and picking a file already picked keeps its pick; targets are files by path or index row, or the files selected in the caller's view; resource-limit past 50,000 files",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "pick.list",
        crate::catalog_types::api::PickList,
        owner::library::pick_list,
        "{picks: [{path, signature, volume_id, actor, request_id, picked_ms, file_id?}], next_after?}: the picks in path order after the path after, every pick or those of a folder (with its subfolders when asked) or a card; file_id is the file's index row when the index lists it"
    )
    .read(),
    owner!(
        "library.journal",
        crate::catalog_types::api::LibraryJournalParams,
        owner::library::library_journal,
        "{changes: [{sequence, actor, request_id, method, label, time_ms, item_count, undoes?, redoes?, undone_by?}], next_after?}: library changes after the sequence after, oldest first, without their rows; next_after continues a full page"
    )
    .read(),
    owner!(
        "library.inspect",
        crate::catalog_types::api::LibraryInspect,
        owner::library::library_inspect,
        "{change, rows: [{item: {kind, ...}, before, after}]}: one library change with each item's value before and after, null for absent, in the order the change applied them"
    )
    .read(),
    owner!(
        "library.undo",
        crate::catalog_types::api::LibraryRequest,
        owner::library::library_undo,
        "reverts the calling actor's latest library change not yet undone by appending its inverse, answering {outcome, change?, items, deduplicated}, no-op when there is none; conflict, naming the items in data.items, when a later change touched them or their values are no longer the ones it left",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "library.redo",
        crate::catalog_types::api::LibraryRequest,
        owner::library::library_redo,
        "reverts the calling actor's latest undo not yet redone, made since its latest new change, under the same rule as library.undo",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "catalog.info",
        params::NoParams,
        owner::library::catalog_info,
        "{path, catalog_id, format, index_format, counts: {photographs, recently_developed, removed, removed_merges, unavailable, folders, collections, picks, indexed_folders, library_changes}, index: {path, bytes, files}, previews: {path, bytes, files}}: the catalog's path, identity and formats, the counts behind the Catalog sources (photographs and unavailable ones exclude the removed; recently developed is the last 30 days; removed_merges is how many removed photographs are saved merges' results, which emptying Removed discards), the index database's size and the files it lists, and the preview cache's bytes and files as its rows record them"
    )
    .read(),
    // Catalog folders and collections.
    owner!(
        "folder.list",
        params::NoParams,
        owner::library::organize::folder_list,
        "{folders: [{id, name, parent_id?, created_ms, event?: {start_ms, end_ms, event_id?}, count, year?}]}: every catalog folder, parents before children; siblings are ordered by name: years (exactly four digits) newest first, then day folders (a day of 1 to 31 without a leading zero and an English short month, \"12 Sep\") in calendar order, then every other name ignoring case; count is the photographs directly in it, removed ones excepted, and year the capture year of its earliest dated photograph"
    )
    .read(),
    owner!(
        "folder.create",
        crate::catalog_types::api::FolderCreate,
        owner::library::organize::folder_create,
        "makes an empty catalog folder in parent_id's folder or at the top level as one library change, answering {change: {outcome, change?, items, deduplicated}, folder, deduplicated}; the name is trimmed, 1 to 128 characters without control characters (validation), and unique among its siblings ignoring case (conflict naming the clash); an unknown parent is validation; nothing on disk changes",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "folder.rename",
        crate::catalog_types::api::FolderRename,
        owner::library::organize::folder_rename,
        "renames a catalog folder as one library change, answering {outcome, change?, items, deduplicated}; the name follows folder.create's rules (validation, conflict naming the clash), an unknown folder is validation and the same name is a no-op; nothing on disk changes",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "folder.move",
        crate::catalog_types::api::FolderMove,
        owner::library::organize::folder_move,
        "nests a catalog folder in parent_id's folder, or at the top level without it, as one library change, answering {outcome, change?, items, deduplicated}; a move into itself or a folder inside it, and an unknown folder or parent, are validation; a sibling of the same name ignoring case is conflict",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "folder.merge",
        crate::catalog_types::api::FolderMerge,
        owner::library::organize::folder_merge,
        "moves every photograph of folder_id, removed ones too, into into_id, then its subfolders under into_id, then deletes folder_id, as one library change whose undo restores all three, answering {outcome, change?, items, deduplicated}; a merge into itself or a folder inside it and an unknown folder are validation; a subfolder whose name into_id already holds is conflict naming it; more than 50,000 items is resource-limit",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "folder.delete",
        crate::catalog_types::api::FolderDelete,
        owner::library::organize::folder_delete,
        "deletes an empty catalog folder as one library change, answering {outcome, change?, items, deduplicated}; a folder any photograph (removed ones included) or folder is in is conflict saying what it holds; an unknown folder is validation",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "asset.move",
        crate::catalog_types::api::AssetMove,
        owner::library::organize::asset_move,
        "moves the photographs targets names into the catalog folder folder_id as one library change, answering {outcome, change?, items, deduplicated}; photographs already there are left out, and none to move is a no-op; targets are photographs by asset_ids, by their originals' paths or index rows, or the photographs selected in the caller's view; an unknown folder or photograph is validation; resource-limit past 50,000; nothing on disk changes",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.list",
        params::NoParams,
        owner::library::organize::collection_list,
        "{collections: [{id, name, parent_id?, kind: collection | smart | group, query?, created_ms, count?}]}: every collection, smart collection and group, parents before children and siblings by name ignoring case; count is a plain collection's members, removed photographs excepted, and query a smart collection's stored query"
    )
    .read(),
    owner!(
        "collection.create",
        crate::catalog_types::api::CollectionCreate,
        owner::library::organize::collection_create,
        "makes a plain collection (kind collection) or a group (kind group) in the group parent_id or at the top level as one library change, answering {change: {outcome, change?, items, deduplicated}, collection, deduplicated}; the name is trimmed, 1 to 128 characters without control characters (validation), and unique among its siblings of every kind ignoring case (conflict naming the clash); a parent that is unknown or not a group is validation",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.create-smart",
        crate::catalog_types::api::CollectionCreateSmart,
        owner::library::organize::collection_create_smart,
        "saves query as a smart collection in the group parent_id or at the top level as one library change, answering as collection.create; the query is stored as given with its defaults and must be one browse.view accepts over photographs: an event, folder or card source (files) is validation, as is a {kind: collection} source naming a smart collection, a group or an unknown collection, and a {kind: catalog-folder} source naming an unknown folder; names as collection.create",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.update-smart",
        crate::catalog_types::api::CollectionUpdateSmart,
        owner::library::organize::collection_update_smart,
        "replaces a smart collection's query as one library change, answering {outcome, change?, items, deduplicated}; the query is checked as collection.create-smart's; a collection that is unknown or not smart is validation",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.rename",
        crate::catalog_types::api::CollectionRename,
        owner::library::organize::collection_rename,
        "renames a collection, smart collection or group as one library change, answering {outcome, change?, items, deduplicated}; the name follows collection.create's rules (validation, conflict naming the clash); an unknown collection is validation and the same name a no-op",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.move",
        crate::catalog_types::api::CollectionMove,
        owner::library::organize::collection_move,
        "moves a collection, smart collection or group into the group parent_id, or to the top level without it, as one library change, answering {outcome, change?, items, deduplicated}; a parent that is unknown or not a group, and a group moved into itself or a group inside it, are validation; a sibling of the same name ignoring case is conflict",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.delete",
        crate::catalog_types::api::CollectionDelete,
        owner::library::organize::collection_delete,
        "deletes a plain collection with its memberships, a smart collection, or an empty group, as one library change whose undo restores the collection and its members, answering {outcome, change?, items, deduplicated}; a group that holds anything is conflict; an unknown collection is validation; a collection with 50,000 or more members is resource-limit",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.add",
        crate::catalog_types::api::CollectionMembers,
        owner::library::organize::collection_add,
        "adds the photographs targets names to a plain collection as one library change, answering {outcome, change?, items, deduplicated}; a member keeps when it joined and none to add is a no-op; targets as asset.move's; a collection that is unknown, smart or a group, and an unknown photograph, are validation; resource-limit past 50,000",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "collection.remove",
        crate::catalog_types::api::CollectionMembers,
        owner::library::organize::collection_remove,
        "removes the photographs targets names from a plain collection as one library change, answering {outcome, change?, items, deduplicated}; photographs not in it are left out and none to remove is a no-op; refused as collection.add",
        retries: Durable,
    )
    .reversible(),
    // Availability and Locate.
    owner!(
        "source.check",
        crate::catalog_types::api::SourceCheck,
        owner::library::sources::source_check,
        "starts a source-check job, answering {job_id, status, deduplicated}, whose result is {rows: [{asset_id, availability, checked_ms}]}: each photograph's original as found now, available (its recorded file at its path), offline (its volume is not connected: one look at the mount point covers every photograph on it), missing (no file at its path) or changed (another file there), recorded with the time it was looked at, outside the journal; a photograph whose file moved within its volume is found again by its file identity in the index, confirmed by its fingerprint and relinked as one library change by the actor system, and nothing else is relinked; one event when anything changed, naming the change when there is one; targets are photographs by id, by the path of their original or its index row, or the photographs selected in the caller's view; read and cancel the job with job.read and job.cancel; resource-limit past 50,000 photographs or when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id"
    )
    .reversible(),
    owner!(
        "source.locate",
        crate::catalog_types::api::SourceLocate,
        owner::library::sources::source_locate,
        "starts a source-locate job, answering {job_id, status, deduplicated}, whose result is {outcome, change?, items, deduplicated}: the chosen file's SHA-256 is streamed off the owner, cancellable, and must equal the photograph's fingerprint while the file keeps its signature throughout; the photograph then points at it as one library change (asset-source, undone with library.undo), its volume recorded and its original available, with its history, edits and fingerprint unchanged; refused before anything is read: a relative path or a folder (validation), a file that cannot be read (read-error), one of another length (source-unavailable) and one another photograph names (conflict, naming it in data.asset_id; photographs are never merged); the job fails with source-unavailable when the bytes differ and conflict when the file changes during or after verification or another photograph names it by then; a cancel, a mismatch, an unplugged volume or a failed commit changes nothing; resource-limit when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id",
        retries: Durable,
    )
    .reversible(),
    // Developing picks.
    owner!(
        "pick.plan",
        crate::catalog_types::api::PickPlan,
        owner::library::develop::pick_plan,
        "{events: [{event_id?, name, count, folder: {kind: place, name} | {kind: existing, folder_id, days?} | {kind: new, name, parent_id?}, folder_name?, days?: [YYYY-MM-DD], undated?, removable?: [{volume_id, label, kind: card | device, count, with_copy, bytes, copy_to?}]}], count, offline}: what developing the files targets names, picked or not, would do (without targets, every pick in the caller's view, which is validation until views land): the files by event, the events organized over every file the index lists in their folders (a file it does not list is an undated frame of its folder), chronological and undated last; each event's days, the distinct camera-local capture days of its picks ascending, and undated, how many have no capture time; each event's proposed folder: for a dated event the newest catalog folder an earlier Develop of it made (its stored event key, else an overlapping stored span) as {kind: existing, folder_id, days: true} with its folder_name, else {kind: place, name} named after its place, else the user-named folder on disk that names it, else \"Unknown place\"; for an undated event the folder of the newest photograph developed from its folder on disk as {kind: existing, folder_id} with its folder_name, else {kind: place, name} named after that folder; the picks on each removable volume or connected camera or phone (planned into events from the index's rows of its folders, as a card's are) and how many have a file of the same name and length in an indexed folder on a fixed volume (with_copy), with kind (card for a removable volume; device for a connected camera or phone, whose volume_id is volume-device-<id> and label its name), bytes (what copying them to the originals folder writes, the JPEGs of RAW+JPEG pairs included) and copy_to (the dated folders those copies would fill, <originals>/<YYYY>/<YYYY-MM-DD> per capture day the index knows and <originals>/Undated, ascending; absent when there is no originals folder); and offline, the files whose volume or device is not connected, which no removable entry counts; reads nothing but the catalog, the index and one stat a file on disk, and nothing on a device"
    )
    .read(),
    owner!(
        "pick.develop",
        crate::catalog_types::api::PickDevelop,
        owner::library::develop::pick_develop,
        "starts a develop-picks job, answering {job_id, status, deduplicated}, whose result is {developed: [{path, used?, copied_to?, asset_id, outcome: created | linked | relinked, folder_id, chosen_folder_id}], failed: [{path, asset_id?, code, message}], changes}: the files are planned as pick.plan plans them and each event goes into the folder its into entry names by event_id, else the entry with no event_id, else the plan's proposal, so into: [] accepts the plan; each photograph is filed by its own camera-local capture day as its header records it when it is developed, so a file the index does not list gets its day too: {kind: place, name} files it in the top-level folder named after its year (\"2026\"), then name, then its day (\"12 Sep\"), and one with no capture time in the top-level \"Undated\", then name; {kind: existing, folder_id} files it in that folder, and with days: true in its day's folder inside it (the folder itself with no capture time); {kind: new, name, parent_id?} makes one folder; each developed pick names folder_id, the folder its photograph is in (a linked or relinked photograph's own), and chosen_folder_id, the folder its choice named: the place or existing folder over the day folder it was filed in, else folder_id; each folder of a path is found by its name among its siblings ignoring case, or made by the batch that first puts a photograph in it, in that batch's change, and a place never adds a number to its name; a place folder or new folder Develop makes records the span of the events it is made from, and their key when made from one, a year or day folder records none, and a found folder is not changed; an existing folder must exist, a place's and a new folder's name are checked as folder.create's and a new folder's must be free (validation, conflict); events given the same place or the same new folder share it; each file is read once off the owner, bounded, its SHA-256 streamed, its header read and its interpretation read without developing, and must keep its signature while it is read and until it commits; a file whose bytes are a photograph's is linked to it, one whose name, length and fingerprint match a photograph whose original is not there relinks it (asset-source, its folder and history unchanged), a linked or relinked photograph in Removed is put back in the same change (asset-removal), a file another photograph names with other bytes fails with conflict, and any other becomes a photograph with its Original, capture row, source folder and moment in its event's folder; the job commits in batches, the first of one file, then up to 100 files or 5 s, never across an event, each one library change (the catalog-folder items of the folders it makes, parents first, then developed-asset, asset-source and pick items) announced as one event, clearing its picks; a file that fails is listed in failed and stays picked; picks on a removable volume or a connected camera or phone are conflict (naming it, its kind, count, with_copy and bytes in data) unless copy_to_originals is set, use_copies finds each a copy to verify, or, for a card's picks only, confirm_removable is set: a device's picks are never developed from the device, so confirm_removable alone is refused for them; a card's or a device's pick is developed, in this order, with use_copies from the first copy in an indexed folder whose fingerprint matches (used), with copy_to_originals from its copy in the originals folder (copied_to), else a card's from the card only with confirm_removable; a device's file is read over its connection by ranged reads of at most 4 MiB at normal priority, its SHA-256 streamed once, cancellable between ranges, and nothing but listings, reads and whole-file fetches is ever sent to a device; a device not connected and ready as the job starts, or that disconnects or locks while it is read, fails that pick and the job's later picks on it with source-unavailable, at once and leaving them picked, and a device without part reads is read whole instead: each file is fetched into the device spool at normal priority, or taken from it when the spool holds it, and read from there, a file larger than the spool's 2 GiB budget refused with resource-limit; a path in the report names a device's file by its locator (device:<id>/<path>); copy_to_originals copies each such pick, and the JPEG of a RAW+JPEG pair whose RAW file is picked, into <originals>/<YYYY>/<YYYY-MM-DD> by its camera-local capture day as its header records it, or <originals>/Undated, from the same read that streams its fingerprint: written to a temporary file in that folder, flushed, read back and compared by SHA-256, given the source's modification time and renamed without replacing anything; a file already there with its name (or a suffixed name, DSCF0001-2.RAF) and its bytes is used as it is, and one with other bytes takes the next free suffix; a copy that does not verify is deleted and its pick fails with read-error and stays picked; the photograph's locator, source folder and volume are the copy's and the card or device is not referenced; before the first copy the originals folder is made and written to, read-error naming it when it cannot be, and the bytes to copy are held to its volume's free space, resource-limit naming both figures (data copy_bytes, available_bytes, folder), so the job fails with nothing copied; the originals folder is the originals_folder preference, else the Pictures folder's Luxforge folder, and not-ready when there is neither; nothing on the removable volume is written, renamed or deleted, and no existing file is replaced; while a pick is copied the job's phase is copying and its progress message \"Copying N of M\"; an offline file fails with source-unavailable; nothing to develop is validation; job.cancel stops between files, or between a copy's chunks, deleting its temporary file, and keeps every batch committed and every copy put in place; library.undo of a batch sends its photographs back, picks their files again (a card's or a device's file, for a copied pick) and deletes the folders it made, and never deletes a copy, which a Develop again reuses; a live retry answers the first job; a completed retry after restart reconstructs its stored terminal report, while an interrupted admission reports interruption and requires a fresh request ID; resource-limit when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "asset.send-back",
        crate::catalog_types::api::AssetTargets,
        owner::library::develop::asset_send_back,
        "sends the photographs targets names back as one library change, answering {outcome, change?, items, deduplicated}: each one's catalog record (asset, capture, Original entry, state and requests) is deleted and its file picked again with its signature now (kept as picked when it already is); refused with conflict, naming the item in data.items and changing nothing, for a photograph with history beyond its Original, a named version or a collection (it leaves only by removal) and for one whose original is not at its locator (it could not be picked again); a sent-back photograph is developed again with pick.develop, so undoing a send-back is conflict; targets as asset.move's; the file is never touched",
        retries: Durable,
    )
    .irreversible(),
    // Resolving missing originals.
    owner!(
        "source.missing",
        crate::catalog_types::api::SourceMissing,
        owner::library::missing::source_missing,
        "{groups: [{source_folder, volume_id, count, catalog_folders: [{id, name}], reason: {kind: volume-offline, label} | {kind: folder-gone} | {kind: files-gone} | {kind: changed}}], count}: every photograph not removed whose original was last recorded offline, missing or changed (by source.check or a refusal; one never checked is not listed), grouped by the folder on disk it was developed from, in folder order, with the catalog folders its photographs are in now; the reason is volume-offline when the group's volume is not mounted (one look at its mount point), folder-gone when the volume is and the folder is not, changed when every photograph in it was recorded changed, and files-gone otherwise, a group mixing missing and changed originals included; nothing is looked at per file"
    )
    .read(),
    owner!(
        "source.find",
        crate::catalog_types::api::SourceFind,
        owner::library::missing::source_find,
        "starts a source-find job, answering {job_id, status, deduplicated}, whose result is {rows: [{asset_id, file_name, result: found {path} | several-identical {paths} | different-bytes {path} | claimed {path, by} | not-found}]} and which changes nothing: search_root (an absolute folder) is walked with its subfolders, following no symbolic link, entering no other volume and skipping hidden folders, packages and other applications' caches, for files of each photograph's original's name (ignoring case on macOS and Windows) and length, and each candidate's SHA-256 is streamed off the owner, cancellable, one file at a time; found is one file with the original's bytes, several-identical more than one (a choice to make), claimed a file with its bytes that another photograph already names (never taken), different-bytes a file of the same name whose bytes differ, left as it is; while the job runs, job.read's result is the report so far with result checking for photographs not yet looked at, and its progress counts files looked at, then photographs checked; the files found and several-identical name are remembered for source.relink; exactly one of targets (photographs, as source.check's) and source_folder (every missing photograph developed from that folder, as source.missing lists it) is validation otherwise; a relative path or a file as search_root is validation and one that cannot be read read-error; the job fails with read-error for a folder or file it cannot read, source-unavailable when the folder's drive is disconnected, and resource-limit past 500,000 files or 100,000 folders; resource-limit past 50,000 photographs or when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id"
    )
    .read(),
    owner!(
        "source.relink",
        crate::catalog_types::api::SourceRelink,
        owner::library::missing::source_relink,
        "points every photograph of pairs at its file in one transaction as one library change (asset-source items, labelled Relinked <file> or Relinked N originals, undone with library.undo), answering {outcome, change?, items, deduplicated}: each photograph's source folder becomes its file's folder, its volume is recorded and its original recorded available, and its history, edits and fingerprint are unchanged; a pair whose photograph already names its file needs nothing; every other pair must be a file a finished source.find verified for that photograph, still with the signature it had then and named by no other photograph, or nothing changes and the request is refused naming every such pair in data.pairs [{asset_id, path, reason: not-verified | changed | gone | claimed | same-file, by?}] (the first 100, with data.count): source-unavailable when a file is gone, conflict otherwise; a relative path, an unknown photograph, and a photograph or file named twice are validation; more than 50,000 pairs is resource-limit",
        retries: Durable,
    )
    .reversible(),
    // Removing.
    owner!(
        "asset.remove",
        crate::catalog_types::api::AssetTargets,
        owner::library::remove::asset_remove,
        "moves the photographs targets names to Removed as one library change of asset-removal items (labelled Removed <file> or Removed N photographs), answering {outcome, change?, items, deduplicated}: each keeps its edits, history, versions, collections and catalog folder, and leaves every browse source but removed and every count; a photograph already removed keeps when it was removed, and none to remove is a no-op; a merge's result is removed with its stack deactivated (its merge-stack item removed, in the same change), its originals untouched; library.undo puts them back; targets as asset.move's; an unknown photograph is validation; resource-limit past 50,000; nothing on disk changes",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "asset.restore",
        crate::catalog_types::api::AssetTargets,
        owner::library::remove::asset_restore,
        "puts the removed photographs targets names back as one library change (labelled Put back <file> or Put back N photographs), answering {outcome, change?, items, deduplicated}: each returns to its catalog folder, collections and every view as it was; a photograph not removed is left out, and none to put back is a no-op; a merge's result comes back with its stack active again, and the whole change is conflict, naming the stack, when another active stack now claims one of its inputs; library.undo removes them again; targets as asset.move's; an unknown photograph is validation; resource-limit past 50,000; nothing on disk changes",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "catalog.empty-removed",
        crate::catalog_types::api::LibraryRequest,
        owner::library::remove::catalog_empty_removed,
        "permanently deletes the catalog records of the removed photographs, at most 50,000 a call, earliest removed first, in one transaction, answering {outcome, deleted, merges, remaining, deduplicated} (merges: how many of the deleted were saved merges' results; remaining: removed photographs left for another call; no-op when none is removed): each one's history entries, state, requests, versions, capture row, collection memberships, artifact references, derived source reference, the merge it is the result of with its provenance and stack, and asset row, then the strokes, artifact rows and derived sources nothing remaining names (never a bracket original) (the artifacts' files are removed by a collect job it queues); records one event and marks every client's view stale; not a library change, never undone, and the journal is kept, so an undo naming a deleted photograph is conflict; files on disk are never touched; forbidden to a client without permission authority (only the desktop's own client and luxforge-json --permission-authority have it); records one event",
        retries: Durable,
    )
    .permissions("emptying Removed permanently deletes photographs' history and needs permission authority: only the desktop or luxforge-json --permission-authority may")
    .irreversible(),
    // Batch settings and export.
    owner!(
        "batch.apply-settings",
        crate::catalog_types::api::BatchApplySettings,
        owner::library::batch::batch_apply_settings,
        "starts a batch-settings job, answering {job_id, status, deduplicated}, whose result is {done, skipped: [{asset_id, code, reason}], settings_skipped?: [{asset_id, settings: [{action, parameter?, reason}]}]}: the set is either inline settings with their origin ({kind: preset, name, preset_id?} or {kind: paste, source, source_asset?}) or a library preset_id, read once, whose origin is {kind: preset, name, preset_id}; exactly one of settings and preset_id, and origin only with settings; it is checked once as edit.apply-settings checks it, so an unknown, non-presettable or overlapping action or a refused field refuses the submission, and a step whose module does not apply to a photograph's kind is skipped for that photograph; then it is applied to each photograph targets names, one at a time, exactly as edit.apply-settings applies it (against the photograph's current revision, by the envelope's actor under the request identity <request_id>/<asset_id>), analysis steps such as Auto tone running after the field patches and recomputed per photograph; so each done photograph has its own entry labelled by the origin (Preset: <name> or Paste settings from <source>) and records an event naming it and its revision; settings_skipped lists the settings left out of a done photograph because they do not apply to it; skipped names every photograph left out: removed (in Removed), draft-open (the caller holds a draft on it), history-selected (the caller previews its history), locked (a running task such as task.fill-generative holds it locked), not-applicable (none of the set's settings apply to it), unchanged (it already has them) or the code and message edit.apply-settings refuses it with; a stack that needs its source prepared is prepared first, one photograph at a time; targets are photographs by id, by their originals' paths or index rows, or the photographs selected in the caller's view; an unknown preset or photograph is validation; the job's detail is the entry label and the photograph count; while it runs job.read's result is the report so far and its progress reads n of N; job.cancel stops it between photographs or during deferred analysis, keeping every one done; a retry after a restart applies nothing twice; resource-limit past 50,000 photographs or when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "batch.export",
        crate::catalog_types::api::BatchExport,
        owner::library::batch::batch_export,
        "starts a batch-export job, answering {job_id, status, deduplicated}, whose result is {done, written: [{asset_id, path, renderer, quality?}], skipped: [{asset_id, code, reason}]}: each photograph targets names, one at a time, has its current entry exported exactly as export.write exports it with settings, the same for every photograph (refused at once, before any job, for a chosen folder that is not an existing directory, validation with data.notice folder-missing), through the GPU tile service or the reference renderer, into settings.folder: each photograph's own original's folder for original, or the chosen folder; each file is named by the export's rule from its original's name, <stem><suffix>.<extension>, else <stem><suffix>-2.<extension> and so on per folder, at most 64 names read, and never replacing a file; each written file names the renderer that rendered it as export.write's result does ({record: gpu, reason: null}, or {record: reference, reason} with why the GPU did not, no reason on an owner with no GPU provider) and its quality as export.write's result names it, and records an event under the request; skipped names every photograph left out: removed (in Removed), or the code and message export.write refuses it with, such as source-unavailable for a missing or offline original, a refusing notice's code with its words (folder-missing for a derived photograph with original, webp-too-large or tiff-too-large for an output the format cannot hold), limit-unreachable when no quality fits the size limit, and conflict when every name is taken; a source that is not prepared is prepared first through the one preparation path, one photograph at a time, replacing the editor's prepared source; targets as batch.apply-settings'; while it runs job.read's result is the report so far and its progress reads n of N; job.cancel stops it between photographs, or within the one being exported, whose temporary file is removed, keeping every file written; resource-limit past 50,000 photographs or when 4 library jobs already wait; the job records one event as it ends, however it ends, naming its job_id",

        retries: Durable,
    )
    .irreversible(),
    // Merges (`docs/design/hdr-merge.md`, `docs/design/panorama-merge.md`): planned and admitted
    // on the owner, merged on the merge lane's worker, published in one owner transaction. A kind
    // with no provider is refused before the parse.
    owner!(
        "merge.plan",
        crate::catalog_types::api::MergePlanParams,
        owner::merge::merge_plan,
        before: owner::merge::kinded,
        "{kind, plan_id, inputs: [{ordinal, path, file_name, file_id?, asset_id?, available, frame}], suitable, refusal?: {reason, ..., message}, exposures?, needs_fit, reference?, parameters: {hdr: {exposure: {reference?, overrides}, alignment: {alignment, deghost}, fusion}}, folder?: {folder_id, name, from: existing | place}, suggested_folder?: {kind: place, name} | {kind: existing, folder_id, days?}, estimates: {width?, height?, temp_bytes?, source_bytes?, available_bytes?, temp_ceiling_bytes, scratch_limit_bytes}, provider: {module, version, available, reason?}, existing?: {merge_id, result_asset_id, state}, claimed: [{path, merge_id, kind, result_asset_id}]}: what merging the frames targets names into one photograph of kind would do (hdr, the only kind this build has a provider for: 2 to 9 frames into one HDR photograph; another kind is not-ready naming its provider, {kind, provider, reason} in data; a count outside the kind's bounds is validation naming the kind; a field of another kind's options is validation naming the field and the kind), reading only the catalog, the index and one stat a file: the inputs in the stack's order (capture order, the request's breaking ties), each a file or the photograph developed from it (a merged photograph is validation); whether their headers make a bracket (RAW only, one body and recording, size, aperture, ISO and focal length), with the typed refusal (its reason, the inputs it names and kind) and its message when not; the exposures their metadata resolves (each offset's origin, the reference) or needs_fit when the job measures them from the aligned frames; hdr's reference and exposure_overrides name inputs by path; the folder the result goes into, the folder choice a Develop of the inputs would file the reference frame by (its event's pick.plan proposal), resolved for the reference's camera-local capture day: folder when every folder it names is in the catalog (from existing when the choice names a folder, place when its year, place and day folders exist), else suggested_folder, the choice itself, whose folders merge.create makes; the temporary storage the job spools (14 bytes a pixel an input with the result's 12) against the 16 GiB ceiling and the free space, and the 256 MiB scratch limit; the provider; a recorded merge of exactly these inputs, signatures, options and provider (reused while active, offered as Put back while removed); and the active stacks claiming an input; pixel analysis is the job's"
    )
    .read(),
    owner!(
        "merge.create",
        crate::catalog_types::api::MergeCreate,
        owner::merge::merge_create,
        before: owner::merge::kinded,
        "starts the kind's merge job (hdr: an hdr-merge job), answering {job_id, status, deduplicated}, whose result is {merge_id, kind, result_asset_id, source_id, file_name, catalog_folder_id, merged: true, inputs, exposure_range_ev?: [low, high] (an HDR merge's), reused, change?, deduplicated, accounting?}: kind and its options (hdr) as merge.plan takes them; preview_id, when named, is the caller's open merge.preview of the same inputs, whose options must be its latest revision's (conflict otherwise, and for a preview that is not open, being merged, or whose inputs changed since it read them; its refused latest revision's refusal as merge.create's): the job takes its spool, proxies and alignment over and reads and aligns nothing again (a preview still preparing is continued behind its own job, outside the lane's bound, never restarted), its result equal bit for bit to a merge without a preview of the same options and development, the preview then gone; the inputs are resolved and checked as merge.plan does (plan_id, when named, must still be merge.plan's: conflict otherwise), a refusal answered at once: a header-level refusal as validation with the typed refusal in data, an input not there source-unavailable, an input an active stack claims conflict naming that stack (data.stack, data.result_asset_id), an exact recorded match in Removed conflict with data.put_back {merge_id, result_asset_id}, a folder choice that names an unknown folder or an invalid name validation (a new folder's taken name conflict), the provider absent not-ready, the temporary storage past the kind's ceiling (hdr: 16 GiB) or the free space resource-limit, and one merge of any kind running with one waiting resource-limit; an exact active match answers a finished job with reused: true, merges nothing and records no library change, and a merge already queued or running is answered as it is; otherwise the job runs on the merge lane, off the owner: each input is checked against its signature at the request, read once with its SHA-256 and developed through the shared verified RAW development (the reference first, its as-shot white balance for all), reduced to its analysis proxy and spooled, its development then released; the decoded bracket is validated, its exposures resolved or fitted, it is aligned (alignment auto or off) with its common coverage, and its moving regions found (deghost auto or off); the result is fused chunk by chunk from bounded windows of the spool into a durable derived source, its inputs' signatures checked again, and published in one transaction and one library change (asset-removal and merge-stack written; library.undo keeps the result in Removed as an undone merge, library.redo restores it): a photograph named after the reference with HDR in the folder its folder choice (folder, default merge.plan's proposal) files it in for the reference's capture day, as pick.develop files a photograph; any year, place or day folder the choice needs is found by name or made in the same transaction, recorded just before the publication as a library change of its own (method folder.create, the request's actor and request_id, catalog-folder items), so undoing the merge leaves those folders holding its result; with the reference's capture time, place, camera, lens, aperture, ISO and focal length and no shutter time, its provenance and its stack leading the inputs, whose originals are never changed; progress names the phases reading, aligning, merging and saving, and while it runs job.read's result is {stage, accounting: {scratch_bytes, scratch_peak_bytes, scratch_limit_bytes, temp_bytes, development_bytes}}; job.cancel stops it between reads, development stages, alignment passes and chunks, and once it reached the owner first nothing is published; a cancel after publication finds the job ready; no selection, workspace change or disconnect cancels it; the job removes its spool files however it ends; an input gone or changed while it runs fails it with source-unavailable or conflict naming it, a full disk with resource-limit; a retry, or the same merge requested again while it is queued or running, answers that job with deduplicated: true; after a restart a retry answers a finished job with the published result, or with the error it ended with, or cancelled with data.reason interrupted and nothing published when Luxforge stopped first, which a new request_id merges again; the job records one event as it ends, however it ends, naming its job_id",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "merge.preview",
        crate::catalog_types::api::MergePreviewParams,
        owner::merge::merge_preview,
        before: owner::merge::kinded,
        "opens the caller's merge preview of the frames targets names (kind, targets, the kind's options and plan_id as merge.plan and merge.create take them, refused at once as merge.create refuses its inputs: a kind with no provider not-ready, a header-level refusal validation with the typed refusal in data, an input not there source-unavailable, a stale plan_id conflict), closing the caller's previous preview (one open preview a client), and starts a cancellable merge-preview job on the merge lane, answering {job_id, status, deduplicated}, whose result is {preview_id, revision: 1, kind, options: {hdr: {reference?, exposure_overrides?, alignment, deghost}}, path?, width, height, diagnostics?: {hdr: {proxy_side, alignment, max_residual_px?, deghost, highlights_extended, shadows_extended, exposures: [offset_ev, ...], reference}}, overlays?: {hdr: {motion: [{input, offset_ev, fallback, bounds: {x, y, width, height}, outline: [[x, y], ...]}]}}, output?: {width, height, scale, source_bytes}, refusal?: {reason, ..., kind, message}}: the job reads, develops and spools every frame exactly as merge.create's job does (the planned reference first, its as-shot white balance for all), building a colour proxy beside each analysis proxy, aligns them (exposures, registration, coverage, moving regions) and draws the merge from the colour proxies as a display-referred sRGB JPEG at path under the catalog's preview cache (one file a revision, its older ones removed; a display preview, never the saved pixels), width x height pixels, whose overlays are in its pixels (each moving region's 8-connected piece, the input and exposure shown there, whether that is a fallback, its bounds and its closed simplified outline), with the output merge.create would save; a typed refusal the frames earn (alignment, coverage, exposures, RAW only) is the answer's refusal, with no path, and the preview stays open for another setting; progress names the phases reading (Reading 2 of 3) and aligning, and while it runs job.read's result is {stage, accounting} as a merge's; the preview occupies the merge lane while it reads and aligns (one merge or preview running and one waiting of any kind; resource-limit beyond), and its spool counts against the kind's temporary ceiling (hdr: 16 GiB) beside any merge's and every other open preview's until it is merged, closed, idle for 30 minutes, or its client disconnects; a cancel or a failure closes it; publishes nothing and is not a library change; the job records one event as it ends, naming its job_id"
    )
    .reversible(),
    owner!(
        "merge.preview-update",
        crate::catalog_types::api::MergePreviewUpdate,
        owner::merge::merge_preview_update,
        "draws the caller's open preview again with hdr, its full new options, as a short merge-preview job on the merge preview lane, answering {job_id, status, deduplicated}, whose result is merge.preview's with the same preview_id and the next revision: reads no frame; a deghost change finds the moving regions again on the retained proxies, and an alignment, reference or exposure_overrides change aligns them again, keeping the frames' development (the white balance of the reference planned when the preview opened); a newer update of the same preview cancels a stale one; while the preview is still preparing the update waits behind it; a refusal is the answer's refusal; conflict for a preview that is not the caller's open one (closed, merged, idle or never opened) or that is being merged; validation for options naming no input; resource-limit when 16 updates already wait"
    )
    .reversible(),
    owner!(
        "merge.preview-close",
        crate::catalog_types::api::MergePreviewClose,
        owner::merge::merge_preview_close,
        "discards the caller's preview, its spool and its pictures, cancelling its job, answering {preview_id, closed}; closed is false for a preview that is not the caller's open one or that is being merged, which is left as it is: idempotent"
    )
    .reversible(),
    owner!(
        "merge.inspect",
        crate::catalog_types::api::MergeInspect,
        owner::merge::merge_inspect,
        "{merge_id, kind, state: active | removed | undone, result_asset_id, source_id, created_ms, source: {status: available | missing | corrupt, message?}, inputs: [{ordinal, path, asset_id?, offset_ev? (an HDR input's), file: available | changed | missing}], merged: true, exposure_range_ev? (an HDR merge's), parameters: {hdr: {...}}, provider: {module, version, available, reason?}, rerunnable, rerun_reason?, provenance: {format: 2, kind, provider, inputs, parameters: {hdr: {...}}, resolved: {hdr: {...}}}}: a merge, named by merge_id or by its result's asset_id (exactly one), as the catalog records it, with its saved source's availability by stat alone (a missing or wrongly sized object is named; nothing is read or hashed and nothing is merged again) and each input's regeneration diagnostic by one stat, which never affects the saved result; an unknown merge is validation and provenance this build does not read incompatible"
    )
    .read(),
    owner!(
        "merge.remove",
        crate::catalog_types::api::MergeTargets,
        owner::merge::merge_remove,
        "Remove merge: moves the merges' results to Removed as one library change, each with its stack deactivated so its originals show again, exactly as asset.remove of the results does, answering {outcome, change?, items, deduplicated}; the results keep their source, edits and history, and library.undo puts them back; an unknown merge is validation",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "merge.restore",
        crate::catalog_types::api::MergeTargets,
        owner::merge::merge_restore,
        "Put back merge: puts the merges' results back as one library change, each stack active again, exactly as asset.restore of the results does, answering {outcome, change?, items, deduplicated}; conflict naming the stack when another active stack now claims an input; an unknown merge is validation",
        retries: Durable,
    )
    .reversible(),
    owner!(
        "merge.rerun",
        crate::catalog_types::api::MergeRerun,
        owner::merge::merge_rerun,
        before: owner::merge::kinded,
        "starts the merge's kind's job (hdr: an hdr-merge job) that merges a recorded merge's exact inputs again into a new result photograph, answering {job_id, status, deduplicated}, whose result is merge.create's with replaced: the merge's recorded options are used save those named under its kind's options (hdr: reference, exposure_overrides, alignment, deghost; folder_id defaults to the old result's folder); refused before anything is read: validation when kind names another kind than the merge's, or for another kind's options; incompatible when this build's provider or its version is not the one that made the merge, not-ready when there is none, source-unavailable or conflict naming an input gone or changed since it was merged, and conflict naming another active stack that claims an input; each input's SHA-256 must be the recorded one (conflict otherwise); with the very same inputs, options and provider and a whole saved source, the new result is given that source and nothing is merged; otherwise it merges as merge.create does; the new result replaces an active old one as the inputs' stack in the same library change, the old result going to Removed with its edits and history, and library.undo restores the old; no result's source or edits are ever overwritten; retries, cancellation, progress and events as merge.create's",
        retries: Durable,
    )
    .reversible(),
    // Stacks.
    owner!(
        "stack.inspect",
        crate::catalog_types::api::StackInspect,
        owner::views::stack_inspect,
        "{merge_id, kind, state, result_asset_id, file_name, removed?, expansion, size, from, originals: [{ordinal, path, file_name, offset_ev?, reference?, availability, reason?, file_id?, picked, asset_id?}]}: a stack's result and its originals from..from + limit of size in the stack's order, each with its EV offset in an HDR stack, whether it is the reference (from the merge's provenance; none for a kind this build reads no provenance of), its availability (a developed original's recorded one, otherwise offline under an offline root or missing when no indexed folder or card lists it, with the reason), its index row, its pick and the catalog photograph developed from it; expansion is how the caller shows the stack; reads no pixels and hashes nothing; validation for an unknown merge"
    )
    .read(),
    owner!(
        "stack.set-expanded",
        crate::catalog_types::api::StackSetExpanded,
        owner::views::stack_set_expanded,
        "how the caller shows a stack of any kind, session view state: collapsed (default) shows the result alone, hiding the originals its view holds, which its summary counts as collapsed; expanded follows the result with those originals in the stack's order, and, in a view with no filter condition, the originals no item of its source is (provenance rows: item input {merge_id, ordinal}); all (Show all N originals) follows it with every original, those the filter or the source leaves out labelled stack.outside_filter; evaluates the caller's view again when it holds one, carrying its selection over by item, and answers its summary (null without a view); changes no library item, reads no pixels and selects nothing; conflict when revision names another view; resource-limit past 10,000 stacks expanded"
    )
    .reversible(),
    // Views: events, browsing and the selection.
    owner!(
        "event.list",
        crate::catalog_types::api::EventListParams,
        owner::views::event_list,
        "{events: [{id, name, place?, first_day?, last_day?, months, cameras, count, picked, offline, roots, volumes, undated}], months: [{month, events, files, picked}]}: the events over the files of the indexed folders, mounted cards and connected devices, computed from the index under the default thresholds and cached until the index changes, newest first with the Undated events last; month (YYYY-MM) keeps the events listed under it; query keeps those whose name, place, cameras or dates contain it ignoring case, or whose days span a YYYY-MM-DD it names; months counts the events the query matches, newest first, with the files taken that month and their picks"
    )
    .read(),
    owner!(
        "browse.view",
        crate::catalog_types::api::BrowseView,
        owner::views::browse_view,
        "evaluates a query into the caller's one view, held by the owner as its ordered items, and answers {revision, query, count, picked, in_catalog, unavailable, paired, groups: {days, cameras, moments, stacks?}, library_sequence, index_revision} without a row; each merge stack shown is a group of its own (its result, then the originals an expanded one shows), which no heading or moment splits; a view of files shows a RAW+JPEG pair (a JPEG beside a RAW file of its name in one folder, dated at most 2 s apart or either undated) the filter keeps both files of as the RAW file's row, which names the JPEG, unless the JPEG is picked or in a stack; paired counts the JPEGs so shown; moments and without_pick treat a pair as its RAW file; files come from the index (an event, a folder on disk with its subfolders when asked, a card, or a connected device's {kind: device, device_id}, browsable from the index while it is away), photographs from the catalog; without_pick is decided per frame over the whole source, Day › Camera › Moment under the query's thresholds, before the other conditions; grouping applies under the capture-time sort only; every sort ends in capture time (undated last), the file name ignoring case, then the path or the photograph's row; the selection carries over by item; resource-limit past 1,000,000 items in the source; a later library change or index revision marks the view stale"
    )
    .reversible(),
    owner!(
        "browse.rows",
        crate::catalog_types::api::BrowseRows,
        owner::views::browse_rows,
        "{revision, from, rows: [{position, item: file {file_id} or photo {asset_id}, path, file_name, kind, dimensions?, orientation?, capture?, place?, camera?, lens?, exposure, moment?: {index, frame}, pair?: {file_id, file_name} (the JPEG a RAW file's row stands for), picked, developed_as?, edited, folder_id?, collections?, availability, preview}]}: rows from..from + count of the caller's view, fewer at its end, read in a fixed number of statements; conflict when revision names another view, or when the view is stale and an item of the window is gone; a stale view still answers for its items"
    )
    .read(),
    owner!(
        "browse.facets",
        crate::catalog_types::api::BrowseFacets,
        owner::views::browse_facets,
        "{counts: {facet: [{value?, label?, count}]}}: for each facet asked (date, place, camera, lens, kind, pick), every value most frequent first, each count exactly the size of the view the source and filter give with that facet's own condition replaced by that value, a RAW+JPEG pair's JPEG counted; the value absent counts the items that record none; the pick facet counts files only; the default thresholds decide moments"
    )
    .read(),
    owner!(
        "browse.select",
        crate::catalog_types::api::BrowseSelect,
        owner::views::browse_select,
        "changes the caller's selection in its view and answers the session, whose browse.selection holds disjoint ascending position ranges, their count and the active position: the union of items, range and all is replaced, added, removed or toggled by mode (replace by default); without items, range or all only active moves, and {all: false} selects none; conflict when revision names another view; writes nothing"
    )
    .reversible(),
];

/// The host methods that edit an asset's recipe or open or commit an edit of it, besides the
/// module actions: what a running task's lock on the asset refuses.
const ASSET_EDITS: &[&str] = &[
    "history.undo",
    "history.redo",
    "history.restore",
    "draft.begin",
    "draft.reapply",
    "draft.commit",
];

/// The host methods whose effect lives only in the calling client's session, which ends with its
/// connection, so a call of one on a connection of its own changes nothing that outlasts it: a
/// draft, a previewed entry or comparison, the session's view and workspace state, a selection in
/// its browse view or the rows of that view, adopting its own preparation, and the label it names
/// itself with. `schema.list` marks
/// each `session_scoped`, so a one-request client such as `luxforge-ctl call` can refuse it and point
/// to a client that keeps one connection. A method that also answers something useful on its own,
/// such as `browse.view`'s counts or `render.sample`'s pixel, is not listed.
const SESSION_SCOPED: &[&str] = &[
    "draft.begin",
    "draft.set",
    "draft.read",
    "draft.reapply",
    "draft.cancel",
    "draft.commit",
    "preview.select",
    "preview.compare",
    "preview.return-current",
    "view.set",
    "workspace.set",
    "proof.set",
    "proof.clear",
    "browse.select",
    "browse.rows",
    "stack.set-expanded",
    "job.adopt",
    "session.identify",
];

/// What each host method with a `revision` envelope checks its `expected_revision` against, as
/// `schema.list` publishes it in `revision_of`; an action's is always its asset's. A test holds
/// this list to exactly the host methods with that envelope.
const HOST_REVISIONS: &[(&str, RevisionOf)] = &[
    ("history.undo", RevisionOf::Asset),
    ("history.redo", RevisionOf::Asset),
    ("history.restore", RevisionOf::Asset),
    ("draft.commit", RevisionOf::Draft),
    ("module.settings.set", RevisionOf::ModuleSettings),
    ("module.settings.set-secret", RevisionOf::ModuleSettings),
    ("module.settings.clear-secret", RevisionOf::ModuleSettings),
    ("module.settings.reset", RevisionOf::ModuleSettings),
    ("module.profile.create", RevisionOf::ModuleSettings),
    ("module.profile.remove", RevisionOf::ModuleSettings),
];

/// A resolved method: a host method from the static table, or one generated from an action, query
/// or task a registered module or the host descriptor declares. All of them come from the same
/// lookup discovery uses.
pub(super) enum Method {
    Host(&'static MethodSpec),
    /// An action by its identity: a module's (`edit.<id>`) or a host `mask.*` command, which the
    /// registry resolves through its one action lookup ([`crate::ActionRef`]) and the editor runs
    /// through its one action path.
    Action(String),
    /// A read-only query by its identity: a module's (`query.<id>`) or one of the host's own reads
    /// (`mask.list`, `mask.sample-input`). It writes nothing, so it never emits an event.
    Query(String),
    /// A module's worker task by its identity: `task.<id>` names task `<id>`. The request queues a
    /// capability job, so it carries the `request` envelope and a retry returns the first job; the
    /// catalog owner answers it and announces the task when it succeeds.
    Task(String),
}

/// Who answers a resolved method.
pub(super) enum Route<'m> {
    /// The editor service, with the caller's session: [`Method::plan`].
    Service,
    Owner(OwnerHandler),
    /// The capability host, which queues the task this identity names.
    Task(&'m str),
}

impl Method {
    /// The mutation envelope the method carries. An action — a module's or a mask command — changes
    /// an asset, which has a revision; a task queues a job, which has none.
    pub(super) fn envelope(&self) -> Envelope {
        match self {
            Self::Host(spec) => spec.params.envelope,
            Self::Action(_) => Envelope::Revision,
            Self::Task(_) => Envelope::Request,
            Self::Query(_) => Envelope::None,
        }
    }

    pub(super) fn mutates(&self) -> bool {
        self.envelope() != Envelope::None
    }

    /// What a `revision` envelope's `expected_revision` is checked against: an action's asset, or
    /// what [`HOST_REVISIONS`] declares for a host method. `None` for any other envelope.
    pub(super) fn revision_of(&self) -> Option<RevisionOf> {
        match self {
            Self::Host(spec) => HOST_REVISIONS
                .iter()
                .find(|(name, _)| *name == spec.name)
                .map(|(_, of)| *of),
            Self::Action(_) => Some(RevisionOf::Asset),
            Self::Task(_) | Self::Query(_) => None,
        }
    }

    /// Whether the method edits its asset's recipe or opens or commits an edit of it: every module
    /// action and [`ASSET_EDITS`]. A task that locks its asset refuses these on that asset while it
    /// runs ([`crate::TaskNeeds::locks_asset`]).
    pub(super) fn edits_asset(&self) -> bool {
        match self {
            Self::Action(_) => true,
            Self::Host(spec) => ASSET_EDITS.contains(&spec.name),
            Self::Task(_) | Self::Query(_) => false,
        }
    }

    /// Whether the method's effect lives only in the caller's session ([`SESSION_SCOPED`]).
    pub(super) fn session_scoped(&self) -> bool {
        matches!(self, Self::Host(spec) if SESSION_SCOPED.contains(&spec.name))
    }

    /// Who answers a retry of the method: what a host method's entry declares. An action — a
    /// module's or a mask command — changes an asset, whose catalog request log answers it; a task
    /// queues a job, which the owner's request table answers.
    pub(super) fn retries(&self) -> Retries {
        match self {
            Self::Host(spec) => spec.retries,
            Self::Action(_) => Retries::Catalog,
            Self::Task(_) => Retries::Owner,
            Self::Query(_) => Retries::None,
        }
    }

    /// What the method changes: what a host method's entry declares. An action — a module's or a
    /// mask command — is a history entry, which history undo takes back, and reaches no network.
    /// A task queues a job whose outputs are new artifacts or candidates, which change nothing
    /// that exists and which `job.cancel` stops and releases; it reaches the network when a
    /// capability it uses sends a request ([`crate::CapabilityKind::RemoteImageRequest`]). A query
    /// reads and writes nothing.
    pub(super) fn effects(&self, registry: &ModuleRegistry) -> Effects {
        match self {
            Self::Host(spec) => spec.effects,
            Self::Action(_) => Effects {
                change: Change::Something { reversible: true },
                network: false,
            },
            Self::Task(task_id) => Effects {
                change: Change::Something { reversible: true },
                network: registry.task(task_id).is_some_and(|(provider, task)| {
                    task_reaches_network(provider.descriptor(), task)
                }),
            },
            Self::Query(_) => Effects {
                change: Change::Nothing,
                network: false,
            },
        }
    }

    /// The refusal a client without permission authority gets, for a method only permission
    /// authority may call at all ([`MethodSpec::permission_only`]); generated methods have none.
    pub(super) fn permission_only(&self) -> Option<&'static str> {
        match self {
            Self::Host(spec) => spec.permission_only,
            Self::Action(_) | Self::Task(_) | Self::Query(_) => None,
        }
    }

    pub(super) fn route(&self) -> Route<'_> {
        match self {
            Self::Host(MethodSpec {
                handler: Handler::Owner(handler),
                ..
            }) => Route::Owner(*handler),
            Self::Task(task_id) => Route::Task(task_id),
            Self::Host(_) | Self::Action(_) | Self::Query(_) => Route::Service,
        }
    }

    /// Answer a method the editor service answers, evaluating a planned sample here, for the tests
    /// that serve a method against a service and a session directly. The owner plans instead
    /// ([`Method::plan`]) and never sends it one of its own, which [`Method::route`] names.
    #[cfg(test)]
    pub(super) fn serve(
        &self,
        service: &mut EditorService,
        session: &mut ClientSession,
        params: &Value,
    ) -> Result<Value, Error> {
        self.plan(service, session, params)?.0.answer()
    }

    /// [`Self::plan_taking`] of a copy of `params`, for the tests that plan a method against a
    /// service and a session directly.
    #[cfg(test)]
    pub(super) fn plan(
        &self,
        service: &mut EditorService,
        session: &mut ClientSession,
        params: &Value,
    ) -> Result<(Planned, Changed), Error> {
        self.plan_taking(service, session, &mut params.clone())
    }

    /// Plan a method the editor service answers: its value, or a sample for the caller to
    /// evaluate where it chooses, and what its handler reports it changed. The catalog owner calls
    /// this, so a sample through a spatial layer never runs on its thread. `params` are the
    /// request's own: a service handler may take values out of them rather than copy them, and
    /// puts back whatever it does not keep ([`ServiceHandler`]).
    pub(super) fn plan_taking(
        &self,
        service: &mut EditorService,
        session: &mut ClientSession,
        params: &mut Value,
    ) -> Result<(Planned, Changed), Error> {
        let read = |value: Value| (Planned::Value(value), Changed::Nothing);
        let mutated = |mutated: Mutated| (Planned::Value(mutated.value), mutated.changed);
        match self {
            Self::Host(MethodSpec {
                handler: Handler::Planned(handler),
                ..
            }) => handler(service, session, params).map(|planned| (planned, Changed::Nothing)),
            Self::Host(MethodSpec {
                handler: Handler::Service(handler),
                ..
            }) => handler(service, session, params).map(read),
            Self::Host(MethodSpec {
                handler: Handler::Mutating(handler),
                ..
            }) => handler(service, session, params).map(mutated),
            Self::Action(action_id) => {
                edit_action(service, session, action_id, params).map(mutated)
            }
            Self::Query(query_id) => module_query(service, session, query_id, params)
                .map(|plan| (plan, Changed::Nothing)),
            Self::Host(MethodSpec {
                name,
                handler: Handler::Owner(_),
                ..
            }) => Err(owner_answered(name)),
            Self::Task(_) => Err(owner_answered("a task")),
        }
    }
}

fn owner_answered(name: &str) -> Error {
    Error::internal(format!("{name} is answered by the catalog owner"))
}

/// Whether a task can reach the network: a capability it uses sends a request. A download is the
/// resource install's, which the task only reads once installed, and a local runtime sends nothing.
fn task_reaches_network(
    descriptor: &crate::ModuleDescriptor,
    task: &crate::capabilities::descriptor::TaskDescriptor,
) -> bool {
    descriptor.capabilities.iter().any(|capability| {
        task.uses.contains(&capability.id)
            && matches!(
                capability.kind,
                crate::capabilities::descriptor::CapabilityKind::RemoteImageRequest { .. }
            )
    })
}

/// Task method names are generated in a third namespace: task `generate-proof-tint` is
/// `task.generate-proof-tint`.
pub(super) fn task_method(task_id: &str) -> String {
    format!("{TASK_PREFIX}{task_id}")
}

pub(super) fn find(service: &EditorService, name: &str) -> Option<Method> {
    let registry = service.registry();
    if let Some(spec) = METHODS.iter().find(|spec| spec.name == name) {
        return spec.served(registry).then_some(Method::Host(spec));
    }
    if let Some(task_id) = name.strip_prefix(TASK_PREFIX) {
        return registry
            .task(task_id)
            .map(|(_, task)| Method::Task(task.id.clone()));
    }
    if let Some(action) = registry.action_for_method(name) {
        return Some(Method::Action(action.descriptor().id.clone()));
    }
    registry
        .query_for_method(name)
        .map(|query| Method::Query(query.descriptor().id.clone()))
}

/// The envelope of a host method by name, for test clients that fill it in.
#[cfg(test)]
pub(crate) fn host_envelope(name: &str) -> Envelope {
    METHODS
        .iter()
        .find(|spec| spec.name == name)
        .map_or(Envelope::None, |spec| spec.params.envelope)
}

/// One method's entry in `schema.list`: the one shape every method is listed in, whether the host,
/// a module's action, query or task, or a mask command declares it. Whether it mutates and the
/// envelope it names are [`Method::envelope`], the envelope dispatch requires. `required` and
/// `optional` are the fields the method has beside its `declared` parameters, such as its envelope;
/// every method lists its declared parameters, typed with the one parameter vocabulary, and an
/// action or a mask command also lists whether it is a `patch`.
///
/// A declared parameter is required exactly when the descriptor declares it required, it carries no
/// default and the method is not a patch or the parameter is an identity: a patch carries whichever
/// fields the caller names, but the identities it addresses say which state those fields merge over,
/// and a default is what a client seeds or resets the field to. Every other one is optional.
fn method_schema(
    registry: &ModuleRegistry,
    method: &Method,
    mut required: Vec<Value>,
    mut optional: Map<String, Value>,
    notes: &str,
    declared: Option<&[ParameterDescriptor]>,
    patch: Option<bool>,
) -> Value {
    for parameter in declared.unwrap_or_default() {
        if parameter.required
            && parameter.default.is_none()
            && (patch != Some(true) || parameter.kind.is_identity())
        {
            required.push(json!(parameter.name));
        } else {
            optional.insert(parameter.name.clone(), json!(parameter.notes));
        }
    }
    let envelope = method.envelope();
    let mut schema = json!({
        "mutates": method.mutates(),
        "required": required,
        "optional": optional,
        "notes": notes,
    });
    if let Some(parameters) = declared {
        schema["parameters"] = json!(parameters);
    }
    if let Some(name) = envelope.name() {
        schema["mutation"] = json!(name);
    }
    if let Some(of) = method.revision_of() {
        schema["revision_of"] = json!(of);
    }
    if method.session_scoped() {
        schema["session_scoped"] = json!(true);
    }
    // Every entry says whether it changes anything; one left undeclared, which a test refuses, is
    // listed as a change that may not be taken back.
    let effects = method.effects(registry);
    schema["read_only"] = json!(effects.read_only().unwrap_or(false));
    if let Some(reversible) = effects.reversible() {
        schema["reversible"] = json!(reversible);
    }
    if effects.network {
        schema["network"] = json!(true);
    }
    if method.permission_only().is_some() {
        schema["authority"] = json!(ClientAuthority::Permissions);
    }
    if let Method::Host(spec) = method {
        if !spec.images.is_empty() {
            schema["images"] = json!(spec.images);
        }
        // A job's own record, as job.read answers it and job.wait answers it under `job`, names
        // the pictures of its kind's result.
        let record = match spec.name {
            JOB_READ => Some(""),
            JOB_WAIT => Some("job."),
            _ => None,
        };
        if let Some(record) = record {
            let fields: Map<String, Value> = JOB_IMAGES
                .iter()
                .map(|(kind, fields)| {
                    let paths: Vec<String> = fields
                        .iter()
                        .map(|field| format!("{record}result.{field}"))
                        .collect();
                    ((*kind).to_owned(), json!(paths))
                })
                .collect();
            schema["job_images"] = json!({"kind": format!("{record}kind"), "fields": fields});
        }
    }
    if let Some(patch) = patch {
        schema["patch"] = json!(patch);
    }
    schema
}

/// The source kinds a module's generated methods apply to, listed only when the module does not
/// apply to every kind — as an effect's `sources` is — so a method of a module that applies
/// everywhere is listed exactly as before kinds were declared.
fn method_sources(descriptor: &crate::ModuleDescriptor) -> Option<Value> {
    let kinds: Vec<crate::SourceTag> = crate::SourceTag::EVERY
        .into_iter()
        .filter(|kind| descriptor.applies_to(*kind))
        .collect();
    (kinds.len() != crate::SourceTag::EVERY.len()).then(|| json!(kinds))
}

/// Mark each declared parameter of `action` that a control variant supersedes with `superseded:
/// [{source, by}]`: on the global target of a photo of `source` the field is refused and `by` —
/// `set-raw.temperature` — is its one path, so a client learns the refusal without trying it.
fn mark_superseded(schema: &mut Value, action: &str, superseded: &[crate::Superseded<'_>]) {
    let Some(parameters) = schema.get_mut("parameters").and_then(Value::as_array_mut) else {
        return;
    };
    for parameter in parameters {
        let Some(name) = parameter.get("name").and_then(Value::as_str) else {
            continue;
        };
        let by: Vec<Value> = superseded
            .iter()
            .filter(|field| field.action == action && field.parameter == name)
            .map(|field| json!({"source": field.source, "by": field.by()}))
            .collect();
        if !by.is_empty() {
            parameter["superseded"] = Value::Array(by);
        }
    }
}

pub fn schemas(registry: &ModuleRegistry) -> Value {
    // The host's own methods, from the parameters each one declares, listed as a generated
    // method's are: the envelope's `mutation` field is required and described once, below.
    let mut methods: Map<String, Value> = METHODS
        .iter()
        .filter(|spec| spec.served(registry))
        .map(|spec| {
            let required = spec
                .params
                .envelope
                .name()
                .map(|_| json!("mutation"))
                .into_iter()
                .collect();
            let schema = method_schema(
                registry,
                &Method::Host(spec),
                required,
                Map::new(),
                spec.notes,
                Some((spec.params.parameters)()),
                None,
            );
            (spec.name.to_owned(), schema)
        })
        .collect();
    let descriptors = registry.descriptors();
    let host = registry.host_descriptors();
    // The fields a control variant supersedes, derived once from the variants.
    let superseded = registry.superseded();
    // The modules' descriptors and the host's own — the `mask.*` family — through one loop, so a
    // client discovers a mask command and a module action from one listing in one shape. Each
    // method's name is the one its action or query is called through ([`crate::ActionRef::method`]).
    for descriptor in descriptors.iter().copied().chain(host) {
        // One maskable effect makes this module's actions carry the target field; the registry
        // answers the same question the same way for dispatch. The `mask` field is the host's and
        // no module parses it, so it is listed with the envelope rather than among the module's
        // declared parameters, and declared on its own as `target`, an identity parameter checked
        // like any other: sending it to any other action is a validation error naming that action.
        let maskable = descriptor.effects.iter().any(|effect| effect.maskable);
        let sources = method_sources(descriptor);
        for action in &descriptor.actions {
            let Some(resolved) = registry.resolve_action(&action.id) else {
                continue;
            };
            let target = crate::editor::mask_target_parameter();
            let mut optional = Map::new();
            if maskable {
                optional.insert(target.name.clone(), json!(target.notes));
            }
            // An analysis action's answer carries the report its plan used.
            let notes = match &action.analysis {
                Some(analysis) => format!(
                    "{} Returns the mutation result with analysis.{query}: the report query.{query} \
                     answers for the stack this call analysed, the one its values came from, also \
                     on a no-op; a deduplicated retry analyses nothing and carries none.",
                    action.notes,
                    query = analysis.query
                ),
                None => action.notes.clone(),
            };
            // An action its module offers only under an experiment flag says so, beside the
            // refusal it meets while the flag is off.
            let flags: Vec<&str> = registry
                .needed_flags(&action.id, None)
                .into_iter()
                .map(|(flag, _)| flag)
                .collect();
            let notes = if flags.is_empty() {
                notes
            } else {
                format!(
                    "{notes} Offered only while the experiment flag {} is on: while it is off \
                     this action is refused as not-ready with data.flag naming the flag, called \
                     directly, as a draft's action or as a step of a settings set; the stack's \
                     stored layers render the same either way.",
                    flags.join(" and ")
                )
            };
            let mut schema = method_schema(
                registry,
                &Method::Action(action.id.clone()),
                vec![json!("asset_id"), json!("mutation")],
                optional,
                &notes,
                Some(&action.parameters),
                Some(action.patch),
            );
            if maskable {
                schema["target"] = json!(target);
            }
            if let Some(sources) = &sources {
                schema["sources"] = sources.clone();
            }
            if !flags.is_empty() {
                schema["flags"] = json!(flags);
            }
            mark_superseded(&mut schema, &action.id, &superseded);
            methods.insert(resolved.method(), schema);
        }
        // A query reads the stack of `entry_id`, the session's selection by default.
        for query in &descriptor.queries {
            let Some(resolved) = registry.resolve_query(&query.id) else {
                continue;
            };
            let mut optional = Map::new();
            optional.insert(
                "entry_id".to_owned(),
                json!("entry to ask about; default the session's selection"),
            );
            // A maskable module's query asks about the target its actions would edit.
            let target = crate::editor::mask_target_parameter();
            if maskable && matches!(resolved, crate::QueryRef::Module(..)) {
                optional.insert(
                    target.name.clone(),
                    json!(
                        "the mask whose stack to ask about, as this module's actions take it; \
                         omit it to ask about the layer that applies everywhere"
                    ),
                );
            }
            let mut schema = method_schema(
                registry,
                &Method::Query(query.id.clone()),
                vec![json!("asset_id")],
                optional,
                &query.notes,
                Some(&query.parameters),
                None,
            );
            if maskable && matches!(resolved, crate::QueryRef::Module(..)) {
                schema["target"] = json!(target);
            }
            if let Some(sources) = &sources {
                schema["sources"] = sources.clone();
            }
            methods.insert(resolved.method(), schema);
        }
        // A task carries the `request` envelope, and `asset_id` and `profile_id` are its envelope
        // when it declares them. The request queues a task job and answers `{job_id, status}`; a
        // retry answers the first job.
        for task in &descriptor.tasks {
            let required = std::iter::once((true, "mutation"))
                .chain([(task.asset, "asset_id"), (task.profile, "profile_id")])
                .filter(|(declared, _)| *declared)
                .map(|(_, field)| json!(field))
                .collect();
            let notes = format!(
                "{} Checks the task's requirements (not-ready with data.requirements) and a live grant for each capability it uses (consent-required naming the first missing one) before anything is queued, then queues a task job on the module lane; returns {{job_id, status, deduplicated}}, and a retry with the same request_id returns the first job and starts none; the job's result, read with job.read, is {{result, artifacts}} when it succeeds",
                task.notes
            );
            let schema = method_schema(
                registry,
                &Method::Task(task.id.clone()),
                required,
                Map::new(),
                &notes,
                Some(&task.parameters),
                None,
            );
            methods.insert(task_method(&task.id), schema);
        }
    }
    json!({
        "protocol": PROTOCOL,
        "coordinate_space": "Each edit uses integer coordinates in its own input image stage after EXIF orientation. A pixel or colour edit addresses the content stage, the source after EXIF orientation, because the host places both before the quarter-turns, reflections and crop that carry them; a colour edit addresses every pixel of that stage and changes no dimension. A number parameter carries a finite JSON number within its declared range, such as an angle in degrees or a rectangle normalized to its stage; a JSON integer is accepted and passed through unchanged.",
        "methods": methods,
        "modules": descriptors,
        // The host's own descriptors, in the module shape: the `mask.*` family's actions, queries
        // and controls, which `module.list` lists under the same key.
        "host": host,
        // The host's path primitives, described here because a `points` parameter is the one
        // parameter kind whose value a client has to construct rather than move a widget to: a
        // painting action is a canvas gesture, so nothing in the control vocabulary edits a path.
        // Everything needed to post one — the coordinate space and its range, the stored precision,
        // the decimation the desktop applies before it posts, the deviation that leaves, and the
        // per-stroke bound — is published here, so an agent draws the same stored stroke a hand
        // does without reading any desktop code.
        "paths": {
            "coordinates": "A points parameter carries an ordered list of [x, y] positions in the content stage's normalized coordinates, in drawn order, where 1.0 is the stage's height on both axes, so a shape is the shape it looks like at any aspect ratio. Positions are not sorted and may repeat or reverse: a path is a path and not a function.",
            "range": [path::COORDINATE_MIN, path::COORDINATE_MAX],
            "stored_steps_per_unit": path::COORDINATE_STEPS_PER_UNIT,
            "decimation_tolerance_of_radius": path::DECIMATION_TOLERANCE_OF_RADIUS,
            "decimation_tolerance_min": path::DECIMATION_TOLERANCE_MIN,
            "grid_rounding": path::GRID_ROUNDING,
            "posted_points_per_stroke": path::POSTED_POINTS_PER_STROKE,
            "points_per_stroke": path::POINTS_PER_STROKE,
            "notes": "A posted path is snapped to a grid of stored_steps_per_unit steps per unit and decimated on that grid at a tolerance relative to the radius it is drawn with: decimation_tolerance_of_radius times the radius as stored on the same grid, and never less than decimation_tolerance_min. A stored position is therefore at most that tolerance plus grid_rounding from the position that was posted, and at one radius the same posted path always produces the same stored stroke. Decimation is idempotent: a desktop decimates at its radius before it posts, and a path posted undecimated arrives at the same stored bytes. A posted path holds at most posted_points_per_stroke positions, checked before decimation, and the stroke it decimates to at most points_per_stroke, checked after. A stroke is stored once under the hash of its contents and an entry's recipe references it by that hash, so a payload's strokes field holds addresses and never positions.",
        },
        // The one path bound that is the mask's own rather than the host path primitive's, so the
        // `paths` block above says nothing about masks and this one says what a mask adds. The mask
        // commands' widgets are the host descriptor's `controls`.
        "masks": {
            "points_per_mask": crate::POINTS_PER_MASK,
        },
        // ExportSettings, described once: export.plan, export.write, batch.export, the export
        // presets and the remembered export_last refer to it.
        "export_settings": crate::export::settings::schema(),
        // The session's `renderer`, which no method sets: what each value means, so a client reads
        // which renderer drew the desktop's picture, and why the reference did, without the desktop.
        "renderer": {
            "records": [crate::RendererRecord::Gpu, crate::RendererRecord::Reference],
            "reasons": crate::RendererReason::ALL.map(crate::RendererReason::as_str),
            "export_reasons": crate::RendererReason::EXPORT.map(crate::RendererReason::as_str),
            "notes": "session.state's renderer is {record, reason}, the same for every client of this owner. record gpu: the desktop's photo surface draws on its GPU, and reason is null; software is true when that GPU is the platform's software adapter (lavapipe on Linux, WARP on Windows), a rasterizer on the CPU, and is omitted otherwise. record reference: the CPU reference renderer draws the desktop's picture, slower, and reason says why: surface-pending before the desktop has drawn a photograph, which is when its photo surface checks its GPU stage; no-adapter when the GPU stage cannot run on this graphics device, when the host offers only a software adapter, which is not adopted and the desktop was not launched with --software-adapter, when the desktop's window draws on wgpu's OpenGL backend, on which the stage does not run, or when the desktop was launched with --no-gpu-render, which refuses it the same way; device-lost when the graphics device was lost, which nothing waits to recover. record reference with a null reason is an owner that draws nothing, such as luxforge-json, whose renderer is always the reference. The desktop reports it from its photo surface and the session reports it; no method sets it. A ready export's job.read result names the renderer that rendered its file in the same shape: record gpu with a null reason, or record reference with a null reason on an owner with no GPU, such as luxforge-json, and otherwise one of the reasons, one of export_reasons or the GPU plan's own code: requested when export.write asked for reference: true; surface-pending before the desktop has named the adapter its window draws with to its GPU tile worker, which it does once its photo surface has checked its GPU stage; no-adapter when the tile worker found no adapter or device it can render on; refused when the desktop was launched with --no-gpu-render; device-lost when the tile worker's device was lost, before or during the export, which then starts again on the reference; adapter-mismatch when the tile worker's adapter is not the one the window draws with; tiles-budget when the export's tiles would hold more than the tile worker's GPU budget; or the code of the GPU plan or stage that cannot draw the stack, such as no-program for a layer no GPU program replaces, or pipeline-failed.",
        },
        // A method whose effect lives only in the caller's session marks itself `session_scoped`.
        "session": {
            "notes": "A method marked session_scoped: true acts only on the calling client's session, such as its draft, previewed entry, view, workspace or browse selection, which ends when the client's connection closes: call it on a connection that also sends what depends on it, never on a connection of its own.",
        },
        // What each method's markers mean, for a client that adapts the registry, such as an MCP
        // adapter, without knowing any one method.
        "markers": {
            "notes": "authority: \"permissions\" marks a method only a client with permission authority may call at all; any other client is refused forbidden before its handler runs or a retry is answered (a method that needs it for one argument value, such as usage.set's opt-in, is not marked and says so in its notes). read_only is on every method: true only when it changes nothing at all, no catalog, library, session, preference, flag, job or file state (holding a wait is a read, and so is a call whose only effect is a derived, disposable record: a preview, an analysis report or the folder index listed again; mutates says only that a method carries a mutation envelope, and many methods change something without one, such as view.set, draft.* or job.cancel). reversible marks every method whose read_only is false and no read: true when its change can be put back through this API (history.undo, library.undo, the same method with the earlier value, removing exactly what it created, or setting the caller's own session state again; every edit.* and mask.* action is a history entry, and a task.* only adds a job and outputs nothing references, which job.cancel stops and releases), false when it discards something no call brings back or acts where Luxforge cannot take it back (a deletion, a secret, collected artifacts, released candidates, another client's session, a file written outside the catalog, a permission change, an installed update). network: true marks a method that can reach the network, never a read, omitted otherwise. images lists the dotted fields of a method's answer that hold the path of a JPEG the owner wrote for display; job_images, on job.read and job.wait, is {kind, fields}: kind is the answer's field naming the job's kind and fields maps a job kind to the dotted fields of the answer that hold such a path once its result is ready. A field absent from an answer holds none. An export's output is never marked.",
        },
        // Every mutating method names its envelope in its own `mutation` field.
        "mutation": {
            "revision": Envelope::Revision.fields(),
            "request": Envelope::Request.fields(),
            "notes": "Every mutating method carries a mutation envelope. A method that changes an asset or a module's settings, which have a revision, carries revision: expected_revision must be that revision or the request is a conflict, and the method's revision_of says whose revision it is: asset, the asset its asset_id names, as asset.state answers it; draft, the asset its draft_id's draft is bound to; module-settings, the settings of the module its module_id names, as module.settings.read answers them. Every other mutating method carries request. request_id and actor are 1..128 characters. A retry with the same request_id and the same input returns the first answer, marked deduplicated: true, and emits no event; the same request_id with different input is a conflict. An asset change's request_id is unique per asset and is remembered durably with the change; Other request IDs are unique per method family, the method name without its last segment. Catalog mutations (library, picks, folders, collections, removal, versions, presets, batches, Locate, merges and artifact collection) retain input identity and outcomes durably, independently of asset deletion and owner cache eviction. Admitted asynchronous catalog jobs freeze their targets: live retries reuse the job, completed retries reconstruct its result, and work interrupted by restart reports interruption and requires a fresh request ID. Session-only and external-store mutations, including module settings, use the bounded owner cache with no restart or eviction guarantee; an expired settings retry conflicts on its revision.",
        },
    })
}

/// The history page `history.list` and `history.lineage` answer when the request names no `limit`.
const DEFAULT_HISTORY_PAGE: usize = 50;

host_params! {
    pub(super) struct AssetParams {
        asset_id: AssetId = asset(),
    }
}

host_params! {
    pub(super) struct EntryParams {
        asset_id: AssetId = asset(),
        entry_id: EntryId = entry(),
    }
}

host_params! {
    pub(super) struct PreviewSelect {
        asset_id: AssetId = asset(),
        entry_id: EntryId = entry(),
        keep_geometry: Option<bool> = boolean().default(false).notes("show the entry with the geometry layers (orientation, straighten, crop) of the entry the session displays now, so only the adjustments differ; false shows the entry's own geometry"),
    }
}

host_params! {
    pub(super) struct PreviewCompare {
        asset_id: AssetId = asset(),
        enabled: Option<bool> = boolean().notes("true enters comparison, false restores the prior selection; omitted moves an active divider"),
        position: Option<f32> = number(0.0, 1.0).notes("fraction occupied by Before; initial 0.5"),
    }
}

host_params! {
    pub(super) struct SourceInspect {
        asset_id: AssetId = asset(),
        entry_id: Option<EntryId> = entry().notes("historical entry; default current"),
    }
}

host_params! {
    pub(super) struct HistoryList {
        asset_id: AssetId = asset(),
        before_sequence: Option<u64> = sequence().notes("list the entries before this sequence; default the newest"),
        limit: Option<usize> = integer(1, MAX_HISTORY_PAGE as i64).default(DEFAULT_HISTORY_PAGE),
        collapsed: Option<bool> = boolean().default(false).notes("list the entries auto-collapse hid too, each marked collapsed"),
    }
}

host_params! {
    pub(super) struct HistoryLineage {
        asset_id: AssetId = asset(),
        entry_id: Option<EntryId> = entry().notes("start entry; default current"),
        limit: Option<usize> = integer(1, MAX_HISTORY_PAGE as i64).default(DEFAULT_HISTORY_PAGE),
    }
}

host_params! {
    pub(super) struct RecipeDescribe {
        asset_id: AssetId = asset(),
        entry_id: Option<EntryId> = entry().notes("entry to describe; default current"),
    }
}

host_params! {
    pub(super) struct Navigate {
        asset_id: AssetId = asset(),
        mutation: Mutation,
    }
}

host_params! {
    pub(super) struct Restore {
        asset_id: AssetId = asset(),
        mutation: Mutation,
        entry_id: EntryId = entry(),
    }
}

host_params! {
    pub(super) struct VersionCreate {
        asset_id: AssetId = asset(),
        name: String = string(MAX_VERSION_NAME).notes("non-empty after trimming"),
        mutation: MutationRequest,
        entry_id: Option<EntryId> = entry().notes("entry to name; default current"),
    }
}

host_params! {
    pub(super) struct VersionDelete {
        asset_id: AssetId = asset(),
        name: String = string(MAX_VERSION_NAME),
        mutation: MutationRequest,
    }
}

host_params! {
    pub(super) struct PresetParams {
        preset_id: PresetId = preset(),
    }
}

host_params! {
    pub(super) struct PresetCreate {
        name: String = string(MAX_PRESET_NAME).notes("non-empty after trimming"),
        settings: Map<String, Value> = settings(),
        mutation: MutationRequest,
        group: Option<String> = string(MAX_PRESET_GROUP).notes("non-empty after trimming; default User presets"),
    }
}

host_params! {
    pub(super) struct PresetCapture {
        asset_id: AssetId = asset(),
        fields: Option<Map<String, Value>> = json("{action: [field, ...] or true}: the fields of each field-patch action to read, true for all of them; give this or groups"),
        groups: Option<Vec<String>> = json("[id, ...]: 1 to 64 preset.groups group or analysis-step ids, each group read as its fields and each step as true; give this or fields"),
        changed_from: Option<EntryId> = entry().notes("read every settings field whose value differs from this entry of the photograph's, in place of fields and groups; {} when none does"),
        entry_id: Option<EntryId> = entry().notes("entry to read; default the session's selection"),
    }
}

host_params! {
    pub(super) struct PresetGroups {
        asset_id: Option<AssetId> = asset().notes("describe each group on this photograph's entry; default no photograph"),
        entry_id: Option<EntryId> = entry().notes("entry to read, with asset_id; default the session's selection"),
    }
}

host_params! {
    pub(super) struct PresetUpdate {
        preset_id: PresetId = preset(),
        mutation: MutationRequest,
        name: Option<String> = string(MAX_PRESET_NAME).notes("non-empty after trimming"),
        group: Option<String> = string(MAX_PRESET_GROUP).notes("non-empty after trimming"),
        settings: Option<Map<String, Value>> = settings().notes("checked against the registry"),
    }
}

host_params! {
    pub(super) struct PresetDelete {
        preset_id: PresetId = preset(),
        mutation: MutationRequest,
    }
}

host_params! {
    pub(super) struct PresetInspect {
        content: String = text(MAX_PRESET_BYTES).notes("the preset file's text"),
        file_name: Option<String> = name().notes("the file's name, for the fallback preset name and the origin"),
    }
}

host_params! {
    pub(super) struct PresetImport {
        content: String = text(MAX_PRESET_BYTES).notes("the preset file's text"),
        mutation: MutationRequest,
        file_name: Option<String> = name().notes("the file's name, for the fallback preset name and the origin"),
        name: Option<String> = string(MAX_PRESET_NAME).notes("overrides the file's name"),
        group: Option<String> = string(MAX_PRESET_GROUP).notes("overrides the file's group; default Imported"),
    }
}

host_params! {
    pub(super) struct ViewSet {
        zoom: Option<Zoom> = json("{mode: fit} or {mode: percent, value: 10..1600}"),
        pan_x: Option<f32> = number(f32::MIN as f64, f32::MAX as f64).notes("logical pixels from the zoomed stage's left edge to the viewport's; default the session's"),
        pan_y: Option<f32> = number(f32::MIN as f64, f32::MAX as f64).notes("logical pixels from the zoomed stage's top edge to the viewport's; default the session's"),
    }
}

/// Every preference as `preferences.read` and `preferences.set` answer them.
pub(super) fn preference_values(
    preferences: &crate::preferences::Preferences,
    default_originals: Option<&std::path::Path>,
) -> Value {
    json!({
        "performance_expanded": preferences.performance_expanded(),
        "auto_collapse_history": preferences.auto_collapse_history(),
        "auto_lens_profile": preferences.auto_lens_profile(),
        "raw_look": preferences.raw_look(),
        "mask_overlay_colour": preferences.mask_overlay_colour(),
        "canvas_background": preferences.canvas_background(),
        "interface_size": preferences.interface_size(),
        "catalog": preferences.catalog,
        "originals_folder": preferences.originals_folder(default_originals),
        "workspace": preferences.workspace(),
        "brush": preferences.brush,
        "window": preferences.window,
        "export_last": preferences.export_last,
        "hdr_merge": preferences.hdr_merge,
        "panorama_merge": preferences.panorama_merge,
        "theme": preferences.theme(),
        "theme_follows_omarchy": preferences.theme_follows_omarchy(),
        "update_checks": preferences.update_checks(),
        "update_install_automatically": preferences.update_install_automatically(),
        "update_ask_to_move": preferences.update_ask_to_move(),
        "select_introduction_seen": preferences.select_introduction_seen(),
        "develop_last": preferences.develop_last,
        "update_skipped_version": preferences.update_skipped_version,
        "module_layout": preferences.module_layout,
        "usage_statistics": crate::usage::consent::public_record(preferences.usage_statistics.as_ref()),
    })
}

host_params! {
    pub(super) struct WorkspaceSet {
        state_panel: Option<bool> = boolean(),
        tools_panel: Option<bool> = boolean(),
        mode: Option<String> = name().notes("pointer or an available module id that declares a canvas interaction"),
        thirds: Option<bool> = boolean(),
        information: Option<bool> = boolean().notes("show the image-information overlay; off by default; changes no history or frame"),
        clip_shadows: Option<bool> = boolean().notes("show the shadow clipping overlay"),
        clip_highlights: Option<bool> = boolean().notes("show the highlight clipping overlay"),
        // Each spelling is declared as an option, so a client reads the vocabulary from the schema
        // and an unknown one is refused with the vocabulary spelled out.
        mask_overlay: Option<String> = enumeration(MaskOverlayMode::ALL.map(MaskOverlayMode::as_str)).notes("what the canvas draws of the selected mask"),
        mask_handles: Option<bool> = boolean().notes("show mask gradient handles independently of coverage; on by default"),
        mask_overlay_colour: Option<String> = enumeration(MaskOverlayColour::ALL.map(MaskOverlayColour::as_str)).notes("the tint the mask overlay is drawn in"),
        views: Option<Vec<ViewSelection>> = json(&format!("[{{module, group?, view}}]: the view each named tab row shows, by id; module is a registered module id, group the id of its group that declares layout: tabs (omitted for the module's own tabs, as module.list's layout says), view the id of one of that row's tabs, a child group or a view; each entry replaces that row's choice, others keep theirs, a row with no choice shows its first view, and a session holds at most {MAX_VIEW_SELECTIONS} choices; an unknown module, group or view is refused by name and nothing is written; presentation state only: no recipe field, history entry or frame")),
        reference: Option<Option<AssetId>> = asset().notes("the photograph to show beside the one being edited, for comparison; null shows none; the session answers {asset_id, name}; a client that draws it reads its large preview with preview.read"),
        crop_guides: Option<String> = enumeration(CropGuides::ALL.map(CropGuides::as_str)).notes("the composition guides drawn inside the crop frame"),
        crop_guides_turn: Option<u8> = integer(0, i64::from(CropGuides::TURNS) - 1).notes("which way round the triangles and golden-spiral guides are drawn"),
    }
}

host_params! {
    pub(super) struct DraftBegin {
        asset_id: AssetId = asset(),
        action: String = name().notes("the action the draft edits: a module action or a mask.* gesture"),
        /// The mask and component a `mask.*` gesture edits. A module action's draft takes neither.
        mask: Option<MaskId> = mask().notes("the mask a mask.* gesture edits, or the mask an action of a maskable effect drafts through"),
        component: Option<ComponentId> = component().notes("the component inside that mask, for a mask.* gesture only"),
        /// The correction an operation-bound module action edits, sent as that action's declared
        /// correction identity parameter.
        operation: Option<CorrectionId> = correction().notes("the correction an operation-bound module action edits (a pin, source or size drag of one correction), sent as the action's own correction identity parameter; refused for an action that names none and for a correction the current layer does not hold"),
    }
}

host_params! {
    pub(super) struct DraftSet {
        draft_id: DraftId = draft(),
        fields: Map<String, Value> = json("{field: value}: the action's fields to set, each checked against its declaration"),
    }
}

host_params! {
    pub(super) struct DraftParams {
        draft_id: DraftId = draft(),
    }
}

host_params! {
    pub(super) struct DraftCommit {
        draft_id: DraftId = draft(),
        mutation: Mutation,
    }
}

host_params! {
    pub(super) struct RenderSample {
        asset_id: AssetId = asset(),
        x: u32 = pixel_coordinate(),
        y: u32 = pixel_coordinate(),
        draft_id: Option<DraftId> = draft().notes("this client's draft to sample instead of the stored stack"),
    }
}

host_params! {
    pub(super) struct RenderLocate {
        asset_id: AssetId = asset(),
        x: u32 = pixel_coordinate(),
        y: u32 = pixel_coordinate(),
        entry_id: Option<EntryId> = entry().notes("entry to locate in; default the session's selection"),
    }
}

host_params! {
    pub(super) struct RenderTransform {
        asset_id: AssetId = asset(),
        entry_id: Option<EntryId> = entry().notes("entry to answer for; default the session's selection"),
        draft_id: Option<DraftId> = draft().notes("this client's draft mapping instead of the stored stack"),
    }
}

host_params! {
    pub(super) struct ArtifactInspect {
        artifact_id: ArtifactId = artifact(),
    }
}

/// The modules `module.list` answers with: those that apply to a photo of `kind`, or every module
/// when no photo is named. Every module describes the source kinds its effects may exist on, so a
/// caller holding the whole list and filtering it with [`crate::ModuleDescriptor::applies_to`]
/// for a photo's kind holds exactly what naming that photo returns.
pub(super) fn listed_modules(
    registry: &crate::ModuleRegistry,
    kind: Option<crate::SourceTag>,
) -> Vec<&crate::ModuleDescriptor> {
    registry
        .descriptors()
        .into_iter()
        .filter(|module| kind.is_none_or(|kind| module.applies_to(kind)))
        .collect()
}

/// Every generated action method, a module's `edit.<id>` and a host `mask.*` command alike:
/// `asset_id` and `mutation` are the envelope, the remaining top-level fields are the action's
/// declared parameters, and the editor's one action path answers.
fn edit_action(
    service: &mut EditorService,
    session: &mut ClientSession,
    action_id: &str,
    request: &Value,
) -> Result<Mutated, Error> {
    let mut parameters = params::generated(request)?;
    let asset_id: AssetId = params::take(&mut parameters, "asset_id")?;
    require_current(session, &asset_id)?;
    if session.draft.is_some() && service.registry().contains_analysis(action_id, &parameters) {
        return Err(Error::validation(
            "finish or discard the draft before running an analysis action",
        ));
    }
    let mutation: Mutation = params::take(&mut parameters, "mutation")?;
    let result = service.run_action(&asset_id, mutation, action_id, Value::Object(parameters))?;
    Mutated::asset(&result.mutation, &result)
}

/// Every generated query method, a module's `query.<id>` and the host's `mask.list` and
/// `mask.sample-input` alike: `asset_id` is the envelope, `entry_id` names the stack to ask about
/// and defaults to the session's selection exactly as `render.sample` does, and the remaining
/// top-level fields are the query's declared parameters.
///
/// A query is read-only, so unlike an edit it does not require the session to be on current: a
/// client inspecting a historical entry may ask about that entry. Nothing is committed and no event
/// is emitted, whether the query answers or refuses.
fn module_query(
    service: &mut EditorService,
    session: &mut ClientSession,
    query_id: &str,
    request: &Value,
) -> Result<Planned, Error> {
    let mut parameters = params::generated(request)?;
    let asset_id: AssetId = params::take(&mut parameters, "asset_id")?;
    let entry_id = params::take_optional(&mut parameters, "entry_id")?;
    let entry_id = selected_entry(service, session, &asset_id, entry_id)?;
    let parameters = Value::Object(parameters);
    // A query that runs a model is checked and bound here and answered by the query worker.
    if let Some(query) = service.worker_query(&asset_id, &entry_id, query_id, &parameters)? {
        return Ok(Planned::Worker(Box::new(query)));
    }
    if service.registry().analysis_query(query_id) {
        return service
            .query_plan(&asset_id, &entry_id, query_id, parameters)
            .map(|plan| Planned::Query(Box::new(plan)));
    }
    let result = service.run_query(&asset_id, &entry_id, query_id, parameters.clone());
    if service.take_pixel_read().is_some() {
        return service
            .query_plan(&asset_id, &entry_id, query_id, parameters)
            .map(|plan| Planned::Query(Box::new(plan)));
    }
    result.map(Planned::Value)
}

fn history_undo(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: Navigate,
) -> Result<Mutated, Error> {
    require_current(session, &p.asset_id)?;
    let result = service.undo(&p.asset_id, p.mutation)?;
    Mutated::asset(&result, &result)
}

fn history_redo(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: Navigate,
) -> Result<Mutated, Error> {
    require_current(session, &p.asset_id)?;
    let result = service.redo(&p.asset_id, p.mutation)?;
    Mutated::asset(&result, &result)
}

fn history_restore(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: Restore,
) -> Result<Mutated, Error> {
    let result = service.restore(&p.asset_id, p.mutation, &p.entry_id)?;
    // Restoring makes the restored state current, so this asset's preview returns to it; a
    // selection of another asset is left as it is.
    if !session.preview.can_edit(&p.asset_id) {
        session
            .preview
            .select(&p.asset_id, HistorySelection::Current)?;
        session.touch();
    }
    Mutated::asset(&result, &result)
}

fn version_create(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: VersionCreate,
) -> Result<Mutated, Error> {
    let result =
        service.create_version(&p.asset_id, &p.name, p.entry_id.as_ref(), &p.mutation.actor)?;
    Mutated::unrevised(result.outcome, &result)
}

fn version_delete(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: VersionDelete,
) -> Result<Mutated, Error> {
    let result = service.delete_version(&p.asset_id, &p.name)?;
    Mutated::unrevised(result.outcome, &result)
}

fn preset_read(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: PresetParams,
) -> Result<Value, Error> {
    let (record, source_text) = service.preset(&p.preset_id)?;
    let mut preset = value(record)?;
    preset["source_text"] = json!(source_text);
    Ok(json!({"preset": preset}))
}

fn preset_create(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: PresetCreate,
) -> Result<Mutated, Error> {
    let preset =
        service.create_preset(&p.name, p.group.as_deref(), &p.settings, &p.mutation.actor)?;
    Mutated::unrevised(MutationOutcome::Applied, json!({"preset": preset}))
}

/// Capture reads the entry the caller names, or the session's selection exactly as `render.sample`
/// resolves it, so the desktop captures the entry it displays.
fn preset_capture(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: PresetCapture,
) -> Result<Value, Error> {
    if let Some(from) = &p.changed_from {
        if p.fields.is_some() || p.groups.is_some() {
            return Err(Error::validation(
                "preset.capture takes changed_from in place of fields and groups",
            ));
        }
        let entry_id = selected_entry(service, session, &p.asset_id, p.entry_id)?;
        return Ok(json!({"settings": service.changed_settings(&p.asset_id, from, &entry_id)?}));
    }
    let fields = match (p.fields, p.groups) {
        (Some(fields), None) => fields,
        (None, Some(groups)) => {
            crate::settings_groups(service.registry().descriptors()).capture_fields(&groups)?
        }
        _ => {
            return Err(Error::validation(
                "preset.capture takes exactly one of fields and groups",
            ));
        }
    };
    let entry_id = selected_entry(service, session, &p.asset_id, p.entry_id)?;
    Ok(json!({"settings": service.capture_preset(&p.asset_id, &entry_id, &fields)?}))
}

/// The settings groups, and with a photograph, each group on the entry the caller names or the
/// session's selection, exactly as capture resolves it.
fn preset_groups(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: PresetGroups,
) -> Result<Value, Error> {
    let photo = match (p.asset_id, p.entry_id) {
        (Some(asset_id), entry_id) => {
            let entry_id = selected_entry(service, session, &asset_id, entry_id)?;
            Some((asset_id, entry_id))
        }
        (None, Some(_)) => return Err(Error::validation("entry_id needs asset_id")),
        (None, None) => None,
    };
    value(service.preset_groups(photo.as_ref().map(|(asset, entry)| (asset, entry)))?)
}

fn preset_update(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: PresetUpdate,
) -> Result<Mutated, Error> {
    let result = service.update_preset(
        &p.preset_id,
        &p.mutation.actor,
        p.name.as_deref(),
        p.group.as_deref(),
        p.settings.as_ref(),
    )?;
    Mutated::unrevised(result.outcome, &result)
}

fn preset_delete(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: PresetDelete,
) -> Result<Mutated, Error> {
    let outcome = service.delete_preset(&p.preset_id)?;
    Mutated::unrevised(
        outcome,
        json!({"outcome": outcome, "deleted": outcome == MutationOutcome::Applied}),
    )
}

fn preset_import(
    service: &mut EditorService,
    _: &mut ClientSession,
    p: PresetImport,
) -> Result<Mutated, Error> {
    let preset = service.import_preset(
        &p.content,
        p.file_name.as_deref(),
        p.name.as_deref(),
        p.group.as_deref(),
        &p.mutation.actor,
    )?;
    Mutated::unrevised(
        MutationOutcome::Applied,
        json!({"report": preset.report, "preset": preset}),
    )
}

fn preview_select(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: PreviewSelect,
) -> Result<Value, Error> {
    // The current entry is the live state, not a historical snapshot: selecting it is Return to
    // current, so the session keeps following later commits and editing stays enabled.
    if service.current_entry_id(&p.asset_id)? == p.entry_id {
        let generation = session
            .preview
            .select(&p.asset_id, HistorySelection::Current)?;
        session.touch();
        return Ok(json!({"generation": generation, "session": session_value(service, session)?}));
    }
    service.entry(&p.asset_id, &p.entry_id)?;
    // The geometry the session displays of this asset now: the framing it already shows, the
    // selected entry's own, or, at current, the current entry's. Selections are per asset, so a
    // selection of another asset never frames this one.
    let geometry = if p.keep_geometry.unwrap_or(false) {
        let displayed = match session.preview.selections.get(&p.asset_id) {
            Some(selected) => selected
                .geometry_from
                .clone()
                .unwrap_or_else(|| selected.entry_id.clone()),
            None => service.current_entry_id(&p.asset_id)?,
        };
        // An entry framed by itself is just that entry.
        Some(displayed).filter(|displayed| displayed != &p.entry_id)
    } else {
        None
    };
    let generation = session.preview.select_framed(
        &p.asset_id,
        HistorySelection::Entry(p.entry_id),
        geometry,
    )?;
    session.touch();
    Ok(json!({"generation": generation, "session": session_value(service, session)?}))
}

fn preview_compare(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: PreviewCompare,
) -> Result<Value, Error> {
    let active = session.preview.comparison.as_ref();
    if active.is_some_and(|comparison| comparison.asset_id != p.asset_id) {
        return Err(Error::validation("exit the other asset's comparison first"));
    }
    if p.enabled == Some(false) {
        if let Some(comparison) = session.preview.comparison.clone() {
            let (selection, geometry) = match comparison.previous {
                Some(previous) => (
                    HistorySelection::Entry(previous.entry_id),
                    previous.geometry_from,
                ),
                None => (HistorySelection::Current, None),
            };
            session
                .preview
                .select_framed(&p.asset_id, selection, geometry)?;
        }
    } else if active.is_some() {
        if let Some(position) = p.position {
            session.preview.comparison.as_mut().unwrap().position = position;
        }
    } else if p.enabled == Some(true) {
        if session.draft.is_some() {
            return Err(Error::validation(
                "finish or discard the draft before comparing",
            ));
        }
        let previous = session.preview.selections.get(&p.asset_id).cloned();
        let after_entry = previous
            .as_ref()
            .map(|selected| selected.entry_id.clone())
            .unwrap_or(service.current_entry_id(&p.asset_id)?);
        // One bounded row query; no history snapshots, source bytes or derived pixels are read.
        let original = service
            .history(&p.asset_id, Some(1), 1)?
            .entries
            .into_iter()
            .next()
            .ok_or_else(|| Error::validation("the asset has no Original entry"))?
            .id;
        let framing = previous
            .as_ref()
            .and_then(|selected| selected.geometry_from.clone())
            .unwrap_or_else(|| after_entry.clone());
        session.preview.select_framed(
            &p.asset_id,
            HistorySelection::Entry(original),
            Some(framing),
        )?;
        session.preview.comparison = Some(crate::preview::Comparison {
            asset_id: p.asset_id,
            after_entry,
            previous,
            position: p.position.unwrap_or(0.5),
        });
    } else {
        return Err(Error::validation(
            "enter comparison before moving its divider",
        ));
    }
    session.touch();
    Ok(
        json!({"generation": session.preview.generation, "session": session_value(service, session)?}),
    )
}

fn preview_return_current(
    service: &mut EditorService,
    session: &mut ClientSession,
    _: NoParams,
) -> Result<Value, Error> {
    let generation = session.preview.return_current();
    session.touch();
    Ok(json!({"generation": generation, "session": session_value(service, session)?}))
}

fn view_set(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: ViewSet,
) -> Result<Value, Error> {
    if let Some(zoom) = p.zoom {
        session.preview.view.set_zoom(zoom)?;
    }
    if p.pan_x.is_some() || p.pan_y.is_some() {
        session.preview.view.pan_to(
            p.pan_x.unwrap_or(session.preview.view.pan_x),
            p.pan_y.unwrap_or(session.preview.view.pan_y),
        )?;
    }
    session.touch();
    session_value(service, session)
}

/// The canvas modes this registry offers: the pointer plus every available module that declares a
/// canvas interaction. `O(modules)`; it touches no image resource.
fn canvas_modes(registry: &ModuleRegistry) -> Vec<String> {
    // The host modes first: the pointer and the mask mode — a mask is a host object rather than a
    // module. The host's area picks are not modes: a range component's eyedropper is armed inside
    // Mask mode. Then one per module that declares a canvas.
    let mut modes = vec![POINTER_MODE.to_owned(), MASK_MODE.to_owned()];
    modes.extend(
        registry
            .descriptors()
            .iter()
            .filter(|descriptor| descriptor.is_available() && descriptor.canvas.is_some())
            .map(|descriptor| descriptor.id.clone()),
    );
    modes
}

/// The session's view selections with `chosen` applied, each checked against the registry's
/// descriptors: a registered module, its own top-level tab row or a group of it that declares
/// tabs, and one of that row's tabs. Each choice replaces its row's earlier one; the result is
/// sorted by (module, group). Refused by name, writing nothing, on the first bad entry, and on the
/// first that would hold a row past [`MAX_VIEW_SELECTIONS`]: the one bound, which since every
/// accepted entry names a distinct row also bounds how much of a request is read.
/// `O(chosen × (controls + stored))`, with `chosen` and `stored` at most the bound; reads no recipe.
fn chosen_views(
    registry: &ModuleRegistry,
    stored: &[ViewSelection],
    chosen: &[ViewSelection],
) -> Result<Vec<ViewSelection>, Error> {
    let mut views = stored.to_vec();
    for (at, selection) in chosen.iter().enumerate() {
        let ViewSelection {
            module,
            group,
            view,
        } = selection;
        let row = group.as_ref().map_or_else(
            || "the top-level tab row".to_owned(),
            |group| format!("tab row {group}"),
        );
        if chosen[..at]
            .iter()
            .any(|earlier| earlier.module == *module && earlier.group == *group)
        {
            return Err(Error::validation(format!(
                "views names {row} of {module} twice"
            )));
        }
        let provider = registry
            .module(module)
            .ok_or_else(|| Error::validation(format!("views names unknown module {module}")))?;
        let offered = provider
            .descriptor()
            .views_at(group.as_deref())
            .ok_or_else(|| {
                Error::validation(format!(
                    "views names {row} of {module}, which it does not declare"
                ))
            })?;
        if !offered.contains(&view.as_str()) {
            return Err(Error::validation(format!(
                "views names view {view} of {row} of {module}; its views are {}",
                offered.join(", ")
            )));
        }
        let full = views.len() == MAX_VIEW_SELECTIONS;
        match views
            .iter_mut()
            .find(|stored| stored.module == *module && stored.group == *group)
        {
            Some(stored) => stored.view = view.clone(),
            None if full => {
                return Err(Error::validation(format!(
                    "views names more tab rows than the {MAX_VIEW_SELECTIONS} a session holds"
                )));
            }
            None => views.push(selection.clone()),
        }
    }
    views.sort();
    Ok(views)
}

fn workspace_set(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: WorkspaceSet,
) -> Result<Value, Error> {
    // Validate before changing anything, so a rejected request leaves the session as it was.
    if let Some(mode) = &p.mode {
        let modes = canvas_modes(service.registry());
        if !modes.iter().any(|accepted| accepted == mode) {
            return Err(Error::validation(format!(
                "mode must be one of {}",
                modes.join(", ")
            )));
        }
    }
    let mask_overlay = match &p.mask_overlay {
        None => None,
        Some(value) => Some(MaskOverlayMode::parse(value).ok_or_else(|| {
            Error::validation(format!(
                "mask_overlay must be one of {}",
                MaskOverlayMode::ALL.map(MaskOverlayMode::as_str).join(", ")
            ))
        })?),
    };
    let mask_overlay_colour = match &p.mask_overlay_colour {
        None => None,
        Some(value) => Some(MaskOverlayColour::parse(value).ok_or_else(|| {
            Error::validation(format!(
                "mask_overlay_colour must be one of {}",
                MaskOverlayColour::ALL
                    .map(MaskOverlayColour::as_str)
                    .join(", ")
            ))
        })?),
    };
    let views = match &p.views {
        None => None,
        Some(chosen) => Some(chosen_views(
            service.registry(),
            &session.workspace.views,
            chosen,
        )?),
    };
    let crop_guides = match &p.crop_guides {
        None => None,
        Some(value) => Some(CropGuides::parse(value).ok_or_else(|| {
            Error::validation(format!(
                "crop_guides must be one of {}",
                CropGuides::ALL.map(CropGuides::as_str).join(", ")
            ))
        })?),
    };
    let reference = match p.reference {
        None => None,
        Some(None) => Some(None),
        Some(Some(asset_id)) => {
            let original = service.photo_original(&asset_id, None)?;
            let name = original.locator.file_name().unwrap_or_default();
            Some(Some(Box::new(ReferencePhoto {
                asset_id,
                name: name.to_string_lossy().into_owned(),
            })))
        }
    };
    if let Some(guides) = crop_guides {
        session.workspace.crop_guides = guides;
    }
    if let Some(turn) = p.crop_guides_turn {
        session.workspace.crop_guides_turn = turn;
    }
    if let Some(reference) = reference {
        session.workspace.reference = reference;
    }
    if let Some(mode) = p.mode {
        session.workspace.mode = mode;
    }
    // A view is which tab of a declared tab row this client shows: no recipe, history or frame.
    if let Some(views) = views {
        session.workspace.views = views;
    }
    if let Some(state_panel) = p.state_panel {
        session.workspace.state_panel = state_panel;
    }
    if let Some(tools_panel) = p.tools_panel {
        session.workspace.tools_panel = tools_panel;
    }
    if let Some(thirds) = p.thirds {
        session.workspace.thirds = thirds;
    }
    if let Some(information) = p.information {
        session.workspace.information = information;
    }
    // Overlay settings are per-client view state: they change no raster, recipe or histogram.
    if let Some(clip_shadows) = p.clip_shadows {
        session.workspace.clip_shadows = clip_shadows;
    }
    if let Some(clip_highlights) = p.clip_highlights {
        session.workspace.clip_highlights = clip_highlights;
    }
    // The mask overlay is the same kind of view state: it chooses what the canvas draws of the
    // selected mask and commits nothing.
    if let Some(mode) = mask_overlay {
        session.workspace.mask_overlay = mode;
    }
    if let Some(visible) = p.mask_handles {
        session.workspace.mask_handles = visible;
    }
    if let Some(colour) = mask_overlay_colour {
        session.workspace.mask_overlay_colour = colour;
    }
    session.touch();
    session_value(service, session)
}

/// Plan one pixel against the stack the caller names, reading the session and the catalog now,
/// in `O(layers)`: it is returned planned, for the catalog owner to hand to its tile service,
/// which reads the pixel off the owner's thread.
fn render_sample(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: RenderSample,
) -> Result<Planned, Error> {
    let plan = match &p.draft_id {
        // A draft's effective recipe answers the point, so a readout during a gesture matches the
        // frame the same draft is previewing.
        Some(draft_id) => {
            let draft = session.held_draft(draft_id)?;
            service.point_draft(&p.asset_id, draft, p.x, p.y)?
        }
        None => {
            let entry_id = selected_entry(service, session, &p.asset_id, None)?;
            let framing = session_framing(session, &p.asset_id, None);
            service.point_selected(
                &p.asset_id,
                AnalysisSelection::framed(&entry_id, framing.as_ref()),
                p.x,
                p.y,
            )?
        }
    };
    Ok(Planned::Sample(Box::new(plan)))
}

pub(super) fn sample_value(sample: PixelSample) -> Result<Value, Error> {
    let mut sampled = value(sample)?;
    sampled["source_detail_ready"] = json!(true);
    Ok(sampled)
}

/// `conflicted` is derived, never notified: the asset moved under the draft. Every read, set,
/// commit and session report recomputes it from the asset's current revision.
pub(super) fn refresh_conflict(
    service: &EditorService,
    session: &mut ClientSession,
) -> Result<(), Error> {
    if let Some(draft) = &mut session.draft {
        draft.conflicted = draft.base_revision != service.revision(&draft.asset_id)?;
    }
    Ok(())
}

/// The session as a client reads it, with its draft's conflict state and its browse view's
/// staleness recomputed first.
pub(super) fn session_value(
    service: &EditorService,
    session: &mut ClientSession,
) -> Result<Value, Error> {
    refresh_conflict(service, session)?;
    crate::browse::refresh_stale(service, &mut session.browse)?;
    value(session)
}

/// The action a draft will run, and the parameters its fields are validated against.
///
/// Resolved through the registry's one action lookup, so a host `mask.*` command resolves here as a
/// module action does: `draft.set`, `draft.read` and `draft.reapply` validate a drafted gesture's
/// fields against the same declared parameters with the same generic check, and the conflict,
/// Discard and Reapply rules below are the delivered ones rather than a second copy.
fn draft_action<'a>(service: &'a EditorService, action_id: &str) -> Result<ActionRef<'a>, Error> {
    service
        .registry()
        .resolve_action(action_id)
        .ok_or_else(|| Error::validation(format!("unknown action {action_id}")))
}

fn draft_begin(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: DraftBegin,
) -> Result<Value, Error> {
    if let Some(draft) = &session.draft {
        return Err(Error::conflict(format!(
            "this client already holds draft {} of action {}",
            draft.draft_id, draft.action
        )));
    }
    if !session.preview.can_edit(&p.asset_id) {
        return Err(Error::validation(
            "return to current before drafting an edit",
        ));
    }
    // A gesture's target is the objects it edits, fixed when it begins and sent with its commit as
    // the request fields they are: a `mask.*` gesture's mask and component, or the host's one
    // `mask` field of a maskable module action, so a masked slider previews what it is about to
    // commit instead of committing blind. It is checked by the checks its commit runs, and a draft
    // its commit would refuse for what the photo is — a RAW development on a JPEG — is refused
    // here, in the commit's words, rather than at its first preview.
    let mut target: crate::DraftTarget = [
        ("mask", p.mask.map(|mask| mask.as_str().to_owned())),
        (
            "component",
            p.component.map(|component| component.as_str().to_owned()),
        ),
    ]
    .into_iter()
    .filter_map(|(name, identity)| identity.map(|identity| (name.to_owned(), identity)))
    .collect();
    // A correction is named by whichever parameter the action declares as its correction
    // identity, read from the declaration as every draft target is ([`crate::declared_target`]).
    if let Some(operation) = p.operation
        && let Some(action) = service.registry().resolve_action(&p.action)
    {
        let named = crate::declared_target(action.descriptor(), |kind| {
            (kind == crate::IdentityKind::Correction).then(|| operation.to_string())
        });
        if named.is_empty() {
            return Err(Error::validation(format!(
                "action {} names no correction; operation is the correction an \
                 operation-bound action edits",
                p.action
            )));
        }
        target.extend(named);
    }
    let target = service.draft_target(&p.asset_id, &p.action, target)?;
    let revision = service.revision(&p.asset_id)?;
    let mut draft = crate::Draft::new(&p.action, p.asset_id, revision);
    draft.target = target;
    session.pixel_memo.clear();
    session.draft = Some(draft);
    session.touch();
    value(session.draft.as_ref().expect("the draft just opened"))
}

/// `draft.set`. A brush tick posts its stroke's whole path, so the posted fields are taken out of
/// the request rather than copied: the request is parsed with them set aside, and the merged draft
/// takes them. Whatever the draft does not take goes back into the request — after a refusal, and
/// after a planning read the owner parks, whose call runs again from the same request.
fn draft_set(
    service: &mut EditorService,
    session: &mut ClientSession,
    params: &mut Value,
) -> Result<Value, Error> {
    let Some(Value::Object(posted)) = params.get_mut("fields") else {
        // Nothing to set aside: the parse answers as it does for any request, which is a refusal.
        let p = parse::<DraftSet>(params)?;
        return set_draft(service, session, &p.draft_id, p.fields).0;
    };
    let fields = std::mem::take(posted);
    let (answer, unused) = match parse::<DraftSet>(params) {
        Ok(p) => set_draft(service, session, &p.draft_id, fields),
        Err(error) => (Err(error), Some(fields)),
    };
    if let Some(fields) = unused {
        params["fields"] = Value::Object(fields);
    }
    answer
}

/// Merge `fields` into the held draft: the answer, and the fields themselves when the draft did not
/// take them.
fn set_draft(
    service: &EditorService,
    session: &mut ClientSession,
    draft_id: &DraftId,
    fields: Map<String, Value>,
) -> (Result<Value, Error>, Option<Map<String, Value>>) {
    let complete = match checked_set(service, session, draft_id, &fields) {
        Ok(complete) => complete,
        Err(error) => return (Err(error), Some(fields)),
    };
    let posted: Vec<String> = fields.keys().cloned().collect();
    let next = session
        .held_draft(draft_id)
        .expect("the draft was just checked")
        .merged(fields);
    // A partial gesture may still lack a required field. Once complete, a draft whose plan reads a
    // pixel — a colour-limited stroke's seed — is planned here, so the read is parked once, off
    // the owner, before the draft is accepted, and every later preview of it finds the pixel in
    // the session's memo: a preview never parks a read. So is a draft over a stack holding a
    // spatial layer, whose plan refusals are then this tick's. Any other draft keeps the
    // field-only set path; neither check compiles or reads a pixel.
    let planned = if complete {
        service
            .draft_has_spatial_inputs(&next.asset_id)
            .and_then(
                |spatial| match spatial || service.draft_reads_pixels(&next) {
                    true => service.draft_recipe(&next.asset_id, &next).map(drop),
                    false => Ok(()),
                },
            )
            .and_then(|()| service.draft_profile_ready(&next))
    } else {
        Ok(())
    };
    // A call that parks a read is discarded whatever it answers, even when a planner swallowed the
    // deferral, and runs again from its request, which therefore gets its fields back.
    let deferred = service.pixel_reads.borrow().deferred.is_some();
    if planned.is_err() || deferred {
        let mut next = next;
        let unused = posted
            .iter()
            .filter_map(|name| next.fields.remove_entry(name))
            .collect();
        return (planned.map(|()| Value::Null), Some(unused));
    }
    session.draft = Some(next);
    session.touch();
    (draft_value(service, session), None)
}

/// Every check `draft.set` makes before it merges anything, so a rejected request leaves the draft
/// as it was: whether the merged request will hold every required field.
pub(super) fn checked_set(
    service: &EditorService,
    session: &ClientSession,
    draft_id: &DraftId,
    fields: &Map<String, Value>,
) -> Result<bool, Error> {
    let draft = session.held_draft(draft_id)?;
    // Validate every field before merging any, so a rejected request leaves the draft as it was.
    let action = draft_action(service, &draft.action)?;
    draft.checked_fields(&action.descriptor().parameters, fields)?;
    // So is a field its commit would refuse on this photo's target: Basic's Temperature on a RAW
    // photo's global target, whose one path is the source development's.
    let mask = draft
        .target
        .get(crate::MASK_FIELD)
        .map(|mask| MaskId::parse(mask.as_str()))
        .transpose()?;
    service.check_draft(&draft.asset_id, &draft.action, mask.as_ref(), fields)?;
    // The merged request is the drafted fields, these, and the target's over them
    // ([`crate::Draft::request`]), read here without building it.
    Ok(action.descriptor().parameters.iter().all(|field| {
        !field.required
            || fields.contains_key(&field.name)
            || draft.fields.contains_key(&field.name)
            || draft.target.contains_key(&field.name)
    }))
}

fn draft_read(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: DraftParams,
) -> Result<Value, Error> {
    session.held_draft(&p.draft_id)?;
    draft_value(service, session)
}

fn draft_cancel(
    _: &mut EditorService,
    session: &mut ClientSession,
    p: DraftParams,
) -> Result<Value, Error> {
    session.held_draft(&p.draft_id)?;
    session.pixel_memo.clear();
    session.draft = None;
    session.touch();
    Ok(json!({"cancelled": true}))
}

/// The held draft `p` commits, once its conflict state is recomputed: refused when the asset moved
/// under it or when the commit's expected revision is not the draft's base revision. Every
/// `draft.commit` makes these checks first, a candidate draft's included
/// (`owner::candidate_draft`), so their refusals are one.
pub(super) fn committable<'s>(
    service: &EditorService,
    session: &'s mut ClientSession,
    p: &DraftCommit,
) -> Result<&'s crate::Draft, Error> {
    refresh_conflict(service, session)?;
    let draft = session.held_draft(&p.draft_id)?;
    if draft.conflicted {
        return Err(Error::conflict(
            "the asset changed under this draft; discard it or reapply it",
        ));
    }
    if p.mutation.expected_revision != draft.base_revision {
        return Err(Error::conflict(format!(
            "stale revision {}; this draft is based on revision {}",
            p.mutation.expected_revision, draft.base_revision
        )));
    }
    Ok(draft)
}

fn draft_commit(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: DraftCommit,
) -> Result<Mutated, Error> {
    let draft = committable(service, session, &p)?;
    let asset_id = draft.asset_id.clone();
    let action = draft.action.clone();
    // The drafted fields with the target's over them: exactly the request an independent client
    // would send for the same edit — a module action's host `mask` field, a mask command's declared
    // identities — committed through the one action path the draft's preview planned through. A
    // failed commit keeps the draft, so the client can correct it and try again; a no-op ends it
    // exactly like an applied one, because the gesture is over either way.
    let request = draft.request();
    let result = service.run_action(&asset_id, p.mutation, &action, Value::Object(request))?;
    session.pixel_memo.clear();
    session.draft = None;
    session.touch();
    Mutated::asset(&result.mutation, &result)
}

fn draft_reapply(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: DraftParams,
) -> Result<Value, Error> {
    let draft = session.held_draft(&p.draft_id)?;
    // Only the fields this client set survive, revalidated against the action they belong to;
    // whatever another client changed meanwhile stays in the layer the commit merges over.
    let action = draft_action(service, &draft.action)?;
    draft.checked_fields(&action.descriptor().parameters, &draft.fields)?;
    let revision = service.revision(&draft.asset_id)?;
    let mut next = session
        .draft
        .as_ref()
        .expect("the draft was just found")
        .clone();
    next.base_revision = revision;
    next.conflicted = false;
    service.draft_recipe(&next.asset_id, &next)?;
    session.pixel_memo.clear();
    session.draft = Some(next);
    session.touch();
    value(session.draft.as_ref().expect("the draft is still open"))
}

/// The open draft with its conflict state recomputed.
pub(super) fn draft_value(
    service: &EditorService,
    session: &mut ClientSession,
) -> Result<Value, Error> {
    refresh_conflict(service, session)?;
    value(session.draft.as_ref().expect("the draft is still open"))
}

/// Where a view point lands in the content stage. Read-only: the session's selection decides which
/// entry answers when the caller names none, and nothing is committed or touched.
fn render_locate(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: RenderLocate,
) -> Result<Value, Error> {
    let framing = session_framing(session, &p.asset_id, p.entry_id.as_ref());
    let entry_id = selected_entry(service, session, &p.asset_id, p.entry_id)?;
    value(service.locate_selected(
        &p.asset_id,
        AnalysisSelection::framed(&entry_id, framing.as_ref()),
        p.x,
        p.y,
    )?)
}

/// The identity-stamped geometry tail of one entry or draft. Read-only in every sense: it resolves the
/// entry exactly as `render.locate` does, compiles the stack, composes the tail and touches nothing —
/// no history entry, no event, no session state. A gesture asks once and maps pointer positions
/// itself through the core evaluator.
fn render_transform(
    service: &mut EditorService,
    session: &mut ClientSession,
    p: RenderTransform,
) -> Result<Value, Error> {
    if let Some(draft_id) = &p.draft_id {
        if p.entry_id.is_some() {
            return Err(Error::validation(
                "render.transform accepts an entry or a draft, not both",
            ));
        }
        let draft = session.held_draft(draft_id)?;
        if draft.asset_id != p.asset_id {
            return Err(Error::validation("draft belongs to another asset"));
        }
        if draft.base_revision != service.revision(&p.asset_id)? {
            return Err(Error::conflict(
                "the asset changed under this draft; discard it or reapply it",
            ));
        }
        return value(service.transform_selected(&p.asset_id, AnalysisSelection::Draft(draft))?);
    }
    let framing = session_framing(session, &p.asset_id, p.entry_id.as_ref());
    let entry_id = selected_entry(service, session, &p.asset_id, p.entry_id)?;
    value(service.transform_selected(
        &p.asset_id,
        AnalysisSelection::framed(&entry_id, framing.as_ref()),
    )?)
}

/// The entry a read-only question about `asset_id` is answered against: the one the caller named,
/// or the session's selection of that asset — its current entry when the session previews none of
/// its history, whatever it previews of another asset. Every method that reads "the entry the
/// client is looking at" resolves it here, so a client previewing a historical entry asks about the
/// stack it is looking at.
fn selected_entry(
    service: &EditorService,
    session: &ClientSession,
    asset_id: &AssetId,
    named: Option<EntryId>,
) -> Result<EntryId, Error> {
    match named.or_else(|| session.preview.selected_entry(asset_id).cloned()) {
        Some(entry_id) => Ok(entry_id),
        None => service.current_entry_id(asset_id),
    }
}

/// The geometry that frames the session's selection of `asset_id` when the caller names no entry: a
/// client comparing a framed selection asks about the stack it is looking at. A named entry answers
/// for its own stack.
fn session_framing(
    session: &ClientSession,
    asset_id: &AssetId,
    named: Option<&EntryId>,
) -> Option<EntryId> {
    match named {
        Some(_) => None,
        None => session.preview.geometry_from(asset_id).cloned(),
    }
}

/// Refuse an edit to `asset_id` while this session previews one of its historical entries. A
/// selection of another asset never pauses this one.
pub(super) fn require_current(session: &ClientSession, asset_id: &AssetId) -> Result<(), Error> {
    if session.preview.can_edit(asset_id) {
        Ok(())
    } else {
        Err(Error::conflict(
            "return to current or restore the selected history entry before editing",
        ))
    }
}

pub(super) fn value(value: impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|error| Error::internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ApiResponse;
    use crate::{
        ActionInput, ActionPlan, Availability, Control, EFFECT_FORMAT, EffectDescriptor,
        EffectStage, ExactGeometry, ModuleDescriptor, ParameterDescriptor, Processing,
        StageContext, ToolModule,
        editor::mutation_json,
        modules::{PATCH_ACTION, PATCH_MODULE, PatchModule},
    };
    use luxforge_test_macros::slow;
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg")
    }

    /// Answer one service method against a service and a session the test holds, exactly as the
    /// owner calls it. The owner's own methods are exercised through an `OwnerHandle` in its tests.
    fn call(
        service: &mut EditorService,
        session: &mut ClientSession,
        method: &str,
        params: Value,
    ) -> ApiResponse {
        let result = match find(service, method) {
            Some(resolved) => {
                assert!(
                    matches!(resolved.route(), Route::Service),
                    "{method} is the owner's"
                );
                resolved.serve(service, session, &params)
            }
            None => Err(Error::protocol(format!("unknown method {method}"))),
        };
        match result {
            Ok(result) => ApiResponse::value(method.into(), 0, result),
            Err(error) => ApiResponse::failure(method.into(), 0, error),
        }
    }

    fn ok(
        service: &mut EditorService,
        session: &mut ClientSession,
        method: &str,
        params: Value,
    ) -> Value {
        let response = call(service, session, method, params);
        assert!(response.error.is_none(), "{method}: {:?}", response.error);
        response.result.expect("a result")
    }

    /// A mutating handler reports a change only when it made one: an asset's no-op and a retry its
    /// catalog log answered changed nothing, an applied or navigated change names the revision it
    /// left, and a change without a revision changed something unless it was a no-op. The owner
    /// announces from this alone; nothing reads the answer's `outcome`, `deduplicated` or
    /// `revision` back.
    #[test]
    fn a_mutating_handler_reports_what_it_changed_and_at_which_revision() {
        let result = |outcome, deduplicated| MutationResult {
            outcome,
            revision: 7,
            current_entry_id: EntryId::new(),
            created_entry_id: None,
            deduplicated,
            collapsed_entry_id: None,
        };
        for (outcome, deduplicated, changed) in [
            (
                MutationOutcome::Applied,
                false,
                Changed::Something { revision: Some(7) },
            ),
            (
                MutationOutcome::Navigated,
                false,
                Changed::Something { revision: Some(7) },
            ),
            (MutationOutcome::NoOp, false, Changed::Nothing),
            (MutationOutcome::Applied, true, Changed::Nothing),
            (MutationOutcome::NoOp, true, Changed::Nothing),
        ] {
            let result = result(outcome, deduplicated);
            let mutated = Mutated::asset(&result, &result).unwrap();
            assert_eq!(mutated.changed, changed, "{outcome:?} {deduplicated}");
            assert_eq!(
                mutated.value,
                value(&result).unwrap(),
                "the answer is unchanged"
            );
        }
        for (outcome, changed) in [
            (
                MutationOutcome::Applied,
                Changed::Something { revision: None },
            ),
            (MutationOutcome::NoOp, Changed::Nothing),
        ] {
            let mutated = Mutated::unrevised(outcome, json!({"outcome": outcome})).unwrap();
            assert_eq!(mutated.changed, changed, "{outcome:?}");
        }
    }

    /// Answer one mutating service method as [`ok`] does, with what its handler reported changing.
    fn mutated(
        service: &mut EditorService,
        session: &mut ClientSession,
        method: &str,
        params: Value,
    ) -> (Value, Changed) {
        let resolved = find(service, method).expect("a method");
        let (planned, changed) = resolved
            .plan(service, session, &params)
            .unwrap_or_else(|error| panic!("{method}: {error:?}"));
        (planned.answer().expect("an answer"), changed)
    }

    /// `schema.list` checked for what holds of every method rather than what any one publishes:
    /// each name is listed once, every listed method dispatches through the one table as the kind
    /// of method it is, and a method mutates exactly when it names an envelope the schema describes.
    /// What the built-in modules and the host publish, name by name and field by field, is the
    /// committed descriptor snapshot's (`tests/modules/descriptors.rs`).
    #[test]
    fn host_and_generated_methods_are_unique_complete_and_match_the_schema() {
        let catalog =
            std::env::temp_dir().join(format!("luxforge-methods-{}.sqlite", std::process::id()));
        let mut service =
            EditorService::open_with(&catalog, Arc::new(ModuleRegistry::developer())).unwrap();
        let mut session = ClientSession::default();
        let names: HashSet<&str> = METHODS.iter().map(|spec| spec.name).collect();
        assert_eq!(names.len(), METHODS.len(), "duplicate method names");
        // Every action and query the modules and the host declare, as (method, identity), resolved
        // through the registry's one lookup.
        let registry = Arc::clone(service.registry());
        let (mut actions, mut queries) = (Vec::new(), Vec::new());
        for descriptor in registry
            .descriptors()
            .into_iter()
            .chain(registry.host_descriptors())
        {
            actions.extend(descriptor.actions.iter().map(|action| {
                let method = registry.resolve_action(&action.id).unwrap().method();
                (method, action.id.clone())
            }));
            queries.extend(descriptor.queries.iter().map(|query| {
                let method = registry.resolve_query(&query.id).unwrap().method();
                (method, query.id.clone())
            }));
        }
        // Every task a module declares: the developer candidate producer's, here.
        let tasks: Vec<String> = registry
            .descriptors()
            .into_iter()
            .flat_map(|descriptor| descriptor.tasks.iter())
            .map(|task| format!("task.{}", task.id))
            .collect();
        assert!(!tasks.is_empty());
        let schema = schemas(&registry);
        let listed = schema["methods"].as_object().unwrap();
        for task in &tasks {
            assert_eq!(listed[task]["mutation"], json!("request"), "{task}");
        }
        // The map holds each name once, so a generated name that collided with another would
        // shorten it.
        assert_eq!(
            listed.len(),
            METHODS.len() + actions.len() + queries.len() + tasks.len(),
            "every host, action and query method is listed under a name of its own"
        );
        assert_eq!(
            schema["modules"].as_array().unwrap().len(),
            registry.descriptors().len()
        );
        assert_eq!(
            schema["host"].as_array().unwrap().len(),
            registry.host_descriptors().len()
        );
        for (method, id) in &actions {
            assert!(
                matches!(find(&service, method), Some(Method::Action(found)) if &found == id),
                "{method} does not dispatch as the action {id}"
            );
            assert_eq!(
                listed[method]["mutation"],
                json!("revision"),
                "{method}: every generated action commits a revisioned change"
            );
            // An action is reached only through its own namespace: a host action not as a module's
            // `edit.*`, and a module's not by its bare identity.
            for alias in [id.clone(), format!("edit.{id}")] {
                if &alias != method {
                    assert!(find(&service, &alias).is_none(), "{alias} reaches {id}");
                }
            }
        }
        for (method, id) in &queries {
            assert!(
                matches!(find(&service, method), Some(Method::Query(found)) if &found == id),
                "{method} does not dispatch as the query {id}"
            );
            assert_eq!(listed[method]["mutates"], json!(false), "{method}");
        }
        assert!(find(&service, "edit.missing").is_none());
        // Each host method's schema is generated from the struct its handler parses, so the lists
        // are the parser's own; the owner's generated test sends every method its declared fields
        // and a value of each declared kind in and out of range. Every field is typed with the
        // module vocabulary, as a sound declaration, and listed required or optional exactly as it
        // is declared.
        for spec in METHODS {
            let schema = &listed[spec.name];
            let parameters = (spec.params.parameters)();
            assert_eq!(
                schema["parameters"],
                json!(parameters),
                "{} lists its typed parameters",
                spec.name
            );
            let mut names = HashSet::new();
            for parameter in parameters {
                crate::modules::check_declaration(parameter)
                    .unwrap_or_else(|error| panic!("{}: {error:?}", spec.name));
                assert!(names.insert(parameter.name.as_str()), "{}", spec.name);
            }
            let envelope = spec.params.envelope.name().map(|_| "mutation");
            let required: Vec<&str> = envelope
                .into_iter()
                .chain(
                    parameters
                        .iter()
                        .filter(|parameter| parameter.required)
                        .map(|parameter| parameter.name.as_str()),
                )
                .collect();
            assert_eq!(schema["required"], json!(required), "{}", spec.name);
            let optional: Vec<&str> = parameters
                .iter()
                .filter(|parameter| !parameter.required)
                .map(|parameter| parameter.name.as_str())
                .collect();
            let mut listed_optional: Vec<&str> = schema["optional"]
                .as_object()
                .expect("the optional fields")
                .keys()
                .map(String::as_str)
                .collect();
            listed_optional.sort_unstable();
            let mut optional = optional;
            optional.sort_unstable();
            assert_eq!(listed_optional, optional, "{}", spec.name);
            assert_eq!(
                schema.get("mutation").cloned(),
                spec.params.envelope.name().map(|name| json!(name)),
                "{}",
                spec.name
            );
            assert_eq!(
                envelope.is_some(),
                Method::Host(spec).mutates(),
                "{} carries its envelope as the required mutation field",
                spec.name
            );
        }
        // The envelopes the schema describes are the fields their structs parse.
        let keys = |value: &Value| -> Vec<String> {
            let mut keys: Vec<String> = match value {
                Value::Object(object) => object.keys().cloned().collect(),
                Value::Array(fields) => fields
                    .iter()
                    .map(|field| field.as_str().expect("a field name").to_owned())
                    .collect(),
                other => panic!("not an envelope: {other}"),
            };
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&schema["mutation"]["revision"]),
            keys(&mutation_json(0, "revision"))
        );
        assert_eq!(
            keys(&schema["mutation"]["request"]),
            keys(
                &serde_json::to_value(crate::MutationRequest {
                    request_id: "request".into(),
                    actor: "test".into(),
                })
                .unwrap()
            )
        );
        // Every method the two declared lists name is a host method.
        for name in SESSION_SCOPED
            .iter()
            .chain(HOST_REVISIONS.iter().map(|(name, _)| name))
        {
            assert!(
                METHODS.iter().any(|spec| spec.name == *name),
                "{name} is not a host method"
            );
        }
        for (name, method) in listed {
            let resolved = find(&service, name).expect("every listed method resolves");
            // A method mutates exactly when it names an envelope, and the schema describes it.
            let envelope = method.get("mutation");
            assert_eq!(method["mutates"], json!(envelope.is_some()), "{name}");
            assert_eq!(method["mutates"], json!(resolved.mutates()), "{name}");
            if let Some(envelope) = envelope {
                assert!(
                    schema["mutation"][envelope.as_str().expect("an envelope name")].is_array(),
                    "{name}: its envelope {envelope} is described"
                );
            }
            // Whose revision a revision envelope carries is published, and only for that envelope.
            assert_eq!(
                method.get("revision_of").is_some(),
                envelope == Some(&json!("revision")),
                "{name}: revision_of names whose revision its revision envelope carries"
            );
            assert_eq!(
                method.get("revision_of").cloned(),
                resolved.revision_of().map(|of| json!(of)),
                "{name}"
            );
            assert_eq!(
                method.get("session_scoped").cloned(),
                resolved.session_scoped().then_some(json!(true)),
                "{name}"
            );
            assert_eq!(
                resolved.retries() != Retries::None,
                resolved.mutates(),
                "{name}: every mutating method, and only one, declares who answers its retry"
            );
            // Only a mutating handler can report a change, and only a method with an envelope has
            // one.
            if let Method::Host(host) = &resolved {
                match host.handler {
                    Handler::Service(_) | Handler::Planned(_) => {
                        assert!(!resolved.mutates(), "{name}: a read reports no change");
                    }
                    Handler::Mutating(_) => {
                        assert!(resolved.mutates(), "{name}: a change carries an envelope");
                    }
                    Handler::Owner(_) => {}
                }
            }
            if matches!(resolved.route(), Route::Service) {
                let response = call(&mut service, &mut session, name, json!({}));
                if let Some(error) = &response.error {
                    assert_ne!(error.code, "internal", "{name}: {}", error.message);
                }
            }
            assert!(
                !method["notes"].as_str().unwrap().is_empty(),
                "{name} has notes"
            );
        }
        assert!(
            !schema["coordinate_space"]
                .as_str()
                .expect("the coordinate note")
                .is_empty()
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// `resources.read` is a host method in the table: listed after `session.state` with notes
    /// that state its units and how a rate is derived, answered by its own handler with the
    /// documented objects, refusing parameters it does not take, and never the cause of an event.
    #[test]
    fn resources_read_is_listed_and_answers_through_the_method_table() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-resources-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();
        let names: Vec<&str> = METHODS.iter().map(|spec| spec.name).collect();
        let index = names
            .iter()
            .position(|name| *name == "resources.read")
            .expect("resources.read is a host method");
        assert_eq!(names[index - 1], "session.state");
        let schema = ok(&mut service, &mut session, "schema.list", json!({}));
        let listed = &schema["methods"]["resources.read"];
        assert_eq!(listed["mutates"], json!(false));
        assert_eq!(listed["required"], json!([]));
        assert_eq!(listed["optional"], json!({}));
        let notes = listed["notes"].as_str().expect("notes");
        for phrase in [
            "times are nanoseconds and sizes bytes",
            "100 × Δcpu.time_ns / Δmonotonic_ns",
            "unavailable maps its key to the reason",
            "needs no asset, emits no event and changes nothing",
        ] {
            assert!(notes.contains(phrase), "the notes say {phrase:?}");
        }
        let method = find(&service, "resources.read").expect("found");
        assert!(
            matches!(method.route(), Route::Service),
            "its service handler answers it"
        );
        for params in [json!({}), Value::Null] {
            let read = ok(&mut service, &mut session, "resources.read", params);
            let mut keys: Vec<&str> = read
                .as_object()
                .expect("an object")
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(keys, ["budgets", "cpu", "gpu", "memory", "monotonic_ns"]);
            assert!(read["cpu"]["logical_cpus"].is_u64());
            assert!(read["memory"]["kind"].is_string());
            assert!(read["budgets"]["colour_scratch"]["target_bytes"].is_u64());
            assert!(read["budgets"]["spatial"]["target_bytes"].is_u64());
            assert_eq!(
                method
                    .plan(&mut service, &mut session, &Value::Null)
                    .map(|(_, changed)| changed)
                    .expect("read"),
                Changed::Nothing,
                "the owner records no event for a read"
            );
        }
        for (params, message) in [
            (json!({"interval": 1}), "unknown field `interval`"),
            (json!([]), "params must be a JSON object"),
        ] {
            let error = call(&mut service, &mut session, "resources.read", params)
                .error
                .expect("refused");
            assert_eq!(error.code, "validation");
            assert!(error.message.contains(message), "{}", error.message);
        }
        assert_eq!(
            session,
            ClientSession::default(),
            "the session is untouched"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// A declared task generates exactly one `task.<id>` method, listed by `schema.list` and
    /// resolved by the same lookup dispatch uses, and it is the catalog owner's to answer.
    #[test]
    fn a_declared_task_generates_one_owner_answered_method_that_discovery_and_dispatch_share() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-tasks-{}.sqlite",
            std::process::id()
        ));
        let mut registry = ModuleRegistry::builtin();
        registry
            .register(Arc::new(crate::CapabilitiesProofModule::new(
                "http://127.0.0.1:9",
            )))
            .unwrap();
        let mut service = EditorService::open_with(&catalog, Arc::new(registry)).unwrap();
        let mut session = ClientSession::default();
        let registry = service.registry().clone();
        let descriptors = registry.descriptors();
        let count = |kind: fn(&ModuleDescriptor) -> usize| -> usize {
            descriptors.iter().map(|descriptor| kind(descriptor)).sum()
        };
        let tasks: Vec<String> = descriptors
            .iter()
            .flat_map(|descriptor| descriptor.tasks.iter())
            .map(|task| task_method(&task.id))
            .collect();
        assert_eq!(
            tasks,
            [
                "task.clean-noise-fast",
                "task.clean-noise-best",
                "task.find-depth",
                "task.fill-generative",
                "task.analyse",
                "task.select-object",
                "task.generate-proof-tint"
            ]
        );
        let schema = schemas(&registry);
        let listed = schema["methods"].as_object().unwrap();
        assert_eq!(
            listed.len(),
            METHODS.iter().filter(|spec| spec.served(&registry)).count()
                + crate::mask::commands::descriptor().actions.len()
                + crate::mask::commands::descriptor().queries.len()
                + count(|descriptor| descriptor.actions.len())
                + count(|descriptor| descriptor.queries.len())
                + tasks.len()
        );
        for name in listed.keys() {
            let method = find(&service, name).expect("every listed method resolves");
            assert_eq!(
                name.starts_with(TASK_PREFIX),
                matches!(method, Method::Task(_)),
                "{name}"
            );
        }
        let proof = "task.generate-proof-tint";
        let method = find(&service, proof).unwrap();
        // The method carries the task's identity, which the owner hands the capability host.
        assert!(matches!(method.route(), Route::Task("generate-proof-tint")));
        assert!(method.mutates(), "the request queues a job");
        assert!(method.envelope() == Envelope::Request);
        assert_eq!(listed[proof]["mutates"], json!(true));
        assert_eq!(listed[proof]["mutation"], json!("request"));
        assert_eq!(listed[proof]["required"][0], json!("mutation"));
        // The service never answers it: the catalog owner holds the capability host.
        let refused = method
            .serve(&mut service, &mut session, &json!({}))
            .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Internal);
        assert_eq!(
            listed[proof]["parameters"],
            json!([]),
            "its declared parameters"
        );
        assert!(find(&service, "task.missing").is_none());
        assert!(find(&service, "generate-proof-tint").is_none());
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn render_locate_answers_a_view_point_in_the_content_stage() {
        let catalog =
            std::env::temp_dir().join(format!("luxforge-locate-{}.sqlite", std::process::id()));
        let mut service = EditorService::open(&catalog).unwrap();
        let asset = service
            .import(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg"),
            )
            .unwrap()
            .asset
            .id;
        let mut session = ClientSession::default();
        let original = service.state(&asset).unwrap().current_entry.id;

        // Discovery lists the method with its parameters before anyone calls it.
        let schema = call(&mut service, &mut session, "schema.list", json!({}))
            .result
            .expect("the schema");
        let listed = &schema["methods"]["render.locate"];
        assert_eq!(listed["mutates"], json!(false));
        assert_eq!(listed["required"], json!(["asset_id", "x", "y"]));
        assert!(
            listed["optional"]["entry_id"]
                .as_str()
                .expect("the optional entry")
                .contains("default"),
            "{listed}"
        );
        assert!(!listed["notes"].as_str().unwrap().is_empty());

        // A quarter turn puts the content stage's top-right corner in the output's top-left.
        let turned = call(
            &mut service,
            &mut session,
            "edit.transform",
            json!({
                "asset_id": asset,
                "mutation": {"expected_revision": 0, "request_id": "turn", "actor": "test"},
                "transform": "rotate-right",
            }),
        );
        assert!(turned.error.is_none(), "{:?}", turned.error);
        let revision = session.revision;
        let located = call(
            &mut service,
            &mut session,
            "render.locate",
            json!({"asset_id": asset, "x": 0, "y": 0}),
        )
        .result
        .expect("a located point");
        assert_eq!(
            located,
            json!({"content_x": 0, "content_y": 319, "width": 480, "height": 320})
        );
        assert_eq!(
            session.revision, revision,
            "locating changes no session state"
        );

        // A historical entry is located in its own stack: this point is outside the current one.
        let historical = call(
            &mut service,
            &mut session,
            "render.locate",
            json!({"asset_id": asset, "entry_id": original, "x": 479, "y": 0}),
        )
        .result
        .expect("a located point in the original entry");
        assert_eq!(
            historical,
            json!({"content_x": 479, "content_y": 0, "width": 480, "height": 320})
        );

        // A point outside the selected entry's output stage is refused, and names that stage.
        let error = call(
            &mut service,
            &mut session,
            "render.locate",
            json!({"asset_id": asset, "x": 320, "y": 0}),
        )
        .error
        .expect("a point outside the rendered image");
        assert_eq!(error.code, "validation");
        assert!(error.message.contains("320x480"), "{}", error.message);

        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// The same geometry `render.locate` walks a point through, as one map, because a gesture
    /// cannot ask per pointer move.
    #[test]
    fn render_transform_reports_entry_identity_and_mapping_hash() {
        let catalog =
            std::env::temp_dir().join(format!("luxforge-transform-{}.sqlite", std::process::id()));
        let mut service = EditorService::open(&catalog).unwrap();
        let asset = service
            .import(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg"),
            )
            .unwrap()
            .asset
            .id;
        let mut session = ClientSession::default();
        let original = service.state(&asset).unwrap().current_entry.id;

        // Discovery lists the method beside its neighbours before anyone calls it.
        let schema = call(&mut service, &mut session, "schema.list", json!({}))
            .result
            .expect("the schema");
        let listed = &schema["methods"]["render.transform"];
        assert_eq!(listed["mutates"], json!(false));
        assert_eq!(listed["required"], json!(["asset_id"]));
        assert!(
            listed["optional"]["entry_id"]
                .as_str()
                .expect("the optional entry")
                .contains("default"),
            "{listed}"
        );
        assert!(!listed["notes"].as_str().unwrap().is_empty());

        let turned = call(
            &mut service,
            &mut session,
            "edit.transform",
            json!({
                "asset_id": asset,
                "mutation": {"expected_revision": 0, "request_id": "turn", "actor": "test"},
                "transform": "rotate-right",
            }),
        );
        assert!(turned.error.is_none(), "{:?}", turned.error);
        let revision = session.revision;

        // A quarter turn right lays the content stage's y axis along the output's x axis, reversed:
        // content (0.5, 0.5), the first pixel's center, lands at output (319.5, 0.5).
        let mapped = call(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id": asset}),
        )
        .result
        .expect("the geometry tail as a matrix");
        assert_eq!(
            json!({"content": mapped["content"], "output": mapped["output"], "mapping": mapped["mapping"]}),
            json!({
                "content": {"width": 480, "height": 320},
                "output": {"width": 320, "height": 480},
                "mapping": {"kind": "affine", "forward": [0.0, -1.0, 320.0, 1.0, 0.0, 0.0],
                "inverse": [0.0, 1.0, 0.0, -1.0, 0.0, 320.0]},
            })
        );
        assert_eq!(
            session.revision, revision,
            "reading the transform changes no session state"
        );
        let current = service.state(&asset).unwrap().current_entry;
        assert_eq!(mapped["entry_id"], json!(current.id));
        assert_eq!(mapped["snapshot_id"], json!(current.snapshot.id));
        assert_eq!(
            mapped["source_fingerprint"],
            json!(service.state(&asset).unwrap().asset.fingerprint)
        );
        assert_eq!(mapped["mapping_sha256"].as_str().unwrap().len(), 64);
        assert!(mapped.get("draft").is_none());

        // A named entry answers for its own stack, which here is the untransformed original.
        let untouched = call(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id": asset, "entry_id": original}),
        )
        .result
        .expect("the original entry's matrix");
        assert_eq!(
            json!({"content": untouched["content"], "output": untouched["output"], "mapping": untouched["mapping"]}),
            json!({
                "content": {"width": 480, "height": 320},
                "output": {"width": 480, "height": 320},
                "mapping": {"kind": "affine", "forward": [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                "inverse": [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]},
            })
        );

        // An entry that is not this asset's fails structurally, exactly as the neighbours do.
        let error = call(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id": asset, "entry_id": "entry-absent"}),
        )
        .error
        .expect("an unknown entry");
        assert_eq!(error.code, "validation");

        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    #[slow]
    fn nonlinear_api_locate_agrees_with_the_stamped_map_in_all_orientations() {
        for mirror in [false, true] {
            for turns in 0..4 {
                let catalog = luxforge_testbase::paths::temp_catalog("nonlinear-api-locate");
                let mut service = EditorService::open(&catalog).unwrap();
                let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../fixtures/geometry/z6-24-70-35mm-grid.jpg");
                let asset = service.import(&source).unwrap().asset.id;
                let mut session = ClientSession::default();
                let mut revision = 0;
                let transforms = if mirror {
                    vec!["mirror-horizontal"]
                } else {
                    vec![]
                };
                for transform in transforms
                    .into_iter()
                    .chain(std::iter::repeat_n("rotate-right", turns))
                {
                    ok(
                        &mut service,
                        &mut session,
                        "edit.transform",
                        json!({
                            "asset_id":asset,"mutation":mutation_json(revision,&format!("orient-{revision}")),"transform":transform
                        }),
                    );
                    revision += 1;
                }
                let entry = service.state(&asset).unwrap().current_entry.id;
                let rows = luxforge_testbase::wait_for("the lens index", || {
                    match service.run_query(
                        &asset,
                        &entry,
                        "lens-profiles",
                        json!({"assume-uncorrected":true}),
                    ) {
                        Ok(rows) => Some(rows),
                        Err(error) if error.kind == crate::ErrorKind::NotReady => None,
                        Err(error) => panic!("{error}"),
                    }
                });
                let suggestion = &rows["status"]["suggestion"];
                assert_eq!(suggestion["eligible"], true, "{rows}");
                let key = suggestion["key"].clone();
                ok(
                    &mut service,
                    &mut session,
                    "edit.select-lens-profile",
                    json!({
                        "asset_id":asset,"mutation":mutation_json(revision,"lens"),
                        "profile":key,"assume-uncorrected":true
                    }),
                );
                revision += 1;
                ok(
                    &mut service,
                    &mut session,
                    "edit.set-perspective",
                    json!({
                        "asset_id":asset,"mutation":mutation_json(revision,"perspective"),"horizontal":40,"vertical":-25
                    }),
                );
                let state = service.state(&asset).unwrap();
                let core = service
                    .transform_entry(&asset, &state.current_entry.id)
                    .unwrap();
                let api: crate::MappingDescriptor = serde_json::from_value(ok(
                    &mut service,
                    &mut session,
                    "render.transform",
                    json!({"asset_id":asset}),
                ))
                .unwrap();
                assert_eq!(api.mapping_sha256, core.mapping_sha256);
                for (x, y) in [(11.125, 17.75), (120.25, 200.5)] {
                    let a = core.to_content(x, y).unwrap();
                    let b = api.to_content(x, y).unwrap();
                    assert!((a.0 - b.0).abs() <= 1e-9 && (a.1 - b.1).abs() <= 1e-9);
                }
                for (x, y) in [
                    (0, 0),
                    (api.output.width / 2, api.output.height / 2),
                    (api.output.width - 1, api.output.height - 1),
                ] {
                    let expected = api
                        .to_content(f64::from(x) + 0.5, f64::from(y) + 0.5)
                        .unwrap();
                    let located = ok(
                        &mut service,
                        &mut session,
                        "render.locate",
                        json!({"asset_id":asset,"x":x,"y":y}),
                    );
                    assert_eq!(located["content_x"], json!(expected.0.floor() as u32));
                    assert_eq!(located["content_y"], json!(expected.1.floor() as u32));
                }
                assert_eq!(
                    service.state(&asset).unwrap().current_entry,
                    state.current_entry
                );
                drop(service);
                std::fs::remove_file(catalog).unwrap();
            }
        }
    }

    #[test]
    fn render_transform_describes_warp_chain_and_draft_identity() {
        let (mut service, catalog, asset) = patched("warp-map");
        let mut session = ClientSession::default();
        ok(
            &mut service,
            &mut session,
            "edit.set-perspective",
            json!({
                "asset_id":asset,"mutation":mutation_json(0,"perspective"),"horizontal":35,"vertical":-25
            }),
        );
        let committed = ok(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id":asset}),
        );
        assert_eq!(committed["mapping"]["kind"], "warp");
        assert_eq!(committed["mapping"]["steps"].as_array().unwrap().len(), 1);
        assert_eq!(committed["mapping"]["steps"][0]["kind"], "projective");
        assert_eq!(committed["mapping"]["domain"], committed["output"]);
        assert!(committed["mapping"]["cover"]["combined"].as_f64().unwrap() > 1.0);
        let diagnostics = described(&mut service, &mut session, &asset);
        assert_eq!(
            diagnostics["geometry"]["mapping_sha256"],
            committed["mapping_sha256"]
        );
        assert_eq!(
            diagnostics["geometry"]["cover"],
            committed["mapping"]["cover"]
        );
        let before_history = service
            .history(&serde_json::from_value(asset.clone()).unwrap(), None, 10)
            .unwrap();
        let begun = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id":asset,"action":"set-perspective"}),
        );
        let draft_id = begun["draft_id"].clone();
        ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id":draft_id,"fields":{"horizontal":45}}),
        );
        let drafted = ok(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id":asset,"draft_id":draft_id}),
        );
        assert_eq!(
            drafted["draft"],
            json!({"draft_id":draft_id,"draft_revision":1})
        );
        assert_eq!(drafted["entry_id"], committed["entry_id"]);
        assert_eq!(
            drafted["source_fingerprint"],
            committed["source_fingerprint"]
        );
        assert_ne!(drafted["mapping_sha256"], committed["mapping_sha256"]);
        assert_eq!(
            service
                .history(&serde_json::from_value(asset.clone()).unwrap(), None, 10)
                .unwrap(),
            before_history
        );
        let mut stranger = ClientSession::default();
        let denied = call(
            &mut service,
            &mut stranger,
            "render.transform",
            json!({"asset_id":asset,"draft_id":draft_id}),
        );
        assert!(denied.error.is_some(), "a draft map belongs to its session");
        let conflicting = call(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id":asset,"draft_id":draft_id,"entry_id":committed["entry_id"]}),
        );
        assert_eq!(conflicting.error.unwrap().code, "validation");

        // A map request delayed until after another client's geometry commit must not evaluate
        // the retained draft over that newer head. Reapply explicitly chooses its new base.
        ok(
            &mut service,
            &mut stranger,
            "edit.set-perspective",
            json!({"asset_id":asset,"mutation":mutation_json(1,"external-perspective"),"vertical":-15}),
        );
        let kept = session.draft.clone();
        let history = service
            .history(&serde_json::from_value(asset.clone()).unwrap(), None, 10)
            .unwrap();
        let late = call(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id":asset,"draft_id":draft_id}),
        );
        assert_eq!(late.error.unwrap().code, "conflict");
        assert_eq!(session.draft, kept, "the refused read keeps the draft");
        assert_eq!(
            service
                .history(&serde_json::from_value(asset.clone()).unwrap(), None, 10)
                .unwrap(),
            history
        );
        let reapplied = ok(
            &mut service,
            &mut session,
            "draft.reapply",
            json!({"draft_id":draft_id}),
        );
        assert_eq!(reapplied["base_revision"], 2);
        assert_eq!(reapplied["fields"], json!({"horizontal":45}));
        let refreshed = ok(
            &mut service,
            &mut session,
            "render.transform",
            json!({"asset_id":asset,"draft_id":draft_id}),
        );
        assert_eq!(refreshed["draft"], drafted["draft"]);
        assert_ne!(refreshed["entry_id"], drafted["entry_id"]);
        assert_ne!(refreshed["mapping_sha256"], drafted["mapping_sha256"]);
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn comparison_preserves_geometry_history_and_the_previous_selection() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-comparison-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let source_bytes = std::fs::read(fixture()).unwrap();
        let mut service = EditorService::open(&catalog).unwrap();
        let asset = service.import(&fixture()).unwrap().asset.id;
        let mut session = ClientSession::default();
        let original = service.current_entry_id(&asset).unwrap();
        ok(
            &mut service,
            &mut session,
            "edit.crop",
            json!({"asset_id":asset,"mutation":mutation_json(0,"crop"),"x":0.0,"y":0.0,"width":0.5,"height":0.5}),
        );
        let after = service.current_entry_id(&asset).unwrap();
        let schema = ok(&mut service, &mut session, "schema.list", json!({}));
        assert_eq!(schema["methods"]["preview.compare"]["mutates"], false);
        assert!(schema["methods"]["preview.compare"]["optional"]["position"].is_string());
        let history = service.history(&asset, None, 10).unwrap();
        let entered = ok(
            &mut service,
            &mut session,
            "preview.compare",
            json!({"asset_id":asset,"enabled":true}),
        );
        assert_eq!(
            entered["session"]["preview"]["comparison"]["after_entry"],
            json!(after)
        );
        assert_eq!(session.preview.selected_entry(&asset), Some(&original));
        assert_eq!(session.preview.geometry_from(&asset), Some(&after));
        assert!(!session.preview.can_edit(&asset));
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "render.transform",
                json!({"asset_id":asset})
            )["output"],
            json!({"width":240,"height":160})
        );
        let generation = session.preview.generation;
        let before_revision = session.revision;
        for position in [0.0, 0.23, 1.0] {
            ok(
                &mut service,
                &mut session,
                "preview.compare",
                json!({"asset_id":asset,"position":position}),
            );
            assert_eq!(
                session.preview.comparison.as_ref().unwrap().position,
                position
            );
            assert_eq!(
                session.preview.generation, generation,
                "divider motion plans no new image"
            );
        }
        assert!(session.revision > before_revision);
        let valid = session.clone();
        assert_eq!(
            call(
                &mut service,
                &mut session,
                "preview.compare",
                json!({"asset_id":asset,"position":1.01})
            )
            .error
            .unwrap()
            .code,
            "validation"
        );
        assert_eq!(session, valid);
        let mut other = ClientSession::default();
        assert!(other.preview.comparison.is_none() && other.preview.can_edit(&asset));
        assert!(
            call(
                &mut service,
                &mut other,
                "preview.compare",
                json!({"asset_id":asset,"position":0.2})
            )
            .error
            .is_some()
        );
        ok(
            &mut service,
            &mut session,
            "preview.compare",
            json!({"asset_id":asset,"enabled":false}),
        );
        assert_eq!(session.preview.selection(&asset), HistorySelection::Current);
        assert!(session.preview.comparison.is_none());
        // A historical selection, including its independent framing, is restored exactly.
        ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id":asset,"entry_id":original,"keep_geometry":true}),
        );
        let previous = session.preview.selections.clone();
        ok(
            &mut service,
            &mut session,
            "preview.compare",
            json!({"asset_id":asset,"enabled":true}),
        );
        ok(
            &mut service,
            &mut session,
            "preview.compare",
            json!({"asset_id":asset,"enabled":false}),
        );
        assert_eq!(session.preview.selections, previous);
        assert_eq!(service.current_entry_id(&asset).unwrap(), after);
        assert_eq!(service.history(&asset, None, 10).unwrap(), history);
        assert_eq!(std::fs::read(fixture()).unwrap(), source_bytes);
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn comparison_refuses_a_draft_without_changing_it() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-comparison-draft-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let mut service = EditorService::open(&catalog).unwrap();
        let asset = service.import(&fixture()).unwrap().asset.id;
        let mut session = ClientSession::default();
        ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id":asset,"action":"set-basic"}),
        );
        let previous = session.clone();
        let result = call(
            &mut service,
            &mut session,
            "preview.compare",
            json!({"asset_id":asset,"enabled":true}),
        );
        assert!(result.error.is_some());
        assert_eq!(session, previous);
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// `preview.select` with `keep_geometry` frames the Original with the crop of the entry the
    /// session displays, and every question about the selection answers for that framing; without
    /// it the whole Original is selected, and selecting current carries no framing.
    #[test]
    fn preview_select_can_keep_the_displayed_geometry() {
        let catalog =
            std::env::temp_dir().join(format!("luxforge-framed-{}.sqlite", std::process::id()));
        let mut service = EditorService::open(&catalog).unwrap();
        let asset = service.import(&fixture()).unwrap().asset.id;
        let mut session = ClientSession::default();
        let original = service.state(&asset).unwrap().current_entry.id;

        let schema = ok(&mut service, &mut session, "schema.list", json!({}));
        let listed = &schema["methods"]["preview.select"];
        assert_eq!(listed["mutates"], json!(false));
        assert!(
            listed["optional"]["keep_geometry"]
                .as_str()
                .expect("the optional flag")
                .contains("geometry"),
            "{listed}"
        );

        ok(
            &mut service,
            &mut session,
            "edit.crop",
            json!({"asset_id": asset, "mutation": mutation_json(0, "crop"), "x": 0.0, "y": 0.0, "width": 0.5, "height": 0.5}),
        );
        let cropped = service.state(&asset).unwrap().current_entry.id;
        let output = |service: &mut EditorService, session: &mut ClientSession, params: Value| {
            ok(service, session, "render.transform", params)["output"].clone()
        };
        let revision = session.revision;
        let framed = ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id": asset, "entry_id": original, "keep_geometry": true}),
        );
        assert_eq!(
            framed["session"]["preview"]["selections"],
            json!({asset.as_str(): {"entry_id": original, "geometry_from": cropped}}),
            "the framing is the entry that was displayed"
        );
        assert_eq!(
            output(&mut service, &mut session, json!({"asset_id": asset})),
            json!({"width": 240, "height": 160}),
            "the selection answers at the cropped size"
        );
        assert_eq!(
            output(
                &mut service,
                &mut session,
                json!({"asset_id": asset, "entry_id": original})
            ),
            json!({"width": 480, "height": 320}),
            "a named entry answers for its own stack"
        );
        assert!(
            call(
                &mut service,
                &mut session,
                "render.sample",
                json!({"asset_id": asset, "x": 300, "y": 0}),
            )
            .error
            .is_some(),
            "a point outside the framed Original is outside the image"
        );
        assert_eq!(
            service.revision(&asset).unwrap(),
            1,
            "nothing was committed"
        );
        assert!(session.revision > revision);

        // Selecting again while framed keeps the framing the session shows.
        let again = ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id": asset, "entry_id": original, "keep_geometry": true}),
        );
        assert_eq!(
            again["session"]["preview"]["selections"][asset.as_str()]["geometry_from"],
            json!(cropped)
        );

        // Without the flag the whole Original is shown.
        let whole = ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id": asset, "entry_id": original}),
        );
        assert_eq!(
            whole["session"]["preview"]["selections"][asset.as_str()],
            json!({"entry_id": original, "geometry_from": null})
        );
        assert_eq!(
            output(&mut service, &mut session, json!({"asset_id": asset})),
            json!({"width": 480, "height": 320})
        );

        // The current entry is the live state, never framed.
        let current = ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id": asset, "entry_id": cropped, "keep_geometry": true}),
        );
        assert_eq!(current["session"]["preview"]["selections"], json!({}));

        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// A module with one number parameter that records what dispatch handed it.
    struct NumberModule {
        descriptor: ModuleDescriptor,
        seen: Arc<Mutex<Option<Map<String, Value>>>>,
    }

    impl ToolModule for NumberModule {
        fn descriptor(&self) -> &ModuleDescriptor {
            &self.descriptor
        }
        fn parse(
            &self,
            action_id: &str,
            parameters: &Map<String, Value>,
        ) -> Result<ActionInput, Error> {
            *self.seen.lock().expect("the recorded parameters") = Some(parameters.clone());
            Ok(ActionInput {
                action_id: action_id.into(),
                parameters: parameters.clone(),
            })
        }
        fn plan(&self, _: &ActionInput, _: &StageContext<'_>) -> Result<ActionPlan, Error> {
            Ok(ActionPlan::NoOp)
        }
        fn validate_payload(&self, _: &str, _: u32, _: &Value) -> Result<(), Error> {
            Ok(())
        }
        fn describe(&self, _: &str, _: u32, _: &Value) -> Result<crate::LayerReport, Error> {
            Ok(crate::LayerReport::new("Angle"))
        }
        fn compile(
            &self,
            _: &str,
            _: u32,
            _: &Value,
            _: crate::CompileStage,
        ) -> Result<Processing, Error> {
            Err(Error::internal("test module never renders"))
        }
    }

    #[test]
    fn a_generated_edit_method_passes_a_number_parameter_through_unchanged() {
        let seen = Arc::new(Mutex::new(None));
        let module = NumberModule {
            descriptor: ModuleDescriptor {
                id: "test.angle".into(),
                title: "Angle".into(),
                hint: None,
                effects: vec![EffectDescriptor {
                    id: "test.angle.effect".into(),
                    format: EFFECT_FORMAT,
                    stage: EffectStage::Geometry,
                    order: 0,
                    maskable: false,
                    artifacts: false,
                    single: false,
                    sources: Vec::new(),
                    operations: None,
                }],
                actions: vec![crate::ActionDescriptor {
                    id: "test-angle".into(),
                    title: "Set angle".into(),
                    notes: "test".into(),
                    patch: false,
                    preset: true,
                    analysis: None,
                    shortcut: None,
                    accepts_candidate: false,
                    parameters: vec![
                        ParameterDescriptor::number("angle", -45.0, 45.0)
                            .required(true)
                            .unit("deg")
                            .notes("test"),
                    ],
                }],
                queries: Vec::new(),
                controls: Vec::new(),
                reset: None,
                canvas: None,
                developer: false,
                collapsed: false,
                layout: crate::ModuleLayout::Stacked,
                availability: Availability::Available,
                ..ModuleDescriptor::default()
            },
            seen: seen.clone(),
        };
        let mut registry = ModuleRegistry::builtin();
        registry.register(Arc::new(module)).unwrap();
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-number-{}.sqlite",
            std::process::id()
        ));
        let mut service = EditorService::open_with(&catalog, Arc::new(registry)).unwrap();
        let asset = service
            .import(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/s0/orientation-1.jpg"),
            )
            .unwrap()
            .asset
            .id;
        let mut session = ClientSession::default();
        let listed = schemas(service.registry());
        assert_eq!(
            listed["methods"]["edit.test-angle"]["parameters"][0]["kind"],
            json!("number")
        );
        let response = call(
            &mut service,
            &mut session,
            "edit.test-angle",
            json!({
                "asset_id": asset,
                "mutation": {"expected_revision":0,"request_id":"angle","actor":"test"},
                "angle": -3.5,
            }),
        );
        assert!(response.error.is_none(), "{:?}", response.error);
        assert_eq!(response.result.unwrap()["outcome"], json!("no-op"));
        assert_eq!(
            seen.lock()
                .expect("the recorded parameters")
                .as_ref()
                .expect("a parsed request")["angle"],
            json!(-3.5),
            "the number reached the module exactly as sent"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    const MARK_EFFECT: &str = "test.mark.effect";
    const MARK_ACTION: &str = "test-mark";

    /// A module that commits one identity layer, so a stack can hold an effect whose provider is
    /// later registered as unavailable or not registered at all.
    struct MarkModule(ModuleDescriptor);

    impl MarkModule {
        fn shared(availability: Availability) -> Arc<dyn ToolModule> {
            Arc::new(Self(ModuleDescriptor {
                id: "test.mark".into(),
                title: "Mark".into(),
                hint: None,
                effects: vec![EffectDescriptor {
                    id: MARK_EFFECT.into(),
                    format: EFFECT_FORMAT,
                    stage: EffectStage::Geometry,
                    order: 0,
                    maskable: false,
                    artifacts: false,
                    single: false,
                    sources: Vec::new(),
                    operations: None,
                }],
                actions: vec![crate::ActionDescriptor {
                    id: MARK_ACTION.into(),
                    title: "Mark".into(),
                    notes: "test".into(),
                    patch: false,
                    preset: true,
                    analysis: None,
                    shortcut: None,
                    accepts_candidate: false,
                    parameters: Vec::new(),
                }],
                queries: Vec::new(),
                controls: Vec::new(),
                reset: None,
                canvas: None,
                developer: false,
                collapsed: false,
                layout: crate::ModuleLayout::Stacked,
                availability,
                ..ModuleDescriptor::default()
            }))
        }

        fn registry(availability: Availability) -> Arc<ModuleRegistry> {
            let mut registry = ModuleRegistry::builtin();
            registry.register(Self::shared(availability)).unwrap();
            Arc::new(registry)
        }
    }

    impl ToolModule for MarkModule {
        fn descriptor(&self) -> &ModuleDescriptor {
            &self.0
        }
        fn parse(&self, action_id: &str, _: &Map<String, Value>) -> Result<ActionInput, Error> {
            Ok(ActionInput {
                action_id: action_id.into(),
                parameters: Map::new(),
            })
        }
        fn plan(&self, _: &ActionInput, _: &StageContext<'_>) -> Result<ActionPlan, Error> {
            Ok(ActionPlan::Commit(crate::NewLayer::new(
                MARK_EFFECT,
                json!({}),
            )))
        }
        fn validate_payload(&self, _: &str, _: u32, _: &Value) -> Result<(), Error> {
            Ok(())
        }
        fn describe(&self, _: &str, _: u32, _: &Value) -> Result<crate::LayerReport, Error> {
            Ok(crate::LayerReport::new("Marked"))
        }
        fn compile(
            &self,
            _: &str,
            _: u32,
            _: &Value,
            at: crate::CompileStage,
        ) -> Result<Processing, Error> {
            let stage = at.stage;
            Ok(Processing::ExactGeometry(ExactGeometry {
                a: 1,
                b: 0,
                c: 0,
                d: 1,
                tx: 0,
                ty: 0,
                output_width: stage.width,
                output_height: stage.height,
            }))
        }
    }

    /// A row says whether its stored layer changes nothing, by the layer's own module: a Basic layer
    /// returned to 0 EV stays in the stack and reads neutral, and the orientation four quarter turns
    /// leave behind does too, while any other value is an edit.
    #[test]
    fn recipe_describe_reports_whether_each_layer_is_neutral() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-neutral-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();
        let asset = json!(service.import(&fixture()).unwrap().asset.id);
        let mut revision = 0;
        let mut edit = |service: &mut EditorService, action: &str, fields: Value| {
            let mut params = json!({
                "asset_id": asset,
                "mutation": {"expected_revision": revision, "request_id": format!("r{revision}"), "actor": "test"},
            });
            for (name, value) in fields.as_object().unwrap() {
                params[name] = value.clone();
            }
            ok(
                service,
                &mut ClientSession::default(),
                &format!("edit.{action}"),
                params,
            );
            revision += 1;
        };
        let rows = |service: &mut EditorService, session: &mut ClientSession| {
            ok(
                service,
                session,
                "recipe.describe",
                json!({"asset_id": asset}),
            )["layers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (row["effect"].clone(), row["neutral"].clone()))
                .collect::<Vec<_>>()
        };
        edit(&mut service, "set-basic", json!({"exposure": 0.5}));
        edit(
            &mut service,
            "transform",
            json!({"transform": "rotate-right"}),
        );
        assert_eq!(
            rows(&mut service, &mut session),
            [
                (json!(crate::BASIC_EFFECT), json!(false)),
                (json!(crate::ORIENTATION_EFFECT), json!(false)),
            ]
        );
        edit(&mut service, "set-basic", json!({"exposure": 0}));
        for _ in 0..3 {
            edit(
                &mut service,
                "transform",
                json!({"transform": "rotate-right"}),
            );
        }
        assert_eq!(
            rows(&mut service, &mut session),
            [
                (json!(crate::BASIC_EFFECT), json!(true)),
                (json!(crate::ORIENTATION_EFFECT), json!(true)),
            ],
            "both layers are still stored and neither changes anything"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// `module.list` reports each effect's declared source kinds and answers with the same modules
    /// whether a caller names the photo or filters the whole list itself with the one rule; and
    /// every action of a module that does not apply to a photo's kind is refused by that rule,
    /// worded from the descriptor. Nothing here names a module: the kind-specific ones are found by
    /// their declarations.
    #[test]
    fn module_list_and_actions_follow_each_modules_declared_sources() {
        use crate::SourceTag;
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-sources-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();
        let state = service.import(&fixture()).unwrap();
        assert_eq!(state.asset.source.tag(), SourceTag::Jpeg);
        let asset = json!(state.asset.id);

        // The tag an effect declares is the one `asset.state` reports for the photo's source.
        let reported = ok(
            &mut service,
            &mut session,
            "asset.state",
            json!({"asset_id": asset}),
        );
        assert_eq!(reported["asset"]["source"]["kind"], json!(SourceTag::Jpeg));

        // `module.list` is the owner's, which answers it from this listing and the person's layout.
        let list = |service: &EditorService, asset: Option<&Value>| -> Value {
            let asset = asset.map(|asset| serde_json::from_value(asset.clone()).unwrap());
            owner::module_layout::listing(service, None, asset.as_ref()).expect("module.list")
        };
        let parse = |listed: &Value| -> Vec<ModuleDescriptor> {
            serde_json::from_value::<Vec<crate::module_layout::ListedModule>>(
                listed["modules"].clone(),
            )
            .expect("module descriptors")
            .into_iter()
            .map(|listed| listed.descriptor)
            .collect()
        };
        let every = list(&service, None);
        let modules = parse(&every);
        assert_eq!(
            modules.len(),
            service.registry().descriptors().len(),
            "without a photo, every module"
        );
        // An effect that exists on every kind describes itself as before; one that does not lists
        // its kinds, and the RAW development lists only RAW.
        let mut restricted = 0;
        for (module, listed) in modules.iter().zip(every["modules"].as_array().unwrap()) {
            for (effect, value) in module
                .effects
                .iter()
                .zip(listed["effects"].as_array().unwrap())
            {
                match effect.sources.as_slice() {
                    [] => assert!(value.get("sources").is_none(), "{}", effect.id),
                    kinds => {
                        restricted += 1;
                        assert_eq!(value["sources"], json!(kinds), "{}", effect.id);
                    }
                }
            }
        }
        let raw_only: Vec<&ModuleDescriptor> = modules
            .iter()
            .filter(|module| {
                module.applies_to(SourceTag::Raw) && !module.applies_to(SourceTag::Jpeg)
            })
            .collect();
        assert!(!raw_only.is_empty() && restricted > 0);
        assert!(raw_only.iter().all(|module| {
            module
                .effects
                .iter()
                .all(|effect| effect.sources == [SourceTag::Raw])
        }));

        // The same filtered result whether or not the photo is named.
        let named = parse(&list(&service, Some(&asset)));
        let filtered: Vec<ModuleDescriptor> = modules
            .iter()
            .filter(|module| module.applies_to(SourceTag::Jpeg))
            .cloned()
            .collect();
        assert_eq!(named, filtered);
        assert!(named.len() < modules.len());
        for kind in SourceTag::ALL {
            let resolved: Vec<&ModuleDescriptor> = modules
                .iter()
                .filter(|module| module.applies_to(kind))
                .collect();
            assert_eq!(
                listed_modules(service.registry(), Some(kind)),
                resolved,
                "{}",
                kind.label()
            );
        }

        // Every action of a module that does not apply to a JPEG is refused on one, before it
        // plans, with the descriptor's own words; nothing is written.
        let mut refused = 0;
        for module in &raw_only {
            for action in &module.actions {
                let mut params = json!({
                    "asset_id": asset,
                    "mutation": mutation_json(state.revision, &format!("refused-{}", action.id)),
                });
                for parameter in action.parameters.iter().filter(|p| p.required) {
                    params[&parameter.name] = match (&parameter.default, &parameter.kind) {
                        (Some(value), _) => value.clone(),
                        (None, crate::ParameterKind::Number { min, max }) => {
                            json!((min + max) / 2.0)
                        }
                        (None, crate::ParameterKind::Integer { min, .. }) => json!(min),
                        (None, crate::ParameterKind::Enum { options }) => json!(options[0]),
                        (None, crate::ParameterKind::Boolean) => json!(false),
                        (None, other) => panic!("no sample value for {other:?}"),
                    };
                }
                let response = call(
                    &mut service,
                    &mut session,
                    &format!("edit.{}", action.id),
                    params,
                );
                let error = response.error.expect("refused on a JPEG");
                assert_eq!(error.code, ErrorKind::Validation.code(), "{}", action.id);
                assert_eq!(
                    error.message,
                    format!("{} does not apply to a JPEG photo", module.title),
                    "{}",
                    action.id
                );
                refused += 1;
            }
        }
        assert!(refused > 0);
        assert_eq!(
            service.state(&state.asset.id).unwrap().revision,
            state.revision,
            "a refused action writes nothing"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    #[slow]
    fn recipe_describe_lists_every_layer_and_names_a_provider_it_cannot_use() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-describe-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let asset;
        {
            let mut service =
                EditorService::open_with(&catalog, MarkModule::registry(Availability::Available))
                    .unwrap();
            let mut session = ClientSession::default();
            asset = json!(service.import(&fixture()).unwrap().asset.id);
            ok(
                &mut service,
                &mut session,
                "edit.transform",
                json!({"asset_id":asset,"mutation":{"expected_revision":0,"request_id":"t","actor":"test"},"transform":"rotate-left"}),
            );
            ok(
                &mut service,
                &mut session,
                &format!("edit.{MARK_ACTION}"),
                json!({"asset_id":asset,"mutation":{"expected_revision":1,"request_id":"m","actor":"test"}}),
            );
            let described = ok(
                &mut service,
                &mut session,
                "recipe.describe",
                json!({"asset_id": asset}),
            );
            assert_eq!(
                described["layers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|layer| (
                        layer["module"].clone(),
                        layer["summary"].clone(),
                        layer["available"].clone()
                    ))
                    .collect::<Vec<_>>(),
                [
                    (json!("luxforge.crop"), json!("Rotate left"), json!(true)),
                    (json!("test.mark"), json!("Marked"), json!(true)),
                ]
            );
            assert_eq!(described["layers"][1]["effect"], json!(MARK_EFFECT));
            assert_eq!(described["layers"][1]["title"], json!("Mark"));
            // Each row names the stage its layer receives: the fixture's own, then the stage the
            // quarter turn produced, which is what the mark's payload addresses.
            assert_eq!(
                (
                    &described["layers"][0]["input_stage"],
                    &described["layers"][1]["input_stage"]
                ),
                (
                    &json!({"width": 480, "height": 320}),
                    &json!({"width": 320, "height": 480})
                )
            );
            assert_eq!(
                described["entry_id"],
                ok(
                    &mut service,
                    &mut session,
                    "asset.state",
                    json!({"asset_id": asset})
                )["current_entry"]["id"]
            );
        }
        // The same catalog served by a provider that reports itself unavailable.
        {
            let mut service = EditorService::open_with(
                &catalog,
                MarkModule::registry(Availability::Unavailable {
                    reason: "not built in this configuration".into(),
                }),
            )
            .unwrap();
            let mut session = ClientSession::default();
            let described = ok(
                &mut service,
                &mut session,
                "recipe.describe",
                json!({"asset_id": asset}),
            );
            let layer = &described["layers"][1];
            assert_eq!(layer["available"], json!(false));
            assert_eq!(
                layer["summary"],
                json!("unavailable: not built in this configuration")
            );
            assert_eq!(
                layer["module"],
                json!("test.mark"),
                "an unavailable provider keeps its identity"
            );
            assert_eq!(described["layers"][0]["available"], json!(true));
        }
        // And with no provider registered for that effect at all.
        {
            let mut service = EditorService::open(&catalog).unwrap();
            let mut session = ClientSession::default();
            let described = ok(
                &mut service,
                &mut session,
                "recipe.describe",
                json!({"asset_id": asset}),
            );
            let layer = &described["layers"][1];
            assert_eq!(layer["available"], json!(false));
            assert_eq!(layer["summary"], json!("no provider"));
            assert_eq!(layer["module"], json!(null));
            assert_eq!(layer["title"], json!(null));
            assert_eq!(layer["effect"], json!(MARK_EFFECT));
        }
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn workspace_state_round_trips_through_session_state_and_validates_the_mode() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-workspace-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service =
            EditorService::open_with(&catalog, Arc::new(ModuleRegistry::developer())).unwrap();
        let mut session = ClientSession::default();
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["workspace"],
            json!({
                "state_panel": true,
                "tools_panel": true,
                "mode": "pointer",
                "thirds": false,
                "information": false,
                "clip_shadows": false,
                "clip_highlights": false,
                "mask_overlay": "off",
                "mask_handles": true,
                "mask_overlay_colour": "green",
                "views": [],
                "reference": null,
                "crop_guides": "thirds",
                "crop_guides_turn": 0,
            }),
            "a fresh session opens with both panels, the pointer and no overlay"
        );
        let set = ok(
            &mut service,
            &mut session,
            "workspace.set",
            json!({"state_panel": false, "mode": "luxforge.crop", "thirds": true, "information": true, "mask_handles": false}),
        );
        assert_eq!(
            set["workspace"],
            json!({
                "state_panel": false,
                "tools_panel": true,
                "mode": "luxforge.crop",
                "thirds": true,
                "information": true,
                "clip_shadows": false,
                "clip_highlights": false,
                "mask_overlay": "off",
                "mask_handles": false,
                "mask_overlay_colour": "green",
                "views": [],
                "reference": null,
                "crop_guides": "thirds",
                "crop_guides_turn": 0,
            })
        );
        assert_eq!(set["revision"], json!(1), "a session change is a revision");
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["workspace"],
            set["workspace"],
            "session.state reports what workspace.set stored"
        );
        for (case, params, fragment) in [
            (
                "an unknown mode",
                json!({"mode": "luxforge.heal"}),
                // The host modes first — the pointer and the mask mode — then the registry's canvas
                // declarations, so the RAW and Basic neutral pickers join the list without a change
                // here.
                "mode must be one of pointer, mask, luxforge.crop, luxforge.corrections, \
                 luxforge.raw, luxforge.basic",
            ),
            (
                "a module that declares no canvas",
                json!({"mode": "luxforge.vignette"}),
                "mode must be one of",
            ),
            ("an unknown field", json!({"panel": true}), "unknown field"),
            (
                "the wrong type",
                json!({"thirds": "yes"}),
                "parameter thirds must be a boolean",
            ),
            (
                "information wrong type",
                json!({"information": "yes"}),
                "parameter information must be a boolean",
            ),
        ] {
            let error = call(&mut service, &mut session, "workspace.set", params)
                .error
                .unwrap_or_else(|| panic!("{case} must be refused"));
            assert_eq!(error.code, "validation", "{case}");
            assert!(
                error.message.contains(fragment),
                "{case}: {}",
                error.message
            );
        }
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["workspace"],
            set["workspace"],
            "a refused request changes nothing"
        );
        assert_eq!(
            ok(&mut service, &mut session, "workspace.set", json!({}))["workspace"],
            set["workspace"],
            "an empty request keeps the state"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// The view a tab row shows is session state keyed by the declared ids of its row and tab:
    /// `workspace.set` validates each choice against the registry's descriptors, refuses an
    /// unknown module, row or view by name without writing anything, and records no history,
    /// recipe or frame.
    #[test]
    fn view_selection_round_trips_and_refuses_undeclared_rows_and_views() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-views-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let registry = Arc::new(ModuleRegistry::developer());
        // A module whose own top level is a tab row, whatever its views are called.
        let tabbed = registry
            .descriptors()
            .into_iter()
            .find(|descriptor| descriptor.layout == crate::ModuleLayout::Tabs)
            .map(|descriptor| {
                let views = descriptor.views_at(None).unwrap();
                (descriptor.id.clone(), views[views.len() - 1].to_owned())
            })
            .expect("a built-in module with top-level tabs");
        let mut service = EditorService::open_with(&catalog, registry).unwrap();
        let mut session = ClientSession::default();
        let wheel = "colour-wheel";
        let set = ok(
            &mut service,
            &mut session,
            "workspace.set",
            json!({"views": [
                {"module": "luxforge.controls", "group": wheel, "view": "large"},
                {"module": tabbed.0, "view": tabbed.1},
            ]}),
        );
        let mut expected = vec![
            json!({"module": "luxforge.controls", "group": wheel, "view": "large"}),
            json!({"module": tabbed.0, "view": tabbed.1}),
        ];
        expected.sort_by_key(|view| view["module"].as_str().unwrap_or_default().to_owned());
        assert_eq!(
            set["workspace"]["views"],
            json!(expected),
            "sorted by module"
        );
        assert_eq!(set["revision"], json!(1));
        // A later choice for the same row replaces it and leaves the other.
        let set = ok(
            &mut service,
            &mut session,
            "workspace.set",
            json!({"views": [{"module": "luxforge.controls", "group": wheel, "view": "compact"}]}),
        );
        let views = set["workspace"]["views"].as_array().unwrap();
        assert_eq!(views.len(), 2);
        assert!(
            views.contains(
                &json!({"module": "luxforge.controls", "group": wheel, "view": "compact"})
            )
        );
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["workspace"],
            set["workspace"],
            "session.state reports the selection"
        );
        for (case, params, message) in [
            (
                "an unknown module",
                json!({"views": [{"module": "luxforge.heal", "view": "large"}]}),
                "views names unknown module luxforge.heal",
            ),
            (
                "a group that is not a tab row",
                json!({"views": [{"module": "luxforge.mixer", "group": "hue", "view": "red"}]}),
                "views names tab row hue of luxforge.mixer, which it does not declare",
            ),
            (
                "a stacked module's own top level",
                json!({"views": [{"module": "luxforge.controls", "view": "large"}]}),
                "views names the top-level tab row of luxforge.controls, which it does not \
                 declare",
            ),
            (
                "a label in place of an id",
                json!({"views": [{"module": "luxforge.controls", "group": wheel, "view": "Large"}]}),
                "views names view Large of tab row colour-wheel of luxforge.controls; its views \
                 are compact, large",
            ),
            (
                "one row twice",
                json!({"views": [
                    {"module": "luxforge.controls", "group": wheel, "view": "large"},
                    {"module": "luxforge.controls", "group": wheel, "view": "compact"},
                ]}),
                "views names tab row colour-wheel of luxforge.controls twice",
            ),
        ] {
            let error = call(&mut service, &mut session, "workspace.set", params)
                .error
                .unwrap_or_else(|| panic!("{case} must be refused"));
            assert_eq!(error.code, "validation", "{case}");
            assert!(error.message.contains(message), "{case}: {}", error.message);
        }
        // A refused selection, even one beside a valid change, writes nothing.
        let error = call(
            &mut service,
            &mut session,
            "workspace.set",
            json!({"thirds": true, "views": [{"module": "luxforge.heal", "view": "large"}]}),
        );
        assert!(error.error.is_some());
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["workspace"],
            set["workspace"],
            "a refused request changes nothing"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// A session holds at most [`MAX_VIEW_SELECTIONS`] choices, one per tab row: a request that
    /// would hold one more is refused at that entry, writing nothing, while choosing again among
    /// the rows already held still succeeds.
    #[test]
    fn a_session_holds_a_bounded_number_of_view_selections() {
        let rows = MAX_VIEW_SELECTIONS + 1;
        let row = |index: usize| -> Control {
            Control::group(
                "Row",
                ["one", "two"]
                    .map(|id| Control::view(id, id, Vec::new()).into())
                    .into(),
            )
            .id(format!("row-{index}"))
            .group_layout(crate::ModuleLayout::Tabs)
            .into()
        };
        let mut registry = ModuleRegistry::new();
        registry
            .register(crate::modules::TestModule::from_descriptor(
                crate::ModuleDescriptor {
                    id: "test.rows".into(),
                    title: "Rows".into(),
                    controls: (0..rows).map(row).collect(),
                    ..crate::ModuleDescriptor::default()
                },
            ))
            .expect("a module of many tab rows");
        let choose = |range: std::ops::Range<usize>, view: &str| -> Vec<ViewSelection> {
            range
                .map(|index| {
                    let Control::Group(group) = row(index) else {
                        unreachable!()
                    };
                    ViewSelection {
                        module: "test.rows".into(),
                        group: group.id,
                        view: view.into(),
                    }
                })
                .collect()
        };
        let full = chosen_views(&registry, &[], &choose(0..MAX_VIEW_SELECTIONS, "two"))
            .expect("as many rows as a session holds");
        assert_eq!(full.len(), MAX_VIEW_SELECTIONS);
        assert_eq!(
            chosen_views(&registry, &full, &choose(0..2, "one"))
                .expect("a row already held")
                .len(),
            MAX_VIEW_SELECTIONS
        );
        for (stored, chosen) in [
            (&[][..], choose(0..rows, "two")),
            (&full[..], choose(MAX_VIEW_SELECTIONS..rows, "two")),
        ] {
            assert_eq!(
                chosen_views(&registry, stored, &chosen).unwrap_err().detail,
                format!("views names more tab rows than the {MAX_VIEW_SELECTIONS} a session holds")
            );
        }
    }

    /// `schema.list` says everything a client needs to post a path, so an agent draws the stroke a
    /// hand draws without reading any desktop code — and it says it under `paths`, with no mention
    /// of the one feature that happens to use it first.
    #[test]
    fn schema_list_publishes_the_path_primitives_without_naming_a_feature() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-paths-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();
        let listed = ok(&mut service, &mut session, "schema.list", json!({}));
        let paths = &listed["paths"];

        assert_eq!(
            paths["range"],
            json!([path::COORDINATE_MIN, path::COORDINATE_MAX])
        );
        assert_eq!(paths["stored_steps_per_unit"], json!(16384.0));
        assert_eq!(paths["decimation_tolerance_of_radius"], json!(0.04));
        assert_eq!(
            paths["decimation_tolerance_min"],
            json!(2.0 / 16384.0),
            "two grid steps"
        );
        assert_eq!(paths["grid_rounding"], json!(path::GRID_ROUNDING));
        assert_eq!(paths["points_per_stroke"], json!(1024));
        assert_eq!(
            paths["posted_points_per_stroke"],
            json!(16 * 1024),
            "a raw path is bounded before decimation, and more generously than the stroke after it"
        );
        for text in [&paths["coordinates"], &paths["notes"]] {
            let text = text.as_str().expect("prose a client can read");
            assert!(!text.to_lowercase().contains("mask"), "{text}");
            assert!(!text.to_lowercase().contains("brush"), "{text}");
        }
        assert!(
            paths["notes"]
                .as_str()
                .unwrap()
                .contains("the same posted path always produces the same stored stroke")
        );
        // The bound that is the mask's own is published with the masks, not with the paths.
        assert!(paths.get("points_per_mask").is_none());
        assert_eq!(
            listed["masks"]["points_per_mask"],
            json!(crate::POINTS_PER_MASK)
        );

        // And the kind itself serializes flat, as every other parameter kind does.
        let declared = ParameterDescriptor::points("path", 1, 512)
            .required(true)
            .notes("the drawn path");
        let listed_kind = serde_json::to_value(&declared).unwrap();
        assert_eq!(listed_kind["kind"], json!("points"));
        assert_eq!(listed_kind["points_min"], json!(1));
        assert_eq!(listed_kind["points_max"], json!(512));
        assert_eq!(
            serde_json::from_value::<crate::ParameterDescriptor>(listed_kind).unwrap(),
            declared
        );
        drop(service);
        let _ = std::fs::remove_file(&catalog);
    }

    /// A service serving the built-ins plus the test patch module, with one asset imported. The
    /// patch module is the shape a field-patch tool takes: one layer, merged field by field.
    fn patched(name: &str) -> (EditorService, PathBuf, Value) {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-{name}-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut registry = ModuleRegistry::builtin();
        registry.register(PatchModule::shared()).unwrap();
        let mut service = EditorService::open_with(&catalog, Arc::new(registry)).unwrap();
        let asset = json!(service.import(&fixture()).unwrap().asset.id);
        (service, catalog, asset)
    }

    /// A photograph is shown for reference by its id and named by its file; `null` hides it, and one
    /// the catalog does not hold leaves the session as it was.
    #[test]
    fn a_reference_photo_is_named_kept_and_hidden() {
        let (mut service, _, asset) = patched("reference");
        let mut session = ClientSession::default();
        let mut set = |reference: Value| {
            call(
                &mut service,
                &mut session,
                "workspace.set",
                json!({ "reference": reference }),
            )
        };
        let name = fixture()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let shown = json!({"asset_id": asset, "name": name});
        let kept = |answer: ApiResponse| answer.result.unwrap()["workspace"]["reference"].clone();
        assert_eq!(kept(set(asset.clone())), shown);
        assert!(set(json!(AssetId::new())).error.is_some());
        assert_eq!(kept(set(json!(null))), json!(null));
    }

    fn patch_method() -> String {
        format!("edit.{PATCH_ACTION}")
    }

    /// The entry a mutation result points at.
    fn entry_of(
        service: &mut EditorService,
        session: &mut ClientSession,
        asset: &Value,
        result: &Value,
    ) -> Value {
        ok(
            service,
            session,
            "history.inspect",
            json!({"asset_id": asset, "entry_id": result["current_entry_id"]}),
        )
    }

    fn described(service: &mut EditorService, session: &mut ClientSession, asset: &Value) -> Value {
        ok(
            service,
            session,
            "recipe.describe",
            json!({"asset_id": asset}),
        )
    }

    /// `edit.apply-settings` takes its settings and origin as top-level fields beside the envelope,
    /// and any registered field patch is presettable: the test patch module's action
    /// is applied in the same entry as Basic's. A second identical call is a no-op that emits no
    /// event, and a refused step is the same structured error the action gives alone.
    #[test]
    fn a_preset_applies_through_its_generated_method_as_one_entry() {
        let (mut service, catalog, asset) = patched("preset");
        let mut session = ClientSession::default();
        let settings = json!({"set-patch": {"red": 12.0}, "set-basic": {"exposure": 0.5}});
        let (applied, changed) = mutated(
            &mut service,
            &mut session,
            "edit.apply-settings",
            json!({
                "asset_id": asset,
                "mutation": mutation_json(0, "preset"),
                "settings": settings,
                "origin": {"kind": "preset", "name": "Warm", "preset_id": "preset-000000007"},
            }),
        );
        assert_eq!(applied["outcome"], json!("applied"));
        assert_eq!(applied["revision"], json!(1));
        assert_eq!(changed, Changed::Something { revision: Some(1) });
        let entry = entry_of(&mut service, &mut session, &asset, &applied);
        assert_eq!(entry["action_id"], json!("apply-settings"));
        assert_eq!(entry["label"], json!("Preset: Warm"));
        assert_eq!(
            entry["parameters"],
            json!({"amount":100.0, "settings": settings, "origin": {"kind": "preset", "name": "Warm", "preset_id": "preset-000000007"}})
        );
        let rows = described(&mut service, &mut session, &asset);
        assert_eq!(
            rows["layers"]
                .as_array()
                .expect("the layer rows")
                .iter()
                .map(|row| (row["module"].clone(), row["values"]["red"].clone()))
                .collect::<Vec<_>>(),
            [
                (json!("luxforge.basic"), Value::Null),
                (json!(PATCH_MODULE), json!(12.0)),
            ],
            "steps run in key order, so the patch layer joins the content region after Basic's, \
             exactly as sending the two actions in that order does"
        );

        let (again, changed) = mutated(
            &mut service,
            &mut session,
            "edit.apply-settings",
            json!({
                "asset_id": asset,
                "mutation": mutation_json(1, "again"),
                "settings": settings,
                "origin": {"kind": "preset", "name": "Warm"},
            }),
        );
        assert_eq!(again["outcome"], json!("no-op"));
        assert_eq!(again["created_entry_id"], json!(null));
        assert_eq!(changed, Changed::Nothing);

        let refused = call(
            &mut service,
            &mut session,
            "edit.apply-settings",
            json!({
                "asset_id": asset,
                "mutation": mutation_json(1, "refused"),
                "settings": {"set-patch": {"red": 300}},
                "origin": {"kind": "preset", "name": "Too red"},
            }),
        );
        let error = refused.error.expect("a refused step");
        assert_eq!(error.code, "validation");
        assert_eq!(
            error.message,
            "parameter red must be a number within 0..=255"
        );
        assert_eq!(
            service
                .state(&serde_json::from_value(asset.clone()).unwrap())
                .unwrap()
                .revision,
            1,
            "nothing was written"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn a_patch_action_merges_the_fields_it_was_sent_and_reports_them_on_the_recipe_row() {
        let (mut service, catalog, asset) = patched("patch");
        let mut session = ClientSession::default();
        // Discovery says it is a patch: no parameter is required, and both carry decimal hints.
        let schema = schemas(service.registry());
        let listed = &schema["methods"][patch_method()];
        assert_eq!(listed["patch"], json!(true));
        assert_eq!(listed["required"], json!(["asset_id", "mutation"]));
        assert_eq!(
            listed["optional"]
                .as_object()
                .expect("the patch fields")
                .keys()
                .collect::<Vec<_>>(),
            ["green", "red"]
        );
        assert_eq!(listed["parameters"][0]["step"], json!(1.0));
        assert_eq!(listed["parameters"][0]["precision"], json!(0));
        assert_eq!(
            schema["methods"]["edit.crop"]["patch"],
            json!(false),
            "an ordinary action is not a patch and keeps its required fields"
        );
        assert_eq!(
            schema["methods"]["edit.crop"]["required"],
            json!(["asset_id", "mutation", "x", "y", "width", "height"])
        );

        let patch = |service: &mut EditorService,
                     session: &mut ClientSession,
                     revision: u64,
                     request: &str,
                     fields: Value| {
            let mut params = fields;
            params["asset_id"] = asset.clone();
            params["mutation"] = mutation_json(revision, request);
            ok(service, session, &patch_method(), params)
        };

        // One field commits the module's one layer and the module labels the entry.
        let first = patch(&mut service, &mut session, 0, "red", json!({"red": 12.0}));
        assert_eq!(first["outcome"], json!("applied"));
        let entry = entry_of(&mut service, &mut session, &asset, &first);
        assert_eq!(entry["label"], json!("Patch red 12"));
        assert_eq!(
            entry["parameters"],
            json!({"red": 12.0}),
            "the entry stores the patch as sent, not the merged payload"
        );
        let rows = described(&mut service, &mut session, &asset);
        let layer_id = rows["layers"][0]["id"].clone();
        assert_eq!(rows["layers"].as_array().unwrap().len(), 1);
        assert_eq!(rows["layers"][0]["module"], json!(PATCH_MODULE));
        assert_eq!(
            rows["layers"][0]["values"],
            json!({"red": 12.0, "green": 0.0})
        );

        // A second field merges into the same layer, which keeps its identity and position.
        let second = patch(
            &mut service,
            &mut session,
            1,
            "green",
            json!({"green": 30.0}),
        );
        assert_eq!(second["outcome"], json!("applied"));
        assert_eq!(
            entry_of(&mut service, &mut session, &asset, &second)["label"],
            json!("Patch green 30")
        );
        let rows = described(&mut service, &mut session, &asset);
        assert_eq!(rows["layers"].as_array().unwrap().len(), 1);
        assert_eq!(rows["layers"][0]["id"], layer_id);
        assert_eq!(
            rows["layers"][0]["values"],
            json!({"red": 12.0, "green": 30.0})
        );

        // The same value again changes nothing, so no entry is written.
        let again = patch(
            &mut service,
            &mut session,
            2,
            "again",
            json!({"green": 30.0}),
        );
        assert_eq!(again["outcome"], json!("no-op"));
        assert_eq!(again["revision"], json!(2));
        assert_eq!(again["created_entry_id"], json!(null));

        // A patch the module has nothing to say about is labelled with the action's title.
        let both = patch(
            &mut service,
            &mut session,
            2,
            "both",
            json!({"red": 1.0, "green": 2.0}),
        );
        assert_eq!(
            entry_of(&mut service, &mut session, &asset, &both)["label"],
            json!("Set patch")
        );

        // The crop module reports its frame the same way, so a client seeds its controls from the
        // displayed entry instead of parsing payloads itself.
        ok(
            &mut service,
            &mut session,
            "edit.crop",
            json!({"asset_id": asset, "mutation": mutation_json(3, "crop"), "x": 0.0, "y": 0.0, "width": 0.5, "height": 0.5}),
        );
        let rows = described(&mut service, &mut session, &asset);
        let crop = rows["layers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|layer| layer["module"] == json!("luxforge.crop"))
            .expect("the crop layer")
            .clone();
        assert_eq!(
            crop["values"],
            json!({"angle": 0.0, "x": 0.0, "y": 0.0, "width": 0.5, "height": 0.5})
        );
        assert_eq!(
            rows["layers"][0]["values"],
            json!({"red": 1.0, "green": 2.0}),
            "the patch layer stays before the geometry tail with its own values"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn a_draft_begins_sets_reads_and_commits_one_entry() {
        let (mut service, catalog, asset) = patched("draft");
        let mut session = ClientSession::default();
        let begun = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        );
        let draft_id = begun["draft_id"].clone();
        assert!(
            draft_id.as_str().expect("a draft id").starts_with("draft-"),
            "{draft_id}"
        );
        assert_eq!(begun["action"], json!(PATCH_ACTION));
        assert_eq!(begun["asset_id"], asset);
        assert_eq!(begun["base_revision"], json!(0));
        assert_eq!(begun["draft_revision"], json!(0));
        assert_eq!(begun["fields"], json!({}));
        assert_eq!(begun["conflicted"], json!(false));
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["draft"],
            begun,
            "the session reports the open draft"
        );

        // Every set validates and merges; the draft revision counts the steps of the gesture.
        let set = ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"red": 10.0}}),
        );
        assert_eq!(set["fields"], json!({"red": 10.0}));
        assert_eq!(set["draft_revision"], json!(1));
        let set = ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"red": 20.0}}),
        );
        assert_eq!(set["fields"], json!({"red": 20.0}));
        assert_eq!(set["draft_revision"], json!(2));
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "draft.read",
                json!({"draft_id": draft_id})
            ),
            set
        );

        // Nothing is committed while the draft is open.
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "asset.state",
                json!({"asset_id": asset})
            )["revision"],
            json!(0)
        );
        assert_eq!(
            described(&mut service, &mut session, &asset)["layers"],
            json!([])
        );

        // A sample of the draft shows what committing would produce; the stored stack does not.
        let drafted = ok(
            &mut service,
            &mut session,
            "render.sample",
            json!({"asset_id": asset, "x": 0, "y": 0, "draft_id": draft_id}),
        );
        assert_eq!(
            drafted["draft"],
            json!({"draft_id": draft_id, "draft_revision": 2})
        );
        let stored = ok(
            &mut service,
            &mut session,
            "render.sample",
            json!({"asset_id": asset, "x": 0, "y": 0}),
        );
        assert_ne!(stored["rgba"], drafted["rgba"]);
        assert_eq!(stored["draft"], json!(null));

        let committed = ok(
            &mut service,
            &mut session,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(0, "gesture")}),
        );
        assert_eq!(committed["outcome"], json!("applied"));
        assert_eq!(committed["revision"], json!(1));
        assert_eq!(
            entry_of(&mut service, &mut session, &asset, &committed)["label"],
            json!("Patch red 20")
        );
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["draft"],
            json!(null),
            "committing ends the draft"
        );
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "render.sample",
                json!({"asset_id": asset, "x": 0, "y": 0})
            )["rgba"],
            drafted["rgba"],
            "the committed stack now produces what the draft previewed"
        );
        let error = call(
            &mut service,
            &mut session,
            "draft.read",
            json!({"draft_id": draft_id}),
        )
        .error
        .expect("the draft has ended");
        assert_eq!(error.code, "validation");
        assert!(error.message.contains("unknown draft"), "{}", error.message);
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// A draft is refused up front wherever its commit would be for what the photo is, in the
    /// commit's words: a RAW development at `draft.begin` on a JPEG, and Basic's Temperature at the
    /// `draft.set` that sets it on a RAW photo's global target, which leaves the draft as it was.
    /// The same field through a mask is Basic's relative white balance, and drafts.
    #[test]
    fn a_draft_is_refused_where_its_commit_would_be_for_the_photos_kind() {
        let catalog = std::env::temp_dir().join(format!(
            "luxforge-methods-draft-kind-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&catalog);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();
        let asset = service.import(&fixture()).unwrap().asset.id;
        let refusal = |response: ApiResponse| {
            let error = response.error.expect("refused");
            (error.code, error.message)
        };

        let committed = refusal(call(
            &mut service,
            &mut session,
            "edit.set-raw",
            json!({"asset_id": asset, "mutation": mutation_json(0, "raw"), "temperature": 5000.0}),
        ));
        assert_eq!(
            committed,
            (
                "validation".to_owned(),
                "RAW does not apply to a JPEG photo".to_owned()
            )
        );
        let begun = call(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": "set-raw"}),
        );
        assert_eq!(refusal(begun), committed);
        assert!(session.draft.is_none(), "no draft opened");

        // A mask made while the photo is a JPEG, then the row recast as a RAW photo's.
        ok(
            &mut service,
            &mut session,
            "mask.create-linear",
            json!({"asset_id": asset, "mutation": mutation_json(0, "mask"),
                   "x0": 0.0, "y0": 0.0, "x1": 0.0, "y1": 1.0}),
        );
        let state = service.state(&asset).unwrap();
        let mask = state.current_entry.snapshot.recipe.masks[0].id.clone();
        drop(service);
        crate::editor::recast_as_raw(&catalog, &asset);
        let mut service = EditorService::open(&catalog).unwrap();
        let mut session = ClientSession::default();

        let committed = refusal(call(
            &mut service,
            &mut session,
            "edit.set-basic",
            json!({"asset_id": asset, "mutation": mutation_json(state.revision, "wb"),
                   "temperature": 20.0}),
        ));
        assert_eq!(
            committed,
            (
                "validation".to_owned(),
                "on a RAW photo, Temperature is the source development's: set-raw temperature (K)"
                    .to_owned()
            )
        );
        let begun = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": "set-basic"}),
        );
        let draft_id = begun["draft_id"].clone();
        ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"exposure": 0.5}}),
        );
        let set = call(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"exposure": 1.0, "temperature": 20.0}}),
        );
        assert_eq!(refusal(set), committed);
        let read = ok(
            &mut service,
            &mut session,
            "draft.read",
            json!({"draft_id": draft_id}),
        );
        assert_eq!(read["fields"], json!({"exposure": 0.5}), "nothing merged");
        assert_eq!(read["draft_revision"], json!(1));
        ok(
            &mut service,
            &mut session,
            "draft.cancel",
            json!({"draft_id": draft_id}),
        );

        let masked = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": "set-basic", "mask": mask}),
        );
        let set = ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": masked["draft_id"], "fields": {"temperature": 20.0}}),
        );
        assert_eq!(set["fields"], json!({"temperature": 20.0}));
        ok(
            &mut service,
            &mut session,
            "draft.cancel",
            json!({"draft_id": masked["draft_id"]}),
        );
        ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": "set-raw"}),
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    /// A draft over an ordinary, non-patch action whose one parameter is the whole request: the
    /// gesture a desktop slider of such a control makes. `draft.set` validates the one field,
    /// `draft_recipe` plans the drafted action against the stored stack without persisting it, and
    /// `draft.commit` applies it as exactly one history entry. No module is named by the draft
    /// machinery; the registered transform action is used here because it declares exactly
    /// one parameter, which is the shape the rule turns on.
    #[test]
    fn a_draft_over_a_single_parameter_action_previews_and_commits_one_entry() {
        let (mut service, catalog, asset) = patched("draft-single");
        let mut session = ClientSession::default();
        let single = service
            .registry()
            .action("transform")
            .expect("the transform action is registered")
            .1
            .clone();
        assert!(!single.patch, "the action under test is not a field patch");
        assert_eq!(
            single.parameters.len(),
            1,
            "its one parameter is the whole request"
        );
        let asset_id: AssetId = serde_json::from_value(asset.clone()).expect("the asset id");

        let begun = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": single.id}),
        );
        let draft_id = begun["draft_id"].clone();
        assert_eq!(begun["fields"], json!({}));
        assert_eq!(begun["base_revision"], json!(0));

        let set = ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {single.parameters[0].name.clone(): "rotate-right"}}),
        );
        assert_eq!(set["fields"], json!({"transform": "rotate-right"}));
        assert_eq!(set["draft_revision"], json!(1));

        // The preview: the recipe the open draft would produce, planned and never persisted.
        let held = session.draft.clone().expect("the open draft");
        let (drafted, _) = service
            .draft_recipe(&asset_id, &held)
            .expect("the drafted recipe");
        assert_eq!(
            drafted.layers.len(),
            1,
            "the drafted recipe carries the action's own layer: {drafted:?}"
        );
        assert_eq!(
            described(&mut service, &mut session, &asset)["layers"],
            json!([]),
            "and the stored stack still holds nothing"
        );

        let committed = ok(
            &mut service,
            &mut session,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(0, "single")}),
        );
        assert_eq!(committed["outcome"], json!("applied"));
        assert_eq!(committed["revision"], json!(1));
        assert_eq!(
            described(&mut service, &mut session, &asset)["layers"]
                .as_array()
                .expect("the committed layers")
                .len(),
            1,
            "one gesture is one entry and one layer"
        );
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["draft"],
            json!(null),
            "committing ends the draft"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn a_draft_is_refused_while_one_is_open_or_a_historical_entry_is_previewed() {
        let (mut service, catalog, asset) = patched("draft-refused");
        let mut session = ClientSession::default();
        let original = ok(
            &mut service,
            &mut session,
            "asset.state",
            json!({"asset_id": asset}),
        )["current_entry"]["id"]
            .clone();
        let unknown = call(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": "set-nothing"}),
        )
        .error
        .expect("an unknown action cannot be drafted");
        assert_eq!(unknown.code, "validation");
        assert!(unknown.message.contains("unknown action set-nothing"));

        let begun = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        );
        let draft_id = begun["draft_id"].clone();
        let second = call(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )
        .error
        .expect("one draft per client");
        assert_eq!(second.code, "conflict");
        assert!(
            second.message.contains("already holds draft"),
            "{}",
            second.message
        );
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "draft.cancel",
                json!({"draft_id": draft_id})
            ),
            json!({"cancelled": true})
        );
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["draft"],
            json!(null),
            "cancelling ends the draft and commits nothing"
        );
        assert_eq!(
            ok(
                &mut service,
                &mut session,
                "asset.state",
                json!({"asset_id": asset})
            )["revision"],
            json!(0)
        );
        assert_eq!(
            call(
                &mut service,
                &mut session,
                "draft.cancel",
                json!({"draft_id": draft_id})
            )
            .error
            .expect("the draft is gone")
            .code,
            "validation"
        );

        // A historical preview is read-only, so no gesture may start there.
        ok(
            &mut service,
            &mut session,
            &patch_method(),
            json!({"asset_id": asset, "mutation": mutation_json(0, "one"), "red": 5.0}),
        );
        ok(
            &mut service,
            &mut session,
            "preview.select",
            json!({"asset_id": asset, "entry_id": original}),
        );
        let previewing = call(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )
        .error
        .expect("a historical preview cannot be edited");
        assert_eq!(previewing.code, "validation");
        assert!(
            previewing.message.contains("return to current"),
            "{}",
            previewing.message
        );
        ok(
            &mut service,
            &mut session,
            "preview.return-current",
            json!({}),
        );
        assert!(
            ok(
                &mut service,
                &mut session,
                "draft.begin",
                json!({"asset_id": asset, "action": PATCH_ACTION})
            )["draft_id"]
                .is_string(),
            "returning to current allows the gesture again"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn an_invalid_field_leaves_the_draft_exactly_as_it_was() {
        let (mut service, catalog, asset) = patched("draft-invalid");
        let mut session = ClientSession::default();
        let draft_id = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )["draft_id"]
            .clone();
        let good = ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"red": 10.0}}),
        );
        for (case, fields, fragment) in [
            (
                "unknown field",
                json!({"blue": 1.0}),
                "unknown parameter blue",
            ),
            (
                "out of range",
                json!({"red": 300.0}),
                "parameter red must be a number within 0..=255",
            ),
            (
                "not finite",
                json!({"red": f64::NAN}),
                "parameter red must be a number",
            ),
            (
                "wrong kind",
                json!({"red": "10"}),
                "parameter red must be a number",
            ),
            (
                // One bad field rejects the whole request: a draft never half-applies a set.
                "a good field beside a bad one",
                json!({"green": 5.0, "blue": 1.0}),
                "unknown parameter blue",
            ),
        ] {
            let error = call(
                &mut service,
                &mut session,
                "draft.set",
                json!({"draft_id": draft_id, "fields": fields}),
            )
            .error
            .unwrap_or_else(|| panic!("{case} must be refused"));
            assert_eq!(error.code, "validation", "{case}");
            assert!(
                error.message.contains(fragment),
                "{case}: {}",
                error.message
            );
            assert_eq!(
                ok(
                    &mut service,
                    &mut session,
                    "draft.read",
                    json!({"draft_id": draft_id})
                ),
                good,
                "{case} changed the draft"
            );
        }
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn a_gesture_that_returns_to_its_start_commits_nothing_and_ends_the_draft() {
        let (mut service, catalog, asset) = patched("draft-noop");
        let mut session = ClientSession::default();
        ok(
            &mut service,
            &mut session,
            &patch_method(),
            json!({"asset_id": asset, "mutation": mutation_json(0, "start"), "red": 10.0}),
        );
        let entries = |service: &mut EditorService, session: &mut ClientSession| -> usize {
            ok(service, session, "history.list", json!({"asset_id": asset}))["entries"]
                .as_array()
                .expect("the history page")
                .len()
        };
        let before = entries(&mut service, &mut session);
        let draft_id = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )["draft_id"]
            .clone();
        for value in [30.0, 10.0] {
            ok(
                &mut service,
                &mut session,
                "draft.set",
                json!({"draft_id": draft_id, "fields": {"red": value}}),
            );
        }
        let committed = ok(
            &mut service,
            &mut session,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(1, "return")}),
        );
        assert_eq!(committed["outcome"], json!("no-op"));
        assert_eq!(committed["revision"], json!(1));
        assert_eq!(committed["created_entry_id"], json!(null));
        assert_eq!(entries(&mut service, &mut session), before, "no new entry");
        assert_eq!(
            ok(&mut service, &mut session, "session.state", json!({}))["draft"],
            json!(null),
            "a no-op ends the gesture like any other commit"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn an_external_commit_conflicts_a_draft_and_reapply_keeps_only_this_clients_fields() {
        let (mut service, catalog, asset) = patched("draft-conflict");
        let mut editor = ClientSession::default();
        let mut agent = ClientSession::default();
        let draft_id = ok(
            &mut service,
            &mut editor,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )["draft_id"]
            .clone();
        ok(
            &mut service,
            &mut editor,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"red": 40.0}}),
        );
        // Another client changes a field this gesture never touched.
        ok(
            &mut service,
            &mut agent,
            &patch_method(),
            json!({"asset_id": asset, "mutation": mutation_json(0, "agent"), "green": 60.0}),
        );
        assert!(
            agent.draft.is_none() && editor.draft.is_some(),
            "two clients' drafts never interact"
        );

        let read = ok(
            &mut service,
            &mut editor,
            "draft.read",
            json!({"draft_id": draft_id}),
        );
        assert_eq!(read["conflicted"], json!(true));
        assert_eq!(read["base_revision"], json!(0));
        assert_eq!(
            ok(&mut service, &mut editor, "session.state", json!({}))["draft"]["conflicted"],
            json!(true),
            "the session reports the conflict without any notification path"
        );
        let refused = call(
            &mut service,
            &mut editor,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(0, "editor")}),
        )
        .error
        .expect("a conflicted draft cannot commit");
        assert_eq!(refused.code, "conflict");
        assert_eq!(
            ok(
                &mut service,
                &mut editor,
                "draft.read",
                json!({"draft_id": draft_id})
            )["fields"],
            json!({"red": 40.0}),
            "the refused draft is kept with its settings"
        );

        let reapplied = ok(
            &mut service,
            &mut editor,
            "draft.reapply",
            json!({"draft_id": draft_id}),
        );
        assert_eq!(reapplied["conflicted"], json!(false));
        assert_eq!(reapplied["base_revision"], json!(1));
        assert_eq!(
            reapplied["fields"],
            json!({"red": 40.0}),
            "reapply keeps only the fields this client set"
        );
        let committed = ok(
            &mut service,
            &mut editor,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(1, "editor")}),
        );
        assert_eq!(committed["outcome"], json!("applied"));
        assert_eq!(
            described(&mut service, &mut editor, &asset)["layers"][0]["values"],
            json!({"red": 40.0, "green": 60.0}),
            "the other client's field survives this client's commit"
        );
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }

    #[test]
    fn a_draft_commit_checks_the_expected_revision_and_a_retried_request_is_deduplicated() {
        let (mut service, catalog, asset) = patched("draft-revision");
        let mut session = ClientSession::default();
        let draft_id = ok(
            &mut service,
            &mut session,
            "draft.begin",
            json!({"asset_id": asset, "action": PATCH_ACTION}),
        )["draft_id"]
            .clone();
        ok(
            &mut service,
            &mut session,
            "draft.set",
            json!({"draft_id": draft_id, "fields": {"red": 10.0}}),
        );
        let stale = call(
            &mut service,
            &mut session,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(1, "stale")}),
        )
        .error
        .expect("the envelope must name the revision the draft was based on");
        assert_eq!(stale.code, "conflict");
        assert!(
            stale.message.contains("based on revision 0"),
            "{}",
            stale.message
        );
        assert!(
            session.draft.is_some(),
            "a refused commit keeps the gesture alive"
        );
        let committed = ok(
            &mut service,
            &mut session,
            "draft.commit",
            json!({"draft_id": draft_id, "mutation": mutation_json(0, "gesture")}),
        );
        assert_eq!(committed["outcome"], json!("applied"));

        // The commit is an ordinary action underneath, so retrying the identical request returns
        // the original result and writes no second entry.
        let retried = ok(
            &mut service,
            &mut session,
            &patch_method(),
            json!({"asset_id": asset, "mutation": mutation_json(0, "gesture"), "red": 10.0}),
        );
        assert_eq!(retried["deduplicated"], json!(true));
        assert_eq!(retried["current_entry_id"], committed["current_entry_id"]);
        assert_eq!(retried["revision"], committed["revision"]);
        let reused = call(
            &mut service,
            &mut session,
            &patch_method(),
            json!({"asset_id": asset, "mutation": mutation_json(0, "gesture"), "red": 11.0}),
        )
        .error
        .expect("the same request id with different input is a conflict");
        assert_eq!(reused.code, "conflict");
        drop(service);
        std::fs::remove_file(catalog).unwrap();
    }
}
#[cfg(test)]
#[path = "markers_tests.rs"]
mod markers_tests;
#[cfg(test)]
#[path = "usage_coverage_tests.rs"]
mod usage_coverage_tests;

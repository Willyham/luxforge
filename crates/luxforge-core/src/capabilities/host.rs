//! The capability host the catalog owner holds: where settings, grants and resources live, which
//! secret store holds credentials, and the operations the owner-answered `module.*` methods call
//! over all of them and over the capability jobs in the owner's one job table (`crate::jobs`),
//! which each operation that touches jobs is handed. The method table in `api::methods` names each
//! method, parses its parameters, declared beside the operation, and calls one of these operations;
//! nothing here dispatches by method name. Every call is a short file, stat or secret-store
//! attribute call; nothing hashes, downloads, loads module state or reads a secret's data on the
//! owner. That work is queued on a lane, whose result comes
//! back into the owner's channel. See `docs/design/module-capabilities.md`.
//!
//! This file holds the host itself, the settings methods, capability job cancels and `module.status`;
//! [`permissions`], [`resources`] and [`tasks`] hold the other methods over the same
//! [`CapabilityHost`].
use super::{
    descriptor::{CapabilityKind, SettingDescriptor},
    endpoint::{Endpoint, parse_endpoint},
    grants::{Grant, GrantKind, GrantScope, GrantsStore, PermissionCounts},
    read::ModuleReads,
    resources::{DEFAULT_RESOURCE_QUOTA_BYTES, ResourceStore},
    runtime::Runtime,
    secrets::{SecretStore, SecretValue, UnavailableSecretStore},
    settings::{
        CLEAR_SECRET, CREATE_PROFILE, FieldRead, REMOVE_PROFILE, RESET, SET, SET_SECRET,
        SettingsRead, SettingsStore, SettingsWrite, WriteOutcome,
    },
    transport::{Transport, UnavailableTransport},
};
use crate::{
    AssetId, EditorService, Error, JobId, ModuleDescriptor, ModuleRegistry, ParameterKind,
    api::{Origin, announce_once, params::host_params},
    jobs::{CANCELLED, Cancelled, JobError, JobKind, JobRecord, JobStatus, Jobs},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

mod permissions;
mod queries;
mod resources;
mod runtime;
mod setups;
mod tasks;

pub(crate) use permissions::{DenyParams, GrantParams, PermissionList, RevokeParams};
pub(crate) use queries::WorkerQuery;
pub(crate) use resources::{InstallParams, ResourceParams};
pub(crate) use runtime::{LoadParams, UnloadParams};
pub use setups::INSTALL_SETUP;
pub(crate) use setups::SetupInstallParams;
pub use tasks::TASK_PREFIX;
pub(crate) use tasks::locked;

/// A module's capability status.
pub const STATUS: &str = "module.status";

/// Why grants are revoked when something they depend on changes.
pub(crate) const ENDPOINT_CHANGED: &str = "endpoint changed";
pub(crate) const PROFILE_REMOVED: &str = "profile removed";
pub(crate) const SETTINGS_RESET: &str = "settings reset";

/// Where the host keeps what it owns for modules, and the secure store and network transport it
/// uses. The desktop and `luxforge-json` give it `luxforge-net`'s Keychain store and transport.
/// Tests and evidence runs point every directory at an isolated location and pass an in-memory
/// secret store, and the core's own tests an in-memory transport, so they never touch the person's
/// configuration, login keychain or network.
#[derive(Clone)]
pub struct HostConfig {
    /// Small host preferences outside any catalog, normally the application configuration root.
    pub preferences_dir: Option<PathBuf>,
    /// The directory that holds `settings.json` and `grants.json`, normally `<config>/modules`.
    /// `None` refuses every settings and permission method with `not-ready`. Nothing is created
    /// until the first write.
    pub config_dir: Option<PathBuf>,
    /// The directory managed resources are installed under, normally `<data>/modules/resources`.
    /// `None` refuses installs and removals with `not-ready`. Nothing is created until an install.
    pub resource_dir: Option<PathBuf>,
    pub secrets: Arc<dyn SecretStore>,
    /// How downloads and task requests reach the network. Every capability job shares it, on its
    /// lane; nothing calls it at start.
    pub transport: Arc<dyn Transport>,
    /// The storage every module's installed resources may take together.
    pub resource_quota_bytes: u64,
    /// This machine's physical memory, which a resource's `min_memory_bytes` is checked against:
    /// the desktop and `luxforge-json` read it from the operating system, and tests set their
    /// own. `None` when the host cannot tell, which checks no minimum.
    pub machine_memory_bytes: Option<u64>,
    /// The local model runtime `local-runtime` capabilities load their models through
    /// ([`crate::inference`]): a native runtime crate's in the desktop and `luxforge-json`, the
    /// deterministic fake ([`crate::inference::fake::FakeInference`]) in developer runs and tests.
    /// `None` runs no local inference: `module.runtime.load` and every task that uses a
    /// `local-runtime` capability answer `not-ready`. Nothing opens a model at start.
    pub inference: Option<Arc<dyn crate::inference::InferenceRuntime>>,
    /// How long a loaded model may go unused before the host releases it
    /// ([`super::runtime::RUNTIME_IDLE_UNLOAD`] by default).
    pub runtime_idle: std::time::Duration,
    /// The most resident bytes the loaded models may declare together
    /// ([`super::runtime::DEFAULT_RUNTIME_BUDGET_BYTES`] by default).
    pub runtime_budget_bytes: u64,
    /// What the desktop's launch resolved for each launch flag, which `flags.list` reports as
    /// `active`. Any other host resolves none.
    pub launch_flags: crate::flags::LaunchFlags,
    /// Which renderer draws the host's picture, which every client's session reports until the
    /// host reports another ([`crate::OwnerHandle::report_renderer`]): the desktop's launch says
    /// what it knows before its window opens; a host that draws nothing keeps the reference with
    /// no reason ([`crate::Renderer::headless`]).
    pub renderer: crate::Renderer,
    /// The host's GPU provider of the tile contract ([`crate::tiles`]), which the export lane
    /// streams every export through: the desktop's GPU tile worker. `None` for a host without
    /// one, such as `luxforge-json`, whose owner holds the reference renderer's service instead
    /// ([`crate::tiles::ReferenceTiles`]), so every export there is the reference renderer's.
    pub tiles: Option<Arc<dyn crate::tiles::TileService>>,
    /// The process-wide usage statistics collector the owner's producers record into
    /// (`docs/design/usage-statistics.md`). The desktop shares one with its own GUI-local
    /// producers and its statistics supervisor, which alone starts and stops it; every other host
    /// keeps the default, a collector that is never started, so every producer records nothing.
    pub usage: Arc<crate::usage::Collector>,
    /// The process-wide usage statistics consent runtime ([`crate::usage::consent::Usage`]), shared
    /// by every catalog owner of the process: its eligibility, collection gate and consented
    /// identity. Its consent record is read from and written to `preferences.json` under
    /// [`Self::preferences_dir`]. Every host but an eligible desktop or an explicit test host
    /// passes a headless one, which is never eligible.
    pub usage_consent: Arc<crate::usage::consent::Usage>,
    /// The platform's update mechanism ([`crate::update::UpdatePort`]), which `update.*` commands
    /// drive: the desktop's Sparkle or payload updater in a release build, or an
    /// [`crate::update::UnavailablePort`] naming why a desktop must not update itself, such as a
    /// development build's `development-build`. `None`, a host without a desktop such as
    /// `luxforge-json`, reports `unavailable` with the reason `headless`. Nothing is checked unless
    /// a port is given.
    pub updates: Option<Arc<dyn crate::update::UpdatePort>>,
    /// The installed external modules' store, the engine that checks a package's component, and
    /// what this launch read from the store ([`crate::module_store`]): the desktop and
    /// `luxforge-json` give theirs under the data root. The default has no store, so every
    /// lifecycle write is refused `not-ready`.
    pub modules: crate::module_store::ModuleHost,
    /// The folder Develop copies picks from cameras and cards into while the person has chosen
    /// none (the `originals_folder` preference): the desktop and `luxforge-json` give the Pictures
    /// folder's `Luxforge`, or `originals` under an explicit data root or evidence directory, and
    /// tests a folder of their own, so no automated run writes into the person's pictures. `None` refuses a copying
    /// Develop with `not-ready` until the preference names a folder.
    pub originals_default: Option<PathBuf>,
    /// How much room the volume that holds a folder has, which a copying Develop checks before
    /// its first copy: the platform's own figure everywhere but in a test that sets one.
    pub free_space: FreeSpace,
    /// The connected cameras and phones (`docs/design/connected-cameras.md`): `None` is the
    /// platform's, which is asked for only once the `sources.devices` flag is on, since asking
    /// starts its browsing. A test gives a scripted port.
    pub devices: Option<Arc<dyn luxforge_devices::DevicePort>>,
}

/// The bytes free on the file system that holds a path ([`HostConfig::free_space`]).
pub type FreeSpace = Arc<dyn Fn(&std::path::Path) -> std::io::Result<u64> + Send + Sync>;

impl HostConfig {
    /// No directories, no secure store, no transport and no GPU provider: every settings,
    /// permission and resource method, and every request, reports `not-ready`, and every export is
    /// the reference renderer's.
    pub fn unconfigured() -> Self {
        Self {
            preferences_dir: None,
            config_dir: None,
            resource_dir: None,
            secrets: Arc::new(UnavailableSecretStore::new("no secure store is configured")),
            transport: Arc::new(UnavailableTransport::new(
                "no network transport is configured",
            )),
            resource_quota_bytes: DEFAULT_RESOURCE_QUOTA_BYTES,
            machine_memory_bytes: None,
            inference: None,
            runtime_idle: super::runtime::RUNTIME_IDLE_UNLOAD,
            runtime_budget_bytes: super::runtime::DEFAULT_RUNTIME_BUDGET_BYTES,
            launch_flags: Default::default(),
            renderer: crate::Renderer::headless(),
            tiles: None,
            usage: Arc::new(crate::usage::Collector::new()),
            usage_consent: Arc::new(crate::usage::consent::Usage::headless()),
            updates: None,
            modules: crate::module_store::ModuleHost::default(),
            originals_default: None,
            free_space: Arc::new(luxforge_watch::free_space),
            devices: None,
        }
    }
}

/// This machine's installed memory as the operating system reports it, for
/// [`HostConfig::machine_memory_bytes`]: one system call or file read, `None` where the platform
/// does not say.
pub fn installed_memory_bytes() -> Option<u64> {
    luxforge_process::system_info::installed_memory_bytes()
}

impl std::fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostConfig")
            .field("preferences_dir", &self.preferences_dir)
            .field("config_dir", &self.config_dir)
            .field("resource_dir", &self.resource_dir)
            .field("secrets", &self.secrets.name())
            .field("transport", &self.transport)
            .field("resource_quota_bytes", &self.resource_quota_bytes)
            .field("machine_memory_bytes", &self.machine_memory_bytes)
            .field("inference", &self.inference)
            .field("runtime_idle", &self.runtime_idle)
            .field("runtime_budget_bytes", &self.runtime_budget_bytes)
            .field("launch_flags", &self.launch_flags)
            .field("renderer", &self.renderer)
            .field("tiles", &self.tiles.as_ref().map(|tiles| tiles.status()))
            .field("usage", &self.usage.gate().current().is_some())
            .field("usage_consent", &self.usage_consent)
            .field(
                "updates",
                &self.updates.as_ref().map(|port| port.status().updater),
            )
            .field("modules", &self.modules)
            .field("originals_default", &self.originals_default)
            .field("devices", &self.devices.is_some())
            .finish()
    }
}

fn encode(value: impl serde::Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|error| Error::internal(error.to_string()))
}

host_params! {
    /// `module.settings.read`, `module.status` and `module.resource.list`.
    pub(crate) struct ModuleParams {
        module_id: String = name(),
    }
}

host_params! {
    pub(crate) struct SetParams {
        module_id: String = name(),
        values: Map<String, Value> = json("{field: value}: the setting fields to set, each checked against its declaration"),
        mutation: Mutation,
        profile_id: Option<String> = name().notes("the profile whose fields to set; default the module's own fields"),
    }
}

host_params! {
    /// `set-secret`. Its value is read by [`SecretParam`], which never echoes it.
    pub(crate) struct SetSecretParams {
        module_id: String = name(),
        setting: String = name(),
        value: SecretParam = secret(),
        mutation: Mutation,
        profile_id: Option<String> = name().notes("the profile whose secret to set; default the module's own"),
    }
}

host_params! {
    pub(crate) struct ClearSecretParams {
        module_id: String = name(),
        setting: String = name(),
        mutation: Mutation,
        profile_id: Option<String> = name().notes("the profile whose secret to clear; default the module's own"),
    }
}

host_params! {
    pub(crate) struct ResetParams {
        module_id: String = name(),
        mutation: Mutation,
    }
}

host_params! {
    pub(crate) struct CreateProfileParams {
        module_id: String = name(),
        adapter: String = name(),
        label: String = string(super::settings::MAX_PROFILE_LABEL).notes("non-empty after trimming"),
        mutation: Mutation,
    }
}

host_params! {
    pub(crate) struct RemoveProfileParams {
        module_id: String = name(),
        profile_id: String = name(),
        mutation: Mutation,
    }
}

/// The `value` of a `set-secret` request, moved straight into a [`SecretValue`]. A malformed one is
/// refused without echoing it, which serde's own message for a wrong type would do.
pub(crate) struct SecretParam(SecretValue);

impl<'de> Deserialize<'de> for SecretParam {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Secret;
        fn refused<E: serde::de::Error>() -> E {
            E::custom("value must be a string")
        }
        impl<'de> serde::de::Visitor<'de> for Secret {
            type Value = SecretParam;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<SecretParam, E> {
                Ok(SecretParam(SecretValue::new(value.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<SecretParam, E> {
                Ok(SecretParam(SecretValue::new(value)))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<SecretParam, E> {
                Err(refused())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                _: A,
            ) -> Result<SecretParam, A::Error> {
                Err(refused())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                _: A,
            ) -> Result<SecretParam, A::Error> {
                Err(refused())
            }
        }
        deserializer.deserialize_any(Secret)
    }
}

/// What an unmet requirement of a task names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RequirementKind {
    /// A managed resource the task reads is not installed.
    Resource,
    /// The profile the task sends through is not ready.
    Profile,
    /// A `local-runtime` capability the task uses has no local inference runtime on this host.
    Runtime,
    /// A flag that gates the task is off ([`crate::TaskNeeds::flags`]).
    Flag,
    /// A query needs an analysis of the photograph as it is now, which the task its `id` names
    /// computes.
    Analysis,
}

impl RequirementKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Resource => "resource",
            Self::Profile => "profile",
            Self::Runtime => "runtime",
            Self::Flag => "flag",
            Self::Analysis => "analysis",
        }
    }
}

/// One unmet requirement of a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Requirement {
    pub kind: RequirementKind,
    /// The resource or profile identity.
    pub id: String,
    /// The resource's state for a resource ([`ResourceState::name`]); the profile's status for a
    /// profile ([`ProfileStatus::name`]).
    ///
    /// [`ResourceState::name`]: super::resources::ResourceState::name
    /// [`ProfileStatus::name`]: super::settings::ProfileStatus::name
    pub state: String,
}

/// The owner's capability state: the configuration, the stores over its directories and what
/// each live task reports back. Its jobs are records in the owner's one job table, run on that
/// table's `transfer` and `module` lanes.
pub(crate) struct CapabilityHost {
    pub(crate) preferences: crate::preferences::PreferenceStore,
    /// The theme library, `themes.json` beside the preferences.
    pub(crate) themes: crate::theme::ThemeStore,
    config: HostConfig,
    settings: Option<SettingsStore>,
    grants: Option<GrantsStore>,
    resources: Option<ResourceStore>,
    /// Which resources are installed, as their markers were last read.
    installed: resources::InstalledMemo,
    transport: Arc<dyn Transport>,
    /// Queued and running tasks, at most one lane's worth.
    tasks: HashMap<JobId, tasks::TaskRun>,
    /// The models `local-runtime` capabilities hold loaded between tasks.
    runtime: Runtime,
    /// The admission of tasks' stage readers.
    reads: Arc<ModuleReads>,
    /// What modules' analysis tasks computed, shared with every task and worker query.
    analysis: Arc<super::analysis::AnalysisCache>,
    /// The worker that answers modules' worker queries, started by the first.
    queries: queries::QueryWorker,
    permissions: super::permission_watch::PermissionObserver,
}

impl CapabilityHost {
    /// The originals folder nobody chose ([`HostConfig::originals_default`]).
    pub(crate) fn originals_default(&self) -> Option<&std::path::Path> {
        self.config.originals_default.as_deref()
    }

    /// How much room a folder's volume has ([`HostConfig::free_space`]).
    pub(crate) fn free_space(&self) -> FreeSpace {
        self.config.free_space.clone()
    }

    /// The folder a copying Develop copies into now: the person's choice, else the host's
    /// default. `not-ready` when there is neither.
    pub(crate) fn originals_folder(&self) -> Result<PathBuf, Error> {
        match self.preferences.read()?.originals_folder {
            Some(chosen) => Ok(chosen),
            None => self.config.originals_default.clone().ok_or_else(|| {
                Error::not_ready(
                    "no originals folder is set: preferences.set originals_folder names the \
                     folder picks from cameras and cards are copied to",
                )
            }),
        }
    }

    pub(crate) fn new(config: HostConfig) -> Self {
        let runtime = Runtime::new(
            config.inference.clone(),
            config.runtime_idle,
            config.runtime_budget_bytes,
        );
        let queries = queries::QueryWorker::default();
        // A release of a module's models, on whichever thread (an idle unload on the owner's loop,
        // the memory signal from the desktop), stops the query worker that served it.
        runtime.on_release({
            let queries = queries.clone();
            Arc::new(move |modules: &[String]| queries.released(modules))
        });
        Self {
            preferences: crate::preferences::PreferenceStore::new(config.preferences_dir.clone()),
            themes: crate::theme::ThemeStore::new(config.preferences_dir.clone()),
            settings: config.config_dir.clone().map(SettingsStore::new),
            grants: config.config_dir.clone().map(GrantsStore::new),
            resources: config.resource_dir.clone().map(ResourceStore::new),
            installed: resources::InstalledMemo::default(),
            transport: config.transport.clone(),
            tasks: HashMap::new(),
            runtime,
            reads: Arc::default(),
            analysis: Arc::default(),
            queries,
            permissions: super::permission_watch::PermissionObserver::new(
                config.config_dir.clone(),
            ),
            config,
        }
    }

    pub(crate) fn set_permission_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.permissions.set_wake(wake);
    }

    /// Drain retained invalidations on every owner turn. A full owner channel cannot lose them.
    pub(crate) fn reconcile_permissions(&mut self, jobs: &mut Jobs, announce: &mut Vec<Origin>) {
        for job_id in self.permissions.take_invalidated() {
            let origin = jobs.origin(&job_id).cloned();
            self.cancel_job(
                jobs,
                &job_id,
                crate::jobs::PERMISSION_REVOKED,
                origin.as_ref(),
                announce,
            );
        }
    }

    /// The resident set of `local-runtime` models, which the owner's handle shares for the host's
    /// memory signal.
    pub(crate) fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// What the desktop's launch resolved for each launch flag.
    pub(crate) fn launch_flags(&self) -> &crate::flags::LaunchFlags {
        &self.config.launch_flags
    }

    /// Whether connected cameras and phones are sources now (the `sources.devices` flag).
    pub(crate) fn devices_on(&self) -> bool {
        crate::flags::live_toggle(
            &self.preferences,
            self.launch_flags(),
            crate::flags::SOURCES_DEVICES,
        )
    }

    /// The device port ([`HostConfig::devices`]): the host's, else the platform's, whose first
    /// use starts its browsing. Only asked for while [`Self::devices_on`].
    pub(crate) fn device_port(&self) -> Arc<dyn luxforge_devices::DevicePort> {
        self.config
            .devices
            .clone()
            .unwrap_or_else(luxforge_devices::platform)
    }

    /// The installed external modules' store, engine and launch record ([`HostConfig::modules`]).
    pub(crate) fn modules(&self) -> &crate::module_store::ModuleHost {
        &self.config.modules
    }

    /// The process-wide usage statistics consent runtime ([`HostConfig::usage_consent`]).
    pub(crate) fn usage_consent(&self) -> &crate::usage::consent::Usage {
        &self.config.usage_consent
    }

    /// The renderer the host said it draws with when it started ([`HostConfig::renderer`]).
    pub(crate) fn launch_renderer(&self) -> crate::Renderer {
        self.config.renderer
    }

    /// The platform's update mechanism, if the host has one ([`HostConfig::updates`]).
    pub(crate) fn updates(&self) -> Option<&Arc<dyn crate::update::UpdatePort>> {
        self.config.updates.as_ref()
    }

    /// The process-wide usage statistics collector ([`HostConfig::usage`]).
    pub(crate) fn usage(&self) -> &Arc<crate::usage::Collector> {
        &self.config.usage
    }

    /// The host's GPU provider of the tile contract, if it has one ([`HostConfig::tiles`]).
    pub(crate) fn tiles(&self) -> Option<Arc<dyn crate::tiles::TileService>> {
        self.config.tiles.clone()
    }

    fn not_configured() -> Error {
        Error::not_ready("no application data directory is configured")
    }

    fn settings(&self) -> Result<&SettingsStore, Error> {
        self.settings.as_ref().ok_or_else(Self::not_configured)
    }

    fn grants(&self) -> Result<&GrantsStore, Error> {
        self.grants.as_ref().ok_or_else(Self::not_configured)
    }

    fn resources(&self) -> Result<&ResourceStore, Error> {
        self.resources.as_ref().ok_or_else(Self::not_configured)
    }

    fn secrets(&self) -> &dyn SecretStore {
        self.config.secrets.as_ref()
    }

    /// A lane finished a job: record it, update the module it belongs to, and announce what
    /// changed under the request that started it. A task's artifacts are recorded in the catalog
    /// first, so a client that reads it succeeded can apply them. A failed install, removal or
    /// task changes nothing a client shows, so it announces nothing.
    pub(crate) fn finished(
        &mut self,
        jobs: &mut Jobs,
        service: &mut EditorService,
        job_id: &JobId,
        result: Result<Value, Error>,
        announce: &mut Vec<Origin>,
    ) {
        let permission = self.permissions.validate_job(job_id);
        let visibly_published = result
            .as_ref()
            .err()
            .and_then(|error| error.data.as_deref())
            .is_some_and(|data| data["published"] == true);
        let visible_install = jobs.kind(job_id) == Some(JobKind::Install) && jobs.published(job_id);
        let result = if visibly_published || visible_install {
            result
        } else {
            permission.and(result)
        };
        let result = self.task_result(jobs, service, job_id, result);
        self.permissions.remove(job_id);
        let Some(done) = jobs.complete(job_id, result) else {
            return;
        };
        // An install or a removal changed what is on disk: the next admission reads its marker.
        if matches!(done.record.kind, JobKind::Install | JobKind::Remove)
            && let (Some(module_id), Some(resource_id)) =
                (&done.record.module_id, &done.record.resource_id)
        {
            self.installed.forget(module_id, resource_id);
        }
        // A finished task publishes no more candidates; a cancelled one's are released. A job the
        // table forgot to make room for this one takes its candidates with it.
        let candidates = service.candidates();
        if done.record.kind == JobKind::Task {
            candidates.finished(job_id, done.record.status == JobStatus::Cancelled);
        }
        candidates.retain(|job_id| jobs.kind(job_id).is_some());
        let changed = done.record.kind != JobKind::Remove
            || done.record.result.as_ref().is_some_and(|value| {
                value["removed"] == true || value["discarded_partial"] == true
            });
        if (done.record.status == JobStatus::Ready && changed
            || (matches!(done.record.kind, JobKind::Install | JobKind::Remove)
                && done
                    .record
                    .error
                    .as_ref()
                    .and_then(|error| error.data.as_ref())
                    .is_some_and(|data| data["published"] == true)))
            && let Some(origin) = &done.origin
        {
            announce_once(announce, origin);
        }
    }

    // Settings.

    /// `module.settings.read`.
    pub(crate) fn read(
        &self,
        registry: &ModuleRegistry,
        request: ModuleParams,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        encode(self.settings()?.read(descriptor, self.secrets())?)
    }

    /// `module.settings.set`.
    pub(crate) fn settings_set(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: SetParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self.settings()?.set(
            descriptor,
            request.profile_id.as_deref(),
            &request.values,
            &request.mutation,
        )?;
        self.settings_written(jobs, descriptor, SET, write, origin, announce)
    }

    /// `module.settings.set-secret`: the value was moved into a [`SecretValue`] as it was parsed.
    pub(crate) fn settings_set_secret(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: SetSecretParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self.settings()?.set_secret(
            descriptor,
            self.secrets(),
            request.profile_id.as_deref(),
            &request.setting,
            &request.value.0,
            &request.mutation,
        )?;
        self.settings_written(jobs, descriptor, SET_SECRET, write, origin, announce)
    }

    /// `module.settings.clear-secret`.
    pub(crate) fn settings_clear_secret(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: ClearSecretParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self.settings()?.clear_secret(
            descriptor,
            self.secrets(),
            request.profile_id.as_deref(),
            &request.setting,
            &request.mutation,
        )?;
        self.settings_written(jobs, descriptor, CLEAR_SECRET, write, origin, announce)
    }

    /// `module.settings.reset`.
    pub(crate) fn settings_reset(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: ResetParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self
            .settings()?
            .reset(descriptor, self.secrets(), &request.mutation)?;
        self.settings_written(jobs, descriptor, RESET, write, origin, announce)
    }

    /// `module.profile.create`.
    pub(crate) fn profile_create(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: CreateProfileParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self.settings()?.create_profile(
            descriptor,
            &request.adapter,
            &request.label,
            &request.mutation,
        )?;
        self.settings_written(jobs, descriptor, CREATE_PROFILE, write, origin, announce)
    }

    /// `module.profile.remove`.
    pub(crate) fn profile_remove(
        &mut self,
        jobs: &mut Jobs,
        registry: &Arc<ModuleRegistry>,
        request: RemoveProfileParams,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let descriptor = module(registry, &request.module_id)?;
        let write = self.settings()?.remove_profile(
            descriptor,
            self.secrets(),
            &request.profile_id,
            &request.mutation,
        )?;
        self.settings_written(jobs, descriptor, REMOVE_PROFILE, write, origin, announce)
    }

    /// Every settings write: apply what a committed one implies for grants, and answer with its
    /// result and the module's settings as they read now. Neither holds a secret. A retry never
    /// gets here: the owner's request table answers it with the first answer.
    fn settings_written(
        &mut self,
        jobs: &mut Jobs,
        descriptor: &ModuleDescriptor,
        method: &str,
        write: SettingsWrite,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Value, Error> {
        let mut value = encode(&write.result)?;
        let mut effect_error = None;
        if write.result.outcome == WriteOutcome::Committed {
            announce_once(announce, origin);
            self.permissions.reconcile();
            self.reconcile_permissions(jobs, announce);
            // The write is committed whatever follows, so a grants file that cannot be updated is
            // reported beside the result rather than as the write's failure. Nothing it leaves
            // behind can be used: a grant names its endpoint origin, which the settings no longer
            // hold.
            match self.after_settings_write(jobs, descriptor, method, &write, origin, announce) {
                Ok(revoked) if revoked.is_empty() => {}
                Ok(revoked) => {
                    value["revoked"] = json!(
                        revoked
                            .iter()
                            .map(|grant| &grant.grant_id)
                            .collect::<Vec<_>>()
                    );
                }
                Err(error) => {
                    value["revocation_error"] = json!(JobError::from(&error));
                    effect_error = Some(error);
                }
            }
        }
        let effect_publication_error = effect_error.filter(|error| {
            error
                .data
                .as_deref()
                .is_some_and(|data| data["published"] == true)
        });
        if let Some(mut error) = write.durability_error.or(effect_publication_error) {
            let data = error.data.get_or_insert_with(|| Box::new(json!({})));
            data["result"] = value;
            return Err(error);
        }
        value["settings"] = encode(self.settings()?.read(descriptor, self.secrets())?)?;
        Ok(value)
    }

    /// What a committed settings write implies. Grants scoped to a value the write replaced or
    /// removed are revoked, and the jobs running under them are cancelled: a profile's remote
    /// grants when its endpoint changes or it is removed, and a reset's remote grants. Download
    /// grants name a pinned resource, not a setting, and survive a reset.
    fn after_settings_write(
        &mut self,
        jobs: &mut Jobs,
        descriptor: &ModuleDescriptor,
        method: &str,
        write: &SettingsWrite,
        origin: &Origin,
        announce: &mut Vec<Origin>,
    ) -> Result<Vec<Grant>, Error> {
        let module_id = descriptor.id.as_str();
        let result = &write.result;
        let Some(grants) = self.grants.clone() else {
            return Ok(Vec::new());
        };
        let Some(settings) = &descriptor.settings else {
            return Ok(Vec::new());
        };
        let remote_of = |profile: &str, grant: &Grant| {
            grant.module_id == module_id
                && matches!(&grant.scope, GrantScope::Remote(scope) if scope.profile_id == profile)
        };
        let selected = |grant: &Grant| match method {
            SET => result.profile_id.as_ref().is_some_and(|profile| {
                result.changed.iter().any(|id| {
                    settings
                        .profiles
                        .as_ref()
                        .and_then(|profiles| profiles.field(id))
                        .is_some_and(SettingDescriptor::is_endpoint)
                }) && remote_of(profile, grant)
            }),
            REMOVE_PROFILE => write
                .removed
                .iter()
                .any(|profile| remote_of(&profile.id, grant)),
            RESET => {
                grant.module_id == module_id && matches!(grant.kind, GrantKind::RemoteImageRequest)
            }
            _ => false,
        };
        let reason = match method {
            SET => ENDPOINT_CHANGED,
            REMOVE_PROFILE => PROFILE_REMOVED,
            _ => SETTINGS_RESET,
        };
        self.permissions.cancel_matching(selected);
        self.reconcile_permissions(jobs, announce);
        let published = grants.revoke_matching_published(selected, reason)?;
        for grant in &published.value {
            self.cancel_dependents_of(jobs, &grant.grant_id, origin, announce);
        }
        published.finish()
    }

    // Jobs.

    /// `job.cancel` of a capability job: any client may, since a capability job belongs to its
    /// module, and the job stops for everyone. A waiting job's removal is the job's own outcome,
    /// announced under the request that started it.
    pub(crate) fn cancel(
        &mut self,
        jobs: &mut Jobs,
        job_id: &JobId,
        announce: &mut Vec<Origin>,
    ) -> Result<(), Error> {
        if jobs.read(job_id).is_none() {
            return Err(Error::validation(format!("unknown job {job_id}")));
        }
        let origin = jobs.origin(job_id).cloned();
        self.cancel_job(jobs, job_id, CANCELLED, origin.as_ref(), announce);
        Ok(())
    }

    /// Cancel one job. A waiting job's removal is announced; a running one's stop is announced when
    /// it finishes.
    fn cancel_job(
        &mut self,
        jobs: &mut Jobs,
        job_id: &JobId,
        reason: &str,
        origin: Option<&Origin>,
        announce: &mut Vec<Origin>,
    ) -> Option<JobRecord> {
        match jobs.cancel(job_id, reason)? {
            Cancelled::Removed(record) => {
                self.permissions.remove(job_id);
                // A task removed before it ran never reports back.
                if record.kind == JobKind::Task {
                    self.forget_task(&record.job_id);
                }
                if let Some(origin) = origin {
                    announce_once(announce, origin);
                }
                Some(record)
            }
            Cancelled::Requested(record) | Cancelled::Finished(record) => Some(record),
        }
    }

    // Status.

    /// `module.status`: settings validity, resources, grant and denial counts and this module's
    /// jobs. A settings read, stats of installed markers and a grants file read; no
    /// hashing. The grant and denial records are read through `module.permission.list`.
    pub(crate) fn status(
        &self,
        jobs: &Jobs,
        registry: &ModuleRegistry,
        request: ModuleParams,
    ) -> Result<Value, Error> {
        let descriptor = registered(registry, &request.module_id)?;
        let settings = match &descriptor.settings {
            None => Value::Null,
            Some(_) => match self
                .settings()
                .and_then(|store| store.read(descriptor, self.secrets()))
            {
                Ok(read) => {
                    let missing: Vec<&String> = read
                        .fields
                        .iter()
                        .filter(|(_, field)| !field.valid())
                        .map(|(id, _)| id)
                        .collect();
                    json!({"state": read.state, "revision": read.revision, "missing": missing})
                }
                Err(error) => json!({"state": "unavailable", "error": JobError::from(&error)}),
            },
        };
        let permissions = match self
            .grants()
            .and_then(|grants| grants.counts(&descriptor.id))
        {
            Ok(counts) => encode(counts)?,
            Err(error) => {
                let mut counts = encode(PermissionCounts::default())?;
                counts["error"] = json!(JobError::from(&error));
                counts
            }
        };
        let resources = self.resource_rows(jobs, descriptor);
        let mut status = json!({
            "module_id": descriptor.id,
            "settings": settings,
            "resources": resources,
            "permissions": permissions,
            "jobs": jobs.of_module(&descriptor.id),
        });
        // Each setup's state, from the same rows, the jobs and this host's memory and backends.
        if !descriptor.setups.is_empty() {
            status["setups"] = encode(self.setup_rows(jobs, descriptor, &resources))?;
        }
        // The module's own fields, from the same rows: what it offers with what is installed now.
        if let Some(hooks) = registry.capabilities(&descriptor.id) {
            let flag =
                |id: &str| crate::flags::live_toggle(&self.preferences, self.launch_flags(), id);
            let fields = hooks.status(&crate::HostView {
                resources: &resources,
                runtime: self.runtime.configured().is_ok(),
                flag: &flag,
            });
            for (name, value) in fields {
                status[name.as_str()] = value;
            }
        }
        // A module that declares a model or a machine minimum also says what this machine has.
        if descriptor
            .resources
            .iter()
            .any(|resource| resource.min_memory_bytes.is_some())
            || descriptor
                .capabilities
                .iter()
                .any(|capability| matches!(capability.kind, CapabilityKind::LocalRuntime { .. }))
        {
            status["machine"] = self.machine();
        }
        // A module that declares local-runtime also reports what it holds loaded, from the
        // resident set's own table: no model is opened or touched to answer.
        if descriptor
            .capabilities
            .iter()
            .any(|capability| matches!(capability.kind, CapabilityKind::LocalRuntime { .. }))
        {
            let mut runtime = self.runtime.budget();
            runtime["available"] = json!(self.runtime.configured().is_ok());
            runtime["models"] = json!(self.runtime.status(&descriptor.id));
            runtime["analysis_cache"] = self.analysis.status();
            runtime["query_worker"] = json!(self.queries.running());
            status["runtime"] = runtime;
        }
        Ok(status)
    }
}

/// The owner stopping releases every loaded model, ends the idle thread and stops the query
/// worker, whether or not it served a model that was resident.
impl Drop for CapabilityHost {
    fn drop(&mut self) {
        self.runtime.shutdown();
        self.queries.stop();
    }
}

/// The valid, non-null, non-secret module-level values of a settings read that a module may read
/// as values. A module-level field is never an endpoint (registration refuses one), so a module
/// never holds a URL of its own: a job reaches its profile's endpoint only through the capability
/// that names it.
fn effective_values(read: Option<&SettingsRead>) -> Map<String, Value> {
    read.map(|read| {
        read.fields
            .iter()
            .filter_map(|(id, field)| match field {
                FieldRead::Value {
                    value, valid: true, ..
                } if !value.is_null() => Some((id.clone(), value.clone())),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The module-level secret fields a module declares.
fn secret_fields(descriptor: &ModuleDescriptor) -> Vec<String> {
    descriptor
        .settings
        .iter()
        .flat_map(|settings| settings.fields.iter())
        .filter(|field| field.is_secret())
        .map(|field| field.id().to_owned())
        .collect()
}

/// The endpoint a profile's first endpoint field names, when it holds a valid value.
fn profile_endpoint(
    descriptor: &ModuleDescriptor,
    fields: &std::collections::BTreeMap<String, FieldRead>,
) -> Option<Endpoint> {
    let profiles = descriptor.settings.as_ref()?.profiles.as_ref()?;
    let (field, classes) = profiles
        .fields
        .iter()
        .find_map(|field| match field.kind() {
            ParameterKind::Endpoint { classes } => Some((field, classes)),
            _ => None,
        })?;
    match fields.get(field.id())? {
        FieldRead::Value {
            value: Value::String(url),
            valid: true,
            ..
        } => parse_endpoint(url, classes).ok(),
        _ => None,
    }
}

/// The origin a profile's first endpoint field sends to, when it holds a valid value.
fn profile_origin(
    descriptor: &ModuleDescriptor,
    fields: &std::collections::BTreeMap<String, FieldRead>,
) -> Option<String> {
    profile_endpoint(descriptor, fields).map(|endpoint| endpoint.origin())
}

fn asset_exists(service: &EditorService, asset_id: &AssetId) -> Result<(), Error> {
    service
        .current_entry_id(asset_id)
        .map(|_| ())
        .map_err(|_| Error::validation(format!("asset {asset_id} is not in this catalog")))
}

/// Any registered module.
fn registered<'a>(registry: &'a ModuleRegistry, id: &str) -> Result<&'a ModuleDescriptor, Error> {
    registry
        .module(id)
        .map(|module| module.descriptor())
        .ok_or_else(|| Error::validation(format!("unknown module {id}")))
}

/// The registered module a settings method names, which must declare settings.
fn module<'a>(registry: &'a ModuleRegistry, id: &str) -> Result<&'a ModuleDescriptor, Error> {
    let descriptor = registered(registry, id)?;
    if descriptor.settings.is_none() {
        return Err(Error::validation(format!(
            "module {id} declares no settings"
        )));
    }
    Ok(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApiRequest, ApiResponse, ClientId, OwnerHandle,
        capabilities::{
            secrets::{MemorySecretStore, SecretKey},
            settings::READ,
            testing::{ADAPTER, MODULE, capability_descriptor, files, temp},
        },
        editor::mutation_json,
        modules::TestModule,
    };
    use serde_json::json;
    use std::{fs, path::PathBuf, thread::JoinHandle};

    fn registry() -> Arc<ModuleRegistry> {
        let mut registry = ModuleRegistry::builtin();
        registry
            .register(TestModule::from_descriptor(capability_descriptor()))
            .unwrap();
        Arc::new(registry)
    }

    /// A catalog and a settings directory that does not exist yet, under one temporary root that is
    /// removed at the end.
    struct Fixture {
        root: PathBuf,
        secrets: Arc<MemorySecretStore>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = temp(name);
            fs::create_dir_all(&root).unwrap();
            Self {
                root,
                secrets: Arc::new(MemorySecretStore::new()),
            }
        }

        fn config(&self) -> PathBuf {
            self.root.join("config").join("modules")
        }

        fn start(&self) -> (OwnerHandle, JoinHandle<()>) {
            OwnerHandle::start_with_host(
                &self.root.join("catalog.sqlite"),
                registry(),
                HostConfig {
                    config_dir: Some(self.config()),
                    resource_dir: None,
                    secrets: self.secrets.clone(),
                    ..HostConfig::unconfigured()
                },
            )
            .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn call(
        owner: &OwnerHandle,
        client: ClientId,
        id: &str,
        method: &str,
        params: Value,
    ) -> ApiResponse {
        owner
            .call(
                client,
                ApiRequest {
                    id: id.into(),
                    method: method.into(),
                    params,
                    token: None,
                },
            )
            .expect("the owner answered")
    }

    fn ok(owner: &OwnerHandle, client: ClientId, id: &str, method: &str, params: Value) -> Value {
        let response = call(owner, client, id, method, params);
        assert!(response.error.is_none(), "{id}: {:?}", response.error);
        response.result.expect("a result")
    }

    fn failure(
        owner: &OwnerHandle,
        client: ClientId,
        id: &str,
        method: &str,
        params: Value,
    ) -> (String, String) {
        let error = call(owner, client, id, method, params)
            .error
            .unwrap_or_else(|| panic!("{id} was expected to fail"));
        (error.code, error.message)
    }

    fn stop(owner: OwnerHandle, join: JoinHandle<()>) {
        owner.stop();
        join.join().unwrap();
    }

    #[test]
    fn settings_persist_across_an_owner_restart_and_only_commits_emit_events() {
        let fixture = Fixture::new("restart");
        let (owner, join) = fixture.start();
        let client = owner.register();
        let read = ok(&owner, client, "read", READ, json!({"module_id": MODULE}));
        assert_eq!(read["revision"], json!(0));
        assert_eq!(read["state"], json!("incomplete"), "label is required");
        assert_eq!(
            read["fields"]["strength"],
            json!({"value": 0.5, "default": 0.5, "source": "default", "valid": true})
        );
        assert_eq!(
            read["fields"]["token"],
            json!({"secret_present": false, "valid": true})
        );
        assert!(!fixture.config().exists(), "a read creates nothing");
        let set = ok(
            &owner,
            client,
            "set-1",
            SET,
            json!({
                "module_id": MODULE,
                "values": {"mode": "fast", "label": "tint"},
                "mutation": mutation_json(0, "set-1"),
            }),
        );
        assert_eq!(set["outcome"], json!("committed"));
        assert_eq!(set["revision"], json!(1));
        assert_eq!(set["changed"], json!(["label", "mode"]));
        assert_eq!(set["settings"]["state"], json!("ready"));
        assert_eq!(set["settings"]["fields"]["mode"]["value"], json!("fast"));
        let events = ok(
            &owner,
            client,
            "events",
            "events.since",
            json!({"after": 0}),
        );
        assert_eq!(
            events["events"],
            json!([{"sequence": 1, "method": SET, "request_id": "set-1"}])
        );
        // A no-op keeps the revision and emits nothing; a retry returns the original result.
        let again = ok(
            &owner,
            client,
            "set-2",
            SET,
            json!({"module_id": MODULE, "values": {"mode": "fast"}, "mutation": mutation_json(1, "set-2")}),
        );
        assert_eq!(again["outcome"], json!("no-op"));
        assert_eq!(again["revision"], json!(1));
        let retry = ok(
            &owner,
            client,
            "set-1",
            SET,
            json!({
                "module_id": MODULE,
                "values": {"mode": "fast", "label": "tint"},
                "mutation": mutation_json(0, "set-1"),
            }),
        );
        assert_eq!(retry["deduplicated"], json!(true));
        assert_eq!(retry["revision"], json!(1));
        let events = ok(
            &owner,
            client,
            "events",
            "events.since",
            json!({"after": 0}),
        );
        assert_eq!(events["current_sequence"], json!(1));
        assert_eq!(events["events"].as_array().unwrap().len(), 1);
        // The same request_id with other input is a conflict, within the method family.
        let (code, message) = failure(
            &owner,
            client,
            "set-1",
            SET,
            json!({"module_id": MODULE, "values": {"mode": "exact"}, "mutation": mutation_json(0, "set-1")}),
        );
        assert_eq!(
            (code.as_str(), message.as_str()),
            (
                "conflict",
                "request_id was already used with different input"
            )
        );
        // A secret write's retry is matched by the setting alone: the value is never part of the
        // request's identity, and the retry stores nothing.
        let secret = |value: &str| json!({"module_id": MODULE, "setting": "token", "value": value, "mutation": mutation_json(1, "secret")});
        let first = ok(&owner, client, "secret", SET_SECRET, secret("first-value"));
        assert_eq!(first["deduplicated"], json!(false));
        let again = ok(&owner, client, "secret", SET_SECRET, secret("other-value"));
        assert_eq!(again["deduplicated"], json!(true));
        assert_eq!(again["revision"], json!(2));
        let key = SecretKey::new(MODULE, None, "token");
        assert_eq!(
            fixture.secrets.read(&key).unwrap().unwrap().expose(),
            "first-value"
        );
        let (code, message) = failure(
            &owner,
            client,
            "stale",
            SET,
            json!({"module_id": MODULE, "values": {"mode": "exact"}, "mutation": mutation_json(0, "stale")}),
        );
        assert_eq!(code, "conflict");
        assert!(
            message.starts_with("stale settings revision 0"),
            "{message}"
        );
        stop(owner, join);
        // A new owner over the same directory reads what the first one committed. The request
        // table went with the first owner, so a retry now conflicts on the revision it was made
        // against, and the client reads the settings its write left.
        let (owner, join) = fixture.start();
        let client = owner.register();
        let read = ok(&owner, client, "read", READ, json!({"module_id": MODULE}));
        assert_eq!(read["revision"], json!(2));
        assert_eq!(read["fields"]["mode"]["value"], json!("fast"));
        assert_eq!(read["state"], json!("ready"));
        let (code, message) = failure(
            &owner,
            client,
            "set-1",
            SET,
            json!({
                "module_id": MODULE,
                "values": {"mode": "fast", "label": "tint"},
                "mutation": mutation_json(0, "set-1"),
            }),
        );
        assert_eq!(code, "conflict");
        assert!(
            message.starts_with("stale settings revision 0"),
            "{message}"
        );
        stop(owner, join);
    }

    #[test]
    fn profiles_and_secrets_through_the_api_report_presence_only() {
        let fixture = Fixture::new("profiles");
        let (owner, join) = fixture.start();
        let client = owner.register();
        let created = ok(
            &owner,
            client,
            "create",
            CREATE_PROFILE,
            json!({"module_id": MODULE, "adapter": ADAPTER, "label": "Echo", "mutation": mutation_json(0, "create")}),
        );
        let profile = created["profile"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["profile"]["adapter"], json!(ADAPTER));
        assert_eq!(
            created["settings"]["profiles"][0]["status"],
            json!("incomplete")
        );
        ok(
            &owner,
            client,
            "endpoint",
            SET,
            json!({
                "module_id": MODULE, "profile_id": profile,
                "values": {"endpoint": "http://localhost:9/echo"}, "mutation": mutation_json(1, "endpoint"),
            }),
        );
        let secret = ok(
            &owner,
            client,
            "secret",
            SET_SECRET,
            json!({
                "module_id": MODULE, "profile_id": profile, "setting": "api-key",
                "value": "key-value", "mutation": mutation_json(2, "secret"),
            }),
        );
        assert_eq!(secret["outcome"], json!("committed"));
        let fields = &secret["settings"]["profiles"][0]["fields"];
        assert_eq!(
            fields["api-key"],
            json!({"secret_present": true, "valid": true})
        );
        assert_eq!(
            fields["endpoint"]["value"],
            json!("http://localhost:9/echo")
        );
        assert_eq!(secret["settings"]["profiles"][0]["status"], json!("ready"));
        let key = SecretKey::new(MODULE, Some(&profile), "api-key");
        assert_eq!(
            fixture.secrets.read(&key).unwrap().unwrap().expose(),
            "key-value"
        );
        let cleared = ok(
            &owner,
            client,
            "clear",
            CLEAR_SECRET,
            json!({"module_id": MODULE, "profile_id": profile, "setting": "api-key", "mutation": mutation_json(3, "clear")}),
        );
        assert_eq!(
            cleared["settings"]["profiles"][0]["status"],
            json!("missing-credentials")
        );
        let removed = ok(
            &owner,
            client,
            "remove",
            REMOVE_PROFILE,
            json!({"module_id": MODULE, "profile_id": profile, "mutation": mutation_json(4, "remove")}),
        );
        assert_eq!(removed["profile"]["id"], json!(profile));
        assert_eq!(removed["settings"]["profiles"], json!([]));
        // Nothing is left to reset, so a reset is a no-op and announces nothing.
        let reset = ok(
            &owner,
            client,
            "reset",
            RESET,
            json!({"module_id": MODULE, "mutation": mutation_json(5, "reset")}),
        );
        assert_eq!(reset["outcome"], json!("no-op"));
        assert_eq!(reset["revision"], json!(5));
        let events = ok(
            &owner,
            client,
            "events",
            "events.since",
            json!({"after": 0}),
        );
        let methods: Vec<&str> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                CREATE_PROFILE,
                SET,
                SET_SECRET,
                CLEAR_SECRET,
                REMOVE_PROFILE
            ]
        );
        // A locked store fails the secret write with not-ready and nothing is kept in plain text.
        fixture
            .secrets
            .fail_with(Some(Error::not_ready("the macOS Keychain is locked")));
        let (code, message) = failure(
            &owner,
            client,
            "locked",
            SET_SECRET,
            json!({"module_id": MODULE, "setting": "token", "value": "locked-plain", "mutation": mutation_json(5, "locked")}),
        );
        assert_eq!(
            (code.as_str(), message.as_str()),
            ("not-ready", "the macOS Keychain is locked")
        );
        for (path, bytes) in files(&fixture.root) {
            assert!(
                !String::from_utf8_lossy(&bytes).contains("locked-plain"),
                "{} holds the secret",
                path.display()
            );
        }
        stop(owner, join);
    }

    #[test]
    fn settings_methods_refuse_without_a_directory_and_for_unknown_modules() {
        let fixture = Fixture::new("refusals");
        let (owner, join) =
            OwnerHandle::start_with(&fixture.root.join("unconfigured.sqlite"), registry()).unwrap();
        let client = owner.register();
        for (method, params) in [
            (READ, json!({"module_id": MODULE})),
            (
                SET_SECRET,
                json!({"module_id": MODULE, "setting": "token", "value": "x", "mutation": mutation_json(0, "a")}),
            ),
            (
                RESET,
                json!({"module_id": MODULE, "mutation": mutation_json(0, "b")}),
            ),
        ] {
            assert_eq!(
                failure(&owner, client, method, method, params),
                (
                    "not-ready".into(),
                    "no application data directory is configured".into()
                )
            );
        }
        stop(owner, join);
        let (owner, join) = fixture.start();
        let client = owner.register();
        for (params, expected) in [
            (
                json!({"module_id": "test.missing"}),
                "unknown module test.missing",
            ),
            (
                json!({"module_id": "luxforge.basic"}),
                "module luxforge.basic declares no settings",
            ),
            (json!({}), "missing field `module_id`"),
            (
                json!({"module_id": MODULE, "extra": 1}),
                "unknown field `extra`",
            ),
        ] {
            let (code, message) = failure(&owner, client, "read", READ, params);
            assert_eq!(code, "validation");
            assert!(message.contains(expected), "{message}");
        }
        let (code, message) = failure(
            &owner,
            client,
            "wrong",
            SET_SECRET,
            json!({"module_id": MODULE, "setting": "token", "value": 12345, "mutation": mutation_json(0, "c")}),
        );
        assert_eq!(
            (code.as_str(), message.as_str()),
            ("validation", "value must be a string")
        );
        stop(owner, join);
    }
}

#[cfg(test)]
mod shared_settings_phase_tests {
    use super::*;
    use crate::{
        AssetId, Mutation,
        activity::ActivityBoard,
        capabilities::{
            descriptor::DataClass,
            grants::{NewGrant, RemoteScope},
            permission_watch::PermissionGuard,
            secrets::MemorySecretStore,
            testing::{ADAPTER, MODULE, capability_descriptor, temp},
        },
        jobs::NewJob,
    };
    use luxforge_testbase::Gate;
    use serde_json::json;
    use std::{
        fs,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc::sync_channel,
        },
        time::Duration,
    };

    #[test]
    fn same_origin_endpoint_change_cancels_queued_and_running_work_before_failed_grant_write() {
        let root = temp("settings-same-origin-failed-grants");
        let mut host = CapabilityHost::new(HostConfig {
            config_dir: Some(root.clone()),
            secrets: Arc::new(MemorySecretStore::new()),
            ..HostConfig::unconfigured()
        });
        let descriptor = capability_descriptor();
        let mutation = |expected_revision| Mutation {
            expected_revision,
            request_id: uuid::Uuid::new_v4().to_string(),
            actor: "test".into(),
        };
        let profile = host
            .settings()
            .unwrap()
            .create_profile(&descriptor, ADAPTER, "provider", &mutation(0))
            .unwrap()
            .result
            .profile_id
            .unwrap();
        host.settings()
            .unwrap()
            .set(
                &descriptor,
                Some(&profile),
                json!({"endpoint": "http://127.0.0.1:9/old"})
                    .as_object()
                    .unwrap(),
                &mutation(1),
            )
            .unwrap();
        let endpoint = parse_endpoint(
            "http://127.0.0.1:9/old",
            &[super::super::endpoint::EndpointClass::Loopback],
        )
        .unwrap();
        let grant = host
            .grants()
            .unwrap()
            .grant(NewGrant {
                module_id: MODULE,
                capability: "echo",
                scope: GrantScope::Remote(RemoteScope {
                    profile_id: profile.clone(),
                    adapter: ADAPTER.into(),
                    origin: endpoint.origin(),
                    data: DataClass::SampleGrid8,
                    asset_id: AssetId::new(),
                }),
                actor: "test",
                request_id: "allow",
            })
            .unwrap()
            .grant;
        let (completed, outcomes) = sync_channel(2);
        let mut jobs = Jobs::new(
            Arc::new(move |id, outcome| {
                let _ = completed.send((id, outcome));
            }),
            ActivityBoard::new(),
        );
        let gate = Arc::new(Gate::new());
        gate.shut();
        let sends = Arc::new(AtomicUsize::new(0));
        let mut ids = Vec::new();
        let mut controls = Vec::new();
        for _ in 0..2 {
            let id = JobId::new();
            let control = crate::jobs::JobControl::new();
            let guard = PermissionGuard::new(
                host.grants().unwrap().clone(),
                host.settings().unwrap().clone(),
                descriptor.clone(),
                vec![grant.clone()],
                control.clone(),
            )
            .pin_endpoint(&profile, &endpoint);
            host.permissions
                .register(id.clone(), guard.clone())
                .unwrap();
            let worker_control = control.clone();
            let worker_gate = gate.clone();
            let worker_sends = sends.clone();
            jobs.submit(
                NewJob {
                    job_id: id.clone(),
                    kind: JobKind::Task,
                    module_id: Some(MODULE.into()),
                    resource_id: None,
                    asset_id: None,
                    origin: Some(Origin::new("task.test", "send")),
                    grants: vec![grant.grant_id.clone()],
                    activity: None,
                },
                control.clone(),
                Box::new(move || {
                    worker_gate.pass_unless(|| worker_control.is_cancelled());
                    guard.validate()?;
                    worker_sends.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({}))
                }),
            )
            .unwrap();
            ids.push(id);
            controls.push(control);
        }
        gate.wait_reached(1, "running send admission gate");
        assert_eq!(jobs.read(&ids[1]).unwrap().status, JobStatus::Queued);
        // Only the grant write fails before rename. The old live grant remains readable.
        fs::create_dir(root.join("grants.json.tmp")).unwrap();
        let write = host
            .settings()
            .unwrap()
            .set(
                &descriptor,
                Some(&profile),
                json!({"endpoint": "http://127.0.0.1:9/new"})
                    .as_object()
                    .unwrap(),
                &mutation(2),
            )
            .unwrap();
        let mut announced = Vec::new();
        let result = host
            .settings_written(
                &mut jobs,
                &descriptor,
                SET,
                write,
                &Origin::new(SET, "replace"),
                &mut announced,
            )
            .unwrap();
        assert!(result.get("revocation_error").is_some());
        assert!(host.grants().unwrap().list(None).unwrap().grants[0].is_live());
        assert!(controls.iter().all(|control| control.is_cancelled()));
        assert_eq!(jobs.read(&ids[1]).unwrap().status, JobStatus::Cancelled);
        assert!(announced.iter().any(|origin| origin.method == SET));
        gate.open();
        let (_, outcome) = outcomes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(outcome.is_err());
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        jobs.shutdown();
        drop(host);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn published_install_keeps_its_ready_result_and_event_after_a_late_cancel_or_revoke() {
        use crate::capabilities::{
            resources::{INSTALL, InstallJob},
            testing::{LifecycleModule, MemoryTransport, PALETTE, Probe, lifecycle_descriptor},
        };
        for revoke in [false, true] {
            let root = temp("installed-late-cancel");
            fs::create_dir_all(&root).unwrap();
            let transport = MemoryTransport::new(|_, answer| answer.whole(200, PALETTE));
            let descriptor =
                lifecycle_descriptor("https://example.com/palette", "https://example.com/swatch");
            let mut registry = ModuleRegistry::builtin();
            registry
                .register(LifecycleModule::shared(
                    descriptor.clone(),
                    Arc::new(Probe::default()),
                ))
                .unwrap();
            let registry = Arc::new(registry);
            let mut host = CapabilityHost::new(HostConfig {
                config_dir: Some(root.join("config")),
                resource_dir: Some(root.join("resources")),
                secrets: Arc::new(MemorySecretStore::new()),
                transport: transport.clone(),
                ..HostConfig::unconfigured()
            });
            let resource = descriptor.resources[0].clone();
            let grant = host
                .grants()
                .unwrap()
                .grant(NewGrant {
                    module_id: MODULE,
                    capability: "palette",
                    scope: GrantScope::Download(resources::download_scope(&resource).unwrap()),
                    actor: "test",
                    request_id: "allow",
                })
                .unwrap()
                .grant;
            let id = JobId::new();
            let control = crate::jobs::JobControl::new();
            let permission = PermissionGuard::new(
                host.grants().unwrap().clone(),
                host.settings().unwrap().clone(),
                descriptor.clone(),
                vec![grant.clone()],
                control.clone(),
            );
            host.permissions
                .register(id.clone(), permission.clone())
                .unwrap();
            let job = InstallJob {
                store: host.resources().unwrap().clone(),
                module_id: MODULE.into(),
                resource: resource.clone(),
                transport,
                registry,
                quota: 1 << 20,
                actor: "test".into(),
                control: control.clone(),
                runtime: None,
                permission: Some(permission),
            };
            let gate = Arc::new(Gate::new());
            gate.shut();
            let worker_gate = gate.clone();
            let (completed, outcomes) = sync_channel(1);
            let mut jobs = Jobs::new(
                Arc::new(move |id, outcome| {
                    let _ = completed.send((id, outcome));
                }),
                ActivityBoard::new(),
            );
            let mut service = EditorService::open(&root.join("catalog.sqlite")).unwrap();
            jobs.submit(
                NewJob {
                    job_id: id.clone(),
                    kind: JobKind::Install,
                    module_id: Some(MODULE.into()),
                    resource_id: Some(resource.id.clone()),
                    asset_id: None,
                    origin: Some(Origin::new(INSTALL, "install")),
                    grants: vec![grant.grant_id.clone()],
                    activity: None,
                },
                control.clone(),
                Box::new(move || {
                    let result = super::super::resources::install(job);
                    worker_gate.pass();
                    result
                }),
            )
            .unwrap();
            gate.wait_reached(1, "published resource waiting for owner completion");
            assert!(
                host.resources()
                    .unwrap()
                    .installed(MODULE, &resource)
                    .is_some()
            );
            let mut announced = Vec::new();
            if revoke {
                host.grants()
                    .unwrap()
                    .revoke(&grant.grant_id, "late revoke")
                    .unwrap();
                host.cancel_dependents_of(
                    &mut jobs,
                    &grant.grant_id,
                    &Origin::new(super::super::grants::REVOKE, "revoke"),
                    &mut announced,
                );
            } else {
                host.cancel_job(&mut jobs, &id, CANCELLED, None, &mut announced);
            }
            assert!(control.is_cancelled());
            gate.open();
            let (_, result) = outcomes.recv_timeout(Duration::from_secs(5)).unwrap();
            host.finished(&mut jobs, &mut service, &id, result, &mut announced);
            assert_eq!(jobs.read(&id).unwrap().status, JobStatus::Ready);
            assert!(announced.iter().any(|origin| origin.method == INSTALL));
            assert!(
                host.resources()
                    .unwrap()
                    .installed(MODULE, &resource)
                    .is_some()
            );
            assert_eq!(
                fs::read(host.resources().unwrap().file_path(MODULE, &resource)).unwrap(),
                PALETTE
            );
            jobs.shutdown();
            drop(host);
            drop(service);
            fs::remove_dir_all(root).unwrap();
        }
    }
}

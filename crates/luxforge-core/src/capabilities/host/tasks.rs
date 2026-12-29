//! Worker tasks, the generated `task.<id>` methods. Before anything is queued the owner checks the
//! module, the parameters, the asset and profile, every requirement (a ready profile and each used
//! resource installed) and a live grant for each remote capability the task uses, and binds the
//! data the task may send: for `sample-grid-8`, the asset's current entry with its verified source
//! and artifacts, compiled once in `O(layers)`. The task then runs on the module lane under those
//! grants, so revoking one cancels it; its 64 point samples are taken there, from what was bound,
//! the first time it sends. When it succeeds the owner records what it published before the job
//! reads succeeded; a failed or cancelled task commits nothing. See
//! `docs/design/module-capabilities.md#lifecycle-jobs-and-resources`.
use super::{
    CapabilityHost, Requirement, RequirementKind, asset_exists, effective_values, profile_endpoint,
    secret_fields,
};
use crate::{
    AssetId, Availability, EditorService, Error, JobId, ModuleDescriptor, MutationRequest,
    ParameterKind,
    api::{Origin, params},
    artifacts::candidates::CandidateSink,
    capabilities::{
        consent::{consent_required, remote_disclosure},
        context::{GrantedSend, ModuleContext, ProfileView, TaskOutcome},
        data::DisclosedData,
        descriptor::{
            AdapterAuth, AdapterDescriptor, CapabilityDescriptor, CapabilityKind, DataClass,
            ReadBoundary,
        },
        endpoint::Endpoint,
        grants::{GrantScope, RemoteScope},
        read::{GrantedRead, StageIdentity},
        resources::ResourceState,
        runtime::RuntimeGrant,
        settings::{FieldRead, ProfileRead, ProfileStatus},
    },
    jobs::{JobControl, JobKind, JobStatus, Jobs, NewJob, Work},
    modules::{TaskAdmission, check_declared_values},
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Every generated task method is this prefix and the task's identity: task `generate-proof-tint`
/// is `task.generate-proof-tint`.
pub const TASK_PREFIX: &str = "task.";

/// What the owner keeps of a queued or running task: its control, to tell a result that arrived
/// after a revocation from one that did not, and what its worker reports back.
pub(super) struct TaskRun {
    control: Arc<JobControl>,
    outcome: Arc<TaskOutcome>,
    task_id: String,
    /// The asset the task holds locked while its job runs ([`crate::TaskNeeds::locks_asset`]).
    locks: Option<AssetId>,
}

/// The task that holds an asset locked: its job and its method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LockingTask {
    pub(crate) job_id: JobId,
    pub(crate) method: String,
}

/// The refusal of an edit, or of another locking task, on an asset a running task holds locked:
/// `conflict`, with `data: {reason: "locked", asset_id, job_id, method}`.
pub(crate) fn locked(asset_id: &AssetId, running: &LockingTask) -> Error {
    Error::new(
        crate::ErrorKind::Conflict,
        format!(
            "photo {asset_id} is locked while {} runs as job {}; cancel it or wait for it to end",
            running.method, running.job_id
        ),
    )
    .with_data(json!({
        "reason": "locked",
        "asset_id": asset_id,
        "job_id": running.job_id,
        "method": running.method,
    }))
}

/// One capability a task uses, with the scope its live grant names and, for a remote request, the
/// profile's endpoint that scope's origin was taken from.
struct Granted<'a> {
    capability: &'a CapabilityDescriptor,
    scope: GrantScope,
    endpoint: Option<Endpoint>,
    grant: crate::capabilities::grants::Grant,
}

/// A declared adapter of a module's profile block.
fn adapter<'a>(descriptor: &'a ModuleDescriptor, id: &str) -> Result<&'a AdapterDescriptor, Error> {
    descriptor
        .settings
        .as_ref()
        .and_then(|settings| settings.profiles.as_ref())
        .and_then(|profiles| profiles.adapter(id))
        .ok_or_else(|| {
            Error::internal(format!(
                "adapter {id} of module {} is not declared",
                descriptor.id
            ))
        })
}

/// A profile as a task sees it: its non-secret values without its endpoint, which only the host
/// sends to.
fn profile_view(descriptor: &ModuleDescriptor, profile: &ProfileRead) -> ProfileView {
    let fields = descriptor
        .settings
        .as_ref()
        .and_then(|settings| settings.profiles.as_ref());
    let plain = |id: &str| {
        fields
            .and_then(|profiles| profiles.field(id))
            .is_some_and(|field| !field.kind().setting_only())
    };
    ProfileView {
        id: profile.id.clone(),
        adapter: profile.adapter.clone(),
        values: profile
            .fields
            .iter()
            .filter(|(id, _)| plain(id))
            .filter_map(|(id, field)| match field {
                FieldRead::Value {
                    value, valid: true, ..
                } if !value.is_null() => Some((id.clone(), value.clone())),
                _ => None,
            })
            .collect(),
    }
}

/// The artifacts a task's checked parameters name, in declaration order: each `artifact`
/// parameter's identity and each `artifacts` parameter's, which the generic check has already
/// parsed.
fn parameter_artifacts(
    declared: &[crate::ParameterDescriptor],
    checked: &serde_json::Map<String, Value>,
) -> Vec<crate::ArtifactId> {
    let mut ids = Vec::new();
    for parameter in declared {
        let values = match (&parameter.kind, checked.get(&parameter.name)) {
            (ParameterKind::Artifact, Some(value)) => std::slice::from_ref(value),
            (ParameterKind::Artifacts { .. }, Some(Value::Array(values))) => values.as_slice(),
            _ => continue,
        };
        for id in values.iter().filter_map(Value::as_str) {
            if let Ok(id) = crate::ArtifactId::parse(id)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
    }
    ids
}

/// The verified bytes of the artifacts a task's parameters name, once the request is admitted.
/// Only the source work reads an artifact for the editor, so one that is not kept ready is
/// `preparation-required` naming the photograph's current entry with these artifacts beside what
/// its stack needs: the owner queues that source job, and the request is sent again once it is
/// ready. A task that names no photograph has nothing to prepare them with and is refused
/// `validation`.
fn ready_artifacts(
    service: &EditorService,
    asset_id: Option<&AssetId>,
    bindings: Vec<(crate::ArtifactId, crate::editor::ArtifactBinding)>,
) -> Result<Vec<Arc<crate::artifacts::PreparedArtifact>>, Error> {
    let mut ready = Vec::with_capacity(bindings.len());
    let mut unprepared = Vec::new();
    for (id, binding) in bindings {
        match binding {
            crate::editor::ArtifactBinding::Ready(artifact) => ready.push(artifact),
            crate::editor::ArtifactBinding::Unprepared(_) => unprepared.push(id),
        }
    }
    if unprepared.is_empty() {
        return Ok(ready);
    }
    let Some(asset_id) = asset_id else {
        return Err(Error::validation(format!(
            "artifact {} is not ready and the task names no photo to prepare it with",
            unprepared[0]
        )));
    };
    let mut needs = service.entry_needs(asset_id, None)?;
    for id in unprepared {
        if !needs.artifacts.contains(&id) {
            needs.artifacts.push(id);
        }
    }
    Err(
        Error::preparation_required("the task's artifacts are not ready")
            .with_preparation(crate::error::Preparation::Needs(needs)),
    )
}

/// The secret fields of a module's profile block.
fn profile_secret_fields(descriptor: &ModuleDescriptor) -> Vec<String> {
    descriptor
        .settings
        .iter()
        .flat_map(|settings| settings.profiles.iter())
        .flat_map(|profiles| profiles.fields.iter())
        .filter(|field| field.is_secret())
        .map(|field| field.id().to_owned())
        .collect()
}

impl CapabilityHost {
    /// `task.<id>`, whose `{request_id, actor}` envelope the dispatcher has checked: check, in
    /// order, that the module is available, the parameters, the asset, the profile's readiness,
    /// every requirement (listed
    /// together as `not-ready`), and a live grant for each capability the task uses (the first
    /// missing one is `consent-required`); then bind the disclosed data, which is
    /// `preparation-required` for an unprepared source or artifact, and queue the task on the module
    /// lane under its grants. Returns `{job_id, status}`. A retry never gets here: the owner's
    /// request table answers it with the first job, so a retried task starts nothing.
    pub(crate) fn task(
        &mut self,
        jobs: &mut Jobs,
        service: &EditorService,
        task_id: &str,
        request: &Value,
        origin: &Origin,
    ) -> Result<Value, Error> {
        let registry = service.registry();
        let (module, task) = registry
            .task(task_id)
            .ok_or_else(|| Error::validation(format!("unknown task {task_id}")))?;
        let descriptor = module.descriptor();
        let module_id = descriptor.id.as_str();
        if let Availability::Unavailable { reason } = &descriptor.availability {
            return Err(Error::incompatible(format!(
                "unavailable module {module_id} cannot run task {task_id}: {reason}"
            )));
        }
        let mut parameters = params::generated(request)?;
        // The envelope is the dispatcher's, which checked it; it is not one of the task's fields.
        params::take::<MutationRequest>(&mut parameters, "mutation")?;
        let asset_id: Option<AssetId> = task
            .asset
            .then(|| params::take(&mut parameters, "asset_id"))
            .transpose()?;
        let profile_id: Option<String> = task
            .profile
            .then(|| params::take(&mut parameters, "profile_id"))
            .transpose()?;
        let checked = check_declared_values(
            "task",
            &task.id,
            &task.parameters,
            false,
            &Value::Object(parameters),
        )?;
        if let Some(asset_id) = &asset_id {
            asset_exists(service, asset_id)?;
        }
        let hooks = registry
            .capabilities(module_id)
            .ok_or_else(|| Error::internal(format!("module {module_id} is not registered")))?;
        // What this request needs of the task's declaration.
        let needs = hooks.task_needs(task_id, &checked)?;
        let locks = needs.locks_asset.then(|| asset_id.clone()).flatten();
        if let Some(asset_id) = &locks
            && let Some(running) = self.locking_task(jobs, asset_id)
        {
            return Err(locked(asset_id, &running));
        }
        let settings = match &descriptor.settings {
            Some(_) => Some(self.settings()?.read(descriptor, self.secrets())?),
            None => None,
        };
        let profile = match (&profile_id, &settings) {
            (Some(profile_id), Some(settings)) => Some(
                settings
                    .profile(profile_id)
                    .ok_or_else(|| Error::validation(format!("unknown profile {profile_id}")))?,
            ),
            (Some(_), None) => {
                return Err(Error::internal(format!(
                    "task {task_id} takes a profile but its module declares none"
                )));
            }
            (None, _) => None,
        };
        if let Some(uses) = &needs.uses
            && let Some(undeclared) = uses.iter().find(|used| !task.uses.contains(used))
        {
            return Err(Error::internal(format!(
                "task {task_id} asked to use capability {undeclared}, which it does not declare"
            )));
        }
        let capabilities = needs
            .uses
            .as_ref()
            .unwrap_or(&task.uses)
            .iter()
            .map(|id| {
                descriptor.capability(id).ok_or_else(|| {
                    Error::internal(format!("task {task_id} uses undeclared capability {id}"))
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if let Some(profile) = profile {
            for capability in &capabilities {
                if let CapabilityKind::RemoteImageRequest { adapter, .. } = &capability.kind
                    && profile.adapter != *adapter
                {
                    return Err(Error::validation(format!(
                        "profile {} uses adapter {}, not {adapter}",
                        profile.id, profile.adapter
                    )));
                }
            }
        }

        // Every unmet requirement, listed together before anything else is asked.
        let mut missing = Vec::new();
        // The flags the task declares, which a client reads to offer it, then any its module
        // names for this request, each once, from one read of the store.
        let mut flags: Vec<&str> = task.flags.iter().map(String::as_str).collect();
        for flag in &needs.flags {
            if !flags.contains(flag) {
                flags.push(flag);
            }
        }
        let stored = (!flags.is_empty())
            .then(|| {
                self.preferences
                    .read()
                    .ok()
                    .map(|preferences| preferences.flags)
            })
            .flatten();
        for flag in flags {
            if !crate::flags::live_toggle_in(stored.as_ref(), self.launch_flags(), flag) {
                missing.push(Requirement {
                    kind: RequirementKind::Flag,
                    id: (*flag).to_owned(),
                    state: "off".into(),
                });
            }
        }
        if let Some(profile) = profile
            && profile.status != ProfileStatus::Ready
        {
            missing.push(Requirement {
                kind: RequirementKind::Profile,
                id: profile.id.clone(),
                state: profile.status.name().into(),
            });
        }
        let rows = self.resource_rows(jobs, descriptor);
        let mut resources = Vec::new();
        let mut runtimes = Vec::new();
        for capability in &capabilities {
            match &capability.kind {
                // A task that uses a resource's capability reads the installed resource; the
                // install asked for the download grant.
                CapabilityKind::DownloadArtifact { resource, .. } => {
                    match rows.iter().find(|row| &row.id == resource) {
                        Some(row) if row.state == ResourceState::Installed => {
                            if let Some(path) = &row.path {
                                resources.push((resource.clone(), path.clone()));
                            }
                        }
                        row => missing.push(Requirement {
                            kind: RequirementKind::Resource,
                            id: resource.clone(),
                            state: row
                                .map_or(ResourceState::NotInstalled, |row| row.state)
                                .name()
                                .into(),
                        }),
                    }
                }
                CapabilityKind::RemoteImageRequest { .. } => {}
                // A model the task uses needs the host's runtime and its installed resource; it is
                // opened on the lane, by the task's first use, unless it is already resident.
                CapabilityKind::LocalRuntime { .. } => {
                    if self.runtime.configured().is_err() {
                        missing.push(Requirement {
                            kind: RequirementKind::Runtime,
                            id: capability.id.clone(),
                            state: "unavailable".into(),
                        });
                    }
                    match self.load_request(jobs, descriptor, capability)? {
                        Ok(load) => runtimes.push((capability.id.clone(), load)),
                        Err(requirement) => missing.push(requirement),
                    }
                }
            }
        }
        if !missing.is_empty() {
            let list = missing
                .iter()
                .map(|requirement| {
                    format!(
                        "{} {} is {}",
                        requirement.kind.name(),
                        requirement.id,
                        requirement.state
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(
                Error::not_ready(format!("task {task_id} is not ready: {list}"))
                    .with_data(json!({"requirements": missing})),
            );
        }

        // A live grant for every gated capability, in the order the task declares them.
        let mut granted = Vec::new();
        for capability in &capabilities {
            let (scope, endpoint) = match &capability.kind {
                CapabilityKind::RemoteImageRequest { adapter, data } => {
                    let (Some(profile), Some(asset_id)) = (profile, &asset_id) else {
                        return Err(Error::internal(format!(
                            "task {task_id} sends without an asset and a profile"
                        )));
                    };
                    let endpoint =
                        profile_endpoint(descriptor, &profile.fields).ok_or_else(|| {
                            Error::validation(format!(
                                "profile {} has no valid endpoint",
                                profile.id
                            ))
                        })?;
                    let scope = GrantScope::Remote(RemoteScope {
                        profile_id: profile.id.clone(),
                        adapter: adapter.clone(),
                        origin: endpoint.origin(),
                        data: *data,
                        asset_id: asset_id.clone(),
                    });
                    (scope, Some(endpoint))
                }
                CapabilityKind::DownloadArtifact { .. } | CapabilityKind::LocalRuntime { .. } => {
                    continue;
                }
            };
            let (grant, denied) = self.grants()?.consent(module_id, &capability.id, &scope)?;
            let Some(grant) = grant else {
                let disclosure = match &scope {
                    GrantScope::Remote(scope) => remote_disclosure(
                        descriptor,
                        capability,
                        adapter(descriptor, &scope.adapter)?,
                        scope,
                    ),
                    GrantScope::Download(_) => {
                        return Err(Error::internal("a task never asks for a download grant"));
                    }
                };
                return Err(consent_required(
                    descriptor, capability, &scope, disclosure, denied,
                ));
            };
            granted.push(Granted {
                capability,
                scope,
                endpoint,
                grant,
            });
        }

        // The stage a task reads is the asset's current entry as it is now, bound here in
        // `O(layers)` and read on the lane from the reference renderer; the module admits the
        // request against it before anything is queued.
        let mut sensor = None;
        let plan = match (task.reads, &asset_id) {
            (Some(ReadBoundary::Sensor), Some(asset_id)) => {
                sensor = Some(service.sensor_of(asset_id)?);
                None
            }
            (Some(boundary), Some(asset_id)) => Some(service.stage_plan(asset_id, boundary)?),
            _ => None,
        };
        // Every artifact the task's parameters name is recorded and present before the module
        // admits the request; the job is given their verified bytes.
        let artifacts = service.task_artifacts(&parameter_artifacts(&task.parameters, &checked))?;
        let identity = match (&plan, &asset_id) {
            (Some(plan), Some(asset_id)) => Some(StageIdentity::of(asset_id, &plan.input)),
            _ => None,
        };
        hooks.admit_task(
            task_id,
            &checked,
            &TaskAdmission {
                identity: identity.clone(),
                stage: plan.as_ref().map(|plan| plan.size),
                artifact_bytes: plan.as_ref().map_or(0, |plan| {
                    plan.evaluation
                        .recipe()
                        .artifacts
                        .iter()
                        .map(|artifact| artifact.bytes.len() as u64)
                        .sum()
                }),
            },
        )?;
        let artifacts = ready_artifacts(service, asset_id.as_ref(), artifacts)?;

        let run = TaskRun {
            control: JobControl::new(),
            outcome: Arc::new(TaskOutcome::default()),
            task_id: task_id.to_owned(),
            locks,
        };
        let job_id = JobId::new();
        // A task that takes an asset may publish candidates generated against it as it is now.
        let sink = match &asset_id {
            Some(asset_id) => Some(CandidateSink {
                store: service.candidates().clone(),
                job_id: job_id.clone(),
                module_id: module_id.to_owned(),
                task_id: task_id.to_owned(),
                basis: service.candidate_basis(asset_id)?,
                control: run.control.clone(),
            }),
            None => None,
        };
        let mut context =
            ModuleContext::new(module_id, self.config.secrets.clone(), run.control.clone())
                .with_settings(
                    effective_values(settings.as_ref()),
                    secret_fields(descriptor),
                )
                .with_artifacts(service.artifact_writer()?, run.outcome.clone())
                .with_analysis(self.analysis.clone());
        if let Some(sink) = sink {
            context = context.with_candidates(sink);
        }
        if let Some(profile) = profile {
            context = context.with_profile(
                profile_view(descriptor, profile),
                profile_secret_fields(descriptor),
            );
        }
        for (resource, path) in resources {
            context = context.with_resource(&resource, path);
        }
        for (capability, load) in runtimes {
            context =
                context.with_runtime(&capability, RuntimeGrant::new(self.runtime.clone(), load));
        }
        for artifact in artifacts {
            context = context.with_task_artifact(artifact);
        }
        if let Some(sensor) = sensor {
            context = context.with_sensor(sensor);
        }
        if let Some(plan) = plan {
            if let Some(identity) = identity {
                context = context.with_identity(identity);
            }
            context = context.with_read(GrantedRead {
                plan,
                reads: self.reads.clone(),
            });
        }
        let permission = (!granted.is_empty()).then(|| {
            let mut permission = super::super::permission_watch::PermissionGuard::new(
                self.grants.as_ref().expect("admitted grants").clone(),
                self.settings.as_ref().expect("admitted settings").clone(),
                descriptor.clone(),
                granted.iter().map(|entry| entry.grant.clone()).collect(),
                run.control.clone(),
            );
            for entry in &granted {
                if let (GrantScope::Remote(scope), Some(endpoint)) = (&entry.scope, &entry.endpoint)
                {
                    permission = permission.pin_endpoint(&scope.profile_id, endpoint);
                }
            }
            permission
        });
        if let Some(permission) = &permission {
            context = context.with_permission(permission.clone());
        }
        let mut grant_ids = Vec::with_capacity(granted.len());
        for Granted {
            capability,
            scope,
            endpoint,
            grant,
        } in granted
        {
            grant_ids.push(grant.grant_id);
            context = match (scope, endpoint) {
                (GrantScope::Remote(scope), Some(endpoint)) => {
                    // The disclosed data is the asset's current entry as it is now, bound here and
                    // sampled on the worker: a point through a spatial layer evaluates a whole
                    // tile, which 64 samples must not cost the owner.
                    let data = match scope.data {
                        DataClass::SampleGrid8 => {
                            DisclosedData::new(scope.data, service.sample_plan(&scope.asset_id)?)
                        }
                    };
                    let adapter = adapter(descriptor, &scope.adapter)?.clone();
                    let credential = (adapter.auth == AdapterAuth::Bearer)
                        .then(|| profile_secret_fields(descriptor).into_iter().next())
                        .flatten();
                    context.with_send(
                        &capability.id,
                        GrantedSend {
                            transport: self.transport.clone(),
                            endpoint,
                            adapter,
                            credential,
                            data,
                        },
                    )
                }
                _ => {
                    return Err(Error::internal("a granted scope has no request to send"));
                }
            };
        }
        let work: Work = {
            let registry = registry.clone();
            let module_id = module_id.to_owned();
            let task_id = task_id.to_owned();
            let outcome = run.outcome.clone();
            Box::new(move || {
                let module = registry.capabilities(&module_id).ok_or_else(|| {
                    Error::internal(format!("module {module_id} is not registered"))
                })?;
                let result = module.run_task(&task_id, &checked, &context)?;
                // A task asked to stop as it finished counts as cancelled: what it published is
                // not recorded.
                context.revalidate()?;
                context.checkpoint()?;
                Ok(json!({"result": result, "artifacts": outcome.published_ids()}))
            })
        };
        // Only live tasks are kept; a queued task removed by its lane never reports back.
        self.tasks.retain(|job_id, _| {
            jobs.read(job_id)
                .is_some_and(|record| !record.status.is_finished())
        });
        if let Some(permission) = permission {
            self.permissions.register(job_id.clone(), permission)?;
        }
        let job = jobs
            .submit(
                NewJob {
                    job_id: job_id.clone(),
                    kind: JobKind::Task,
                    module_id: Some(module_id.to_owned()),
                    resource_id: None,
                    asset_id,
                    origin: Some(origin.clone()),
                    grants: grant_ids,
                    activity: None,
                },
                run.control.clone(),
                work,
            )
            .inspect_err(|_| self.permissions.remove(&job_id))?;
        self.tasks.insert(job.job_id.clone(), run);
        Ok(json!({"job_id": job.job_id, "status": job.status}))
    }

    /// A task's result as its job should record it. A success that arrives after the task was asked
    /// to stop is `cancelled`; otherwise every artifact it published is recorded in the catalog
    /// before the job reads succeeded, and a recording that fails fails the job. A failed or
    /// cancelled task records nothing, so what it wrote stays an unreferenced file.
    pub(super) fn task_result(
        &mut self,
        jobs: &Jobs,
        service: &mut EditorService,
        job_id: &JobId,
        result: Result<Value, Error>,
    ) -> Result<Value, Error> {
        let Some(run) = self.tasks.remove(job_id) else {
            return result;
        };
        let running = jobs
            .read(job_id)
            .is_some_and(|record| record.status == JobStatus::Running);
        if !running {
            return result;
        }
        let value = match result {
            Ok(_) if run.control.is_cancelled() => return Err(run.control.cancelled_error()),
            other => other?,
        };
        for (record, prepared) in run.outcome.take_published() {
            service.register_artifact(record, prepared, true)?;
        }
        Ok(value)
    }

    /// Forget a task that will never report back.
    pub(super) fn forget_task(&mut self, job_id: &JobId) {
        self.tasks.remove(job_id);
    }

    /// The task that holds `asset_id` locked now: one whose job is queued or running. A cancelled
    /// job releases its lock at once, though its worker stops only at its next step boundary,
    /// since nothing it makes after that can reach the recipe. `O(live tasks)`, which is one
    /// lane's worth.
    pub(crate) fn locking_task(&self, jobs: &Jobs, asset_id: &AssetId) -> Option<LockingTask> {
        self.tasks.iter().find_map(|(job_id, run)| {
            (run.locks.as_ref() == Some(asset_id)
                && !run.control.is_cancelled()
                && jobs
                    .read(job_id)
                    .is_some_and(|record| !record.status.is_finished()))
            .then(|| LockingTask {
                job_id: job_id.clone(),
                method: format!("{TASK_PREFIX}{}", run.task_id),
            })
        })
    }
}

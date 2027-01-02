//! The desktop's module capability driver. A gesture on a capability block, on a task control or
//! on the consent notice becomes one [`Operation`], and one owner round trip runs it off the update
//! loop through the same methods the JSON API dispatches: the `module.*` methods, `task.<id>` and
//! `job.*`. Every round trip ends with one `module.status` read of that module alone, which is the
//! narrowest completion path that keeps the block honest. A settings write answers with the fresh
//! settings itself, so it needs no second read; one that meets a newer revision reads them again
//! and says so on the block's one status line.
//!
//! Jobs are followed by a reader that exists only while a job the desktop tracks is queued or
//! running, and that sends the desktop a message only when a job's record changes or the job ends
//! (see [`Editor::capability_reader_subscription`]). A `consent-required` answer opens the consent
//! notice; Allow grants exactly the scope the core named, with this client's permission authority,
//! and retries the refused operation once. A refused setup install opens the setup sheet instead,
//! whose Download grants every scope it names and asks for the setup again, once. Every request
//! the desktop records is redacted first.
use crate::{
    app::{
        Editor,
        evidence::{CapabilityAction, CapabilityStep, Reference},
        job_reads::{self, Pass, Reader, Watch},
        message::{Message, action::ActionMessage, capability::CapabilityMessage},
        tasks::{self, mutation, owner_task, request},
    },
    state::{
        capabilities::{
            Consent, ModuleStatus, OpenConsent, Operation, SetupConsent, TaskPhase, TaskRun,
            declares, missing_resource, one_steps, task_profile,
        },
        control_tree::walk,
        fields,
        fill_setup::SetupAction,
        models::ModelRequest,
        tools,
    },
};
use iced::{Subscription, Task, futures::stream::BoxStream};
use luxforge_core::{
    AssetId, ClientId, ModuleDescriptor, OwnerHandle, ParameterKind,
    capabilities::{
        grants,
        host::{self, TASK_PREFIX},
        resources::{self, ResourceState},
        runtime,
        settings::{self, SettingsRead},
    },
    jobs::{JOB_CANCEL, JOB_READ, JobRecord},
    redact_params,
};
use serde_json::{Map, Value, json};

#[cfg(test)]
use crate::app::job_reads::Verdict;
pub(crate) use tasks::CallError;

/// How many times a task retries after its source or artifacts were prepared.
const PREPARATION_RETRIES: usize = 4;

/// What one round trip came to.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    Done(Value),
    /// The core asked for consent before any work started: open the notice, and retry this
    /// operation once if the person allows it.
    Consent {
        consent: Box<Consent>,
        retry: Box<Operation>,
    },
    /// A setup install needs grants: open the setup sheet.
    SetupConsent(Box<SetupConsent>),
    /// A settings write met a newer revision; the settings were read again.
    Conflict(String),
    Failed(CallError),
}

/// One finished round trip, back on the update loop.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    pub(crate) module_id: String,
    /// The operation the outcome answers. After Allow or Don't allow it is the refused operation,
    /// so the answer is routed exactly as a first try would be.
    pub(crate) op: Operation,
    /// The notice Allow or Don't allow answered, when this round trip was one.
    pub(crate) consent: Option<(bool, Box<Consent>)>,
    pub(crate) outcome: Outcome,
    pub(crate) settings: Option<SettingsRead>,
    pub(crate) status: Result<ModuleStatus, String>,
    /// The job the operation started, read once after it was queued.
    pub(crate) job: Option<JobRecord>,
    /// The jobs a setup install queued, each read once.
    pub(crate) jobs: Vec<JobRecord>,
    /// The setup sheet's answer this round trip was, with the setup it asked for.
    pub(crate) setup_answer: Option<(bool, String)>,
    /// Every request sent, redacted, for the event log.
    pub(crate) sent: Vec<Value>,
}

/// One request through the desktop's one call helper, recorded redacted before it is sent.
fn call(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
    sent: &mut Vec<Value>,
) -> Result<Value, CallError> {
    sent.push(json!({"method": method, "params": redact_params(method, &params)}));
    tasks::call_detailed(owner, client, method, params)
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// What a failure means for the block: consent, or a plain failure whose message is its status
/// line (a `not-ready` answer names what is missing in its message).
fn classify(error: CallError, retry: &Operation) -> Outcome {
    let setup = error
        .data
        .as_ref()
        .and_then(|data| data.get("consent"))
        .filter(|consent| consent.get("setup").is_some());
    if error.code == "consent-required"
        && let Some(Ok(consent)) = setup.cloned().map(parse::<SetupConsent>)
    {
        return Outcome::SetupConsent(Box::new(consent));
    }
    if error.code == "consent-required"
        && let Some(Ok(consent)) = error
            .data
            .as_ref()
            .and_then(|data| data.get("consent"))
            .cloned()
            .map(parse::<Consent>)
    {
        return Outcome::Consent {
            consent: Box::new(consent),
            retry: Box::new(retry.clone()),
        };
    }
    Outcome::Failed(error)
}

/// A stale revision or visible publication needs authoritative settings readback before the
/// error is shown. A durability failure remains a failure, with its structured data intact.
pub(super) fn settings_failure(error: CallError, read: impl FnOnce()) -> Outcome {
    if error.code == "conflict" || error.published() {
        read();
    }
    if error.code == "conflict" {
        Outcome::Conflict(error.message)
    } else {
        Outcome::Failed(error)
    }
}

/// Send `requests` (`{method, params}` each) in order and answer the last one's result. With
/// `through`, every request is sent and the first failure is answered; otherwise the first failure
/// stops the rest.
fn send_all(
    owner: &OwnerHandle,
    client: ClientId,
    requests: Vec<Value>,
    through: bool,
    sent: &mut Vec<Value>,
) -> Result<Value, CallError> {
    let mut last = Ok(Value::Null);
    for request in requests {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let answer = call(owner, client, &method, request["params"].clone(), sent);
        match answer {
            Err(error) if !through => return Err(error),
            answer if last.is_ok() => last = answer,
            _ => {}
        }
    }
    last
}

/// Run one operation's own requests and say what they came to. A settings write puts the fresh
/// settings it answers with into `settings`.
fn perform(
    owner: &OwnerHandle,
    client: ClientId,
    module_id: &str,
    op: &Operation,
    sent: &mut Vec<Value>,
    settings: &mut Option<SettingsRead>,
) -> Outcome {
    let mut read = |sent: &mut Vec<Value>| {
        if let Ok(read) = call(
            owner,
            client,
            settings::READ,
            json!({"module_id": module_id}),
            sent,
        ) {
            *settings = parse(read).ok();
        }
    };
    let result = match op {
        Operation::Load => {
            read(sent);
            Ok(Value::Null)
        }
        Operation::Refresh => Ok(Value::Null),
        Operation::Set {
            field,
            value,
            revision,
        } => {
            let params = json!({
                "module_id": module_id,
                "values": {field.as_str(): value},
                "mutation": mutation(*revision),
            });
            match call(owner, client, settings::SET, params, sent) {
                Ok(answer) => {
                    *settings = parse(answer["settings"].clone()).ok();
                    Ok(answer)
                }
                Err(error) => return settings_failure(error, || read(sent)),
            }
        }
        Operation::Install { resource } => call(
            owner,
            client,
            resources::INSTALL,
            json!({"module_id": module_id, "resource_id": resource, "mutation": request()}),
            sent,
        ),
        Operation::Remove { resource } => call(
            owner,
            client,
            resources::REMOVE,
            json!({"module_id": module_id, "resource_id": resource, "mutation": request()}),
            sent,
        ),
        Operation::Unload { resource } => call(
            owner,
            client,
            runtime::UNLOAD,
            json!({"module_id": module_id, "resource_id": resource}),
            sent,
        ),
        Operation::Cancel { job } => call(owner, client, JOB_CANCEL, json!({"job_id": job}), sent),
        // The setup group's buttons, through the requests their Copy as JSON request shows.
        Operation::InstallSetup { setup } => send_all(
            owner,
            client,
            SetupAction::Install {
                module_id: module_id.to_owned(),
                setup: setup.clone(),
            }
            .requests(|| json!(request())),
            false,
            sent,
        ),
        Operation::CancelJobs { jobs } => send_all(
            owner,
            client,
            SetupAction::Cancel {
                module_id: module_id.to_owned(),
                setup: String::new(),
                jobs: jobs.clone(),
            }
            .requests(|| json!(request())),
            true,
            sent,
        ),
        Operation::RemoveResources { resources } => send_all(
            owner,
            client,
            ModelRequest::Remove.requests(module_id, resources, || json!(request())),
            true,
            sent,
        ),
        Operation::SetupConsent { allow, consent } => {
            // Download grants every scope and asks for the setup again, exactly once: a retry that
            // asks for consent again opens a new sheet. Not now denies each.
            let answer = send_all(
                owner,
                client,
                consent.requests(*allow, || json!(request())),
                false,
                sent,
            );
            return match answer {
                Ok(answer) => Outcome::Done(answer),
                Err(error) if *allow => classify(
                    error,
                    &Operation::InstallSetup {
                        setup: consent.setup.clone(),
                    },
                ),
                Err(error) => Outcome::Failed(error),
            };
        }
        Operation::RunTask {
            task,
            asset,
            profile,
        } => {
            let mut params = Map::new();
            if let Some(asset) = asset {
                params.insert("asset_id".into(), json!(asset));
            }
            if let Some(profile) = profile {
                params.insert("profile_id".into(), json!(profile));
            }
            // One press is one request: asking again after a preparation keeps its request_id.
            params.insert("mutation".into(), json!(request()));
            let method = format!("{TASK_PREFIX}{task}");
            let mut attempt = 0;
            loop {
                match call(owner, client, &method, Value::Object(params.clone()), sent) {
                    // The source or an artifact is not prepared yet: wait for that job through the
                    // same wait a preview uses, and ask again.
                    Err(error)
                        if error.code == "preparation-required"
                            && attempt < PREPARATION_RETRIES =>
                    {
                        attempt += 1;
                        let job = error
                            .job_id
                            .clone()
                            .unwrap_or_else(|| error.message.clone());
                        sent.push(json!({"method": JOB_READ, "params": {"job_id": job}}));
                        if let Err(error) = tasks::wait_source_job(owner, client, &job) {
                            break Err(error);
                        }
                    }
                    other => break other,
                }
            }
        }
        Operation::Consent {
            allow,
            consent,
            retry,
        } => {
            // Allow and Don't allow are one press each, so each is a new request.
            let answer = json!({
                "module_id": consent.module_id,
                "capability": consent.capability,
                "scope": consent.scope,
                "mutation": request(),
            });
            if !*allow {
                return match call(owner, client, grants::DENY, answer, sent) {
                    Ok(answer) => Outcome::Done(answer),
                    Err(error) => Outcome::Failed(error),
                };
            }
            if let Err(error) = call(owner, client, grants::GRANT, answer, sent) {
                return Outcome::Failed(error);
            }
            return match retry {
                // Exactly once: a retry that asks for another consent opens a new notice.
                Some(retry) => perform(owner, client, module_id, retry, sent, settings),
                None => Outcome::Done(Value::Null),
            };
        }
    };
    match result {
        Ok(answer) => Outcome::Done(answer),
        Err(error) => classify(error, op),
    }
}

/// One whole round trip: the operation, one read of a job it started, and the module's status.
pub(crate) fn run(
    owner: &OwnerHandle,
    client: ClientId,
    module_id: String,
    op: Operation,
) -> Answer {
    let mut sent = Vec::new();
    let mut settings = None;
    let outcome = perform(owner, client, &module_id, &op, &mut sent, &mut settings);
    // An answer to the notice is routed as the refused operation it answers: after Allow the
    // outcome is the retry's, and after Don't allow that operation's run ends.
    let (routed, consent, setup_answer) = match &op {
        Operation::Consent {
            allow,
            consent,
            retry,
        } => (
            retry.as_deref().unwrap_or(&op).clone(),
            Some((*allow, consent.clone())),
            None,
        ),
        // Download is routed as the setup install it asked for again.
        Operation::SetupConsent {
            allow: true,
            consent,
        } => (
            Operation::InstallSetup {
                setup: consent.setup.clone(),
            },
            None,
            Some((true, consent.setup.clone())),
        ),
        Operation::SetupConsent {
            allow: false,
            consent,
        } => (op.clone(), None, Some((false, consent.setup.clone()))),
        _ => (op.clone(), None, None),
    };
    let job = match &outcome {
        Outcome::Done(answer) => answer["job_id"].as_str().and_then(|job| {
            call(owner, client, JOB_READ, json!({"job_id": job}), &mut sent)
                .ok()
                .and_then(|record| parse::<JobRecord>(record).ok())
        }),
        _ => None,
    };
    // A setup install's jobs, each read once, so the reader follows them from the first frame.
    let jobs = match (&routed, &outcome) {
        (Operation::InstallSetup { .. }, Outcome::Done(answer)) => answer["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|queued| queued["job_id"].as_str())
            .filter_map(|job| {
                call(owner, client, JOB_READ, json!({"job_id": job}), &mut sent)
                    .ok()
                    .and_then(|record| parse::<JobRecord>(record).ok())
            })
            .collect(),
        _ => Vec::new(),
    };
    let status = call(
        owner,
        client,
        host::STATUS,
        json!({"module_id": module_id}),
        &mut sent,
    )
    .map_err(|error| error.to_string())
    .and_then(parse::<ModuleStatus>);
    Answer {
        module_id,
        op: routed,
        consent,
        outcome,
        settings,
        status,
        job,
        jobs,
        setup_answer,
        sent,
    }
}

/// `job.read` for one tracked job.
#[cfg(test)]
pub(crate) fn read_job(
    owner: &OwnerHandle,
    client: ClientId,
    job: &str,
) -> Result<JobRecord, String> {
    tasks::call_detailed(owner, client, JOB_READ, json!({"job_id": job}))
        .map_err(|error| error.to_string())
        .and_then(parse::<JobRecord>)
}

/// What a reader of capability jobs sends: each read that is news, by module and job.
pub(crate) type Polled = Vec<(String, String, Result<JobRecord, String>)>;

/// A stable reader for one capability job; changing the tracked set keeps unrelated readers.
pub(crate) fn capability_reads(reader: &Reader<(String, String)>) -> BoxStream<'static, Message> {
    let (owner, client) = (reader.owner.clone(), reader.client);
    let (module, job) = reader.identity.clone();
    let visible = reader.presentation_visible;
    let state = std::sync::Arc::new(std::sync::Mutex::new((None, Watch::default())));
    job_reads::reads(move || {
        let (owner, module, job) = (owner.clone(), module.clone(), job.clone());
        let (previous, mut watch) = std::mem::take(&mut *state.lock().expect("capability reader"));
        let state = state.clone();
        async move {
            let result = job_reads::wait(&owner, client, &job, previous).await;
            let (next, result) = match result {
                Ok((change, value)) => (Some(change), Ok(value)),
                Err(error) => (previous, Err(error)),
            };
            let verdict = watch.observe_filtered(
                &result,
                |record| !matches!(record["status"].as_str(), Some("queued" | "running")),
                |one, two| {
                    if visible {
                        one == two
                    } else {
                        job_reads::same_without_progress(one, two)
                    }
                },
            );
            *state.lock().expect("capability reader") = (next, watch);
            Pass::of(verdict, || {
                Message::Capability(CapabilityMessage::Polled(vec![(
                    module,
                    job,
                    result.and_then(|value| {
                        serde_json::from_value(value).map_err(|error| error.to_string())
                    }),
                )]))
            })
        }
    })
}

/// One pass of the reader of capability jobs: read each job it still follows and send, in one
/// message, only the reads that are news. A live record is news when it is the job's first or
/// differs from the one sent before it (progress included); a job that ended, or whose read
/// failed, is sent once and read no more, and the reader ends with its last job. The message is
/// the one the desktop applies entry by entry, so it needs only the entries that changed.
#[cfg(test)]
pub(crate) fn capability_pass(
    jobs: Vec<(String, String)>,
    mut read: impl FnMut(&str) -> Result<JobRecord, String>,
) -> impl FnMut() -> Pass<Message> {
    let mut watches: Vec<_> = jobs
        .into_iter()
        .map(|(module, job)| (module, job, Watch::default()))
        .collect();
    move || {
        let mut news: Polled = Vec::new();
        for (module, job, watch) in watches.iter_mut().filter(|(_, _, watch)| !watch.finished()) {
            let result = read(job);
            if watch.observe(&result, |record| record.status.is_finished()) != Verdict::Skip {
                news.push((module.clone(), job.clone(), result));
            }
        }
        if news.is_empty() {
            return Pass::Quiet;
        }
        let message = Message::Capability(CapabilityMessage::Polled(news));
        if watches.iter().all(|(_, _, watch)| watch.finished()) {
            Pass::Last(message)
        } else {
            Pass::Send(message)
        }
    }
}

/// The next step of a one-step control's run.
enum Step {
    Run,
    Apply,
    Stop,
    Fail(String),
}

/// Whether the module declares its control of `task` as one step.
fn is_one_step(module: &ModuleDescriptor, task: &str) -> bool {
    one_steps(module).any(|control| control.task == task)
}

impl Editor {
    /// Start one owner round trip for a module. Nothing runs on the update loop but this.
    pub(crate) fn capability_op(&mut self, module_id: &str, op: Operation) -> Task<Message> {
        self.capabilities.module_mut(module_id).pending += 1;
        #[cfg(test)]
        self.capability_started
            .push((module_id.to_owned(), op.clone()));
        let owner = self.owner.clone();
        let client = self.client;
        let module = module_id.to_owned();
        owner_task(
            move || run(&owner, client, module, op),
            |answer| Message::Capability(CapabilityMessage::Answered(Box::new(answer))),
        )
    }

    /// Read settings and status for every expanded capability section that has never been read,
    /// the first time it is shown, or `None` when there is none. Discovery reads nothing; a
    /// section that is never opened costs nothing.
    pub(crate) fn request_capability_loads(&mut self) -> Option<Task<Message>> {
        let wanted: Vec<String> = self
            .workspace
            .tools
            .all()
            .filter(|section| section.expanded)
            .flat_map(|section| {
                // A one-step control shows no block, yet its button's note and first step read
                // the status as a block would. Its module may be one the section draws a group of.
                let own = section.capability.is_some().then_some(&section.module_id);
                own.into_iter()
                    .chain(walk(&section.controls).filter_map(|control| match control {
                        tools::ControlModel::Task(task) if task.one_step.is_some() => {
                            Some(&task.module_id)
                        }
                        tools::ControlModel::TaskChoice(choice) => Some(&choice.control.module_id),
                        _ => None,
                    }))
            })
            .filter(|module| {
                let state = self.capabilities.module(module);
                state.settings.is_none()
                    && state.status.is_none()
                    && state.message.is_none()
                    && state.pending == 0
            })
            .cloned()
            .collect();
        (!wanted.is_empty()).then(|| {
            Task::batch(
                wanted
                    .into_iter()
                    .map(|module| self.capability_op(&module, Operation::Load))
                    .collect::<Vec<_>>(),
            )
        })
    }

    /// Read settings and status again for every loaded capability module, after another client
    /// changed something through a capability method.
    pub(crate) fn reload_capabilities(&mut self) -> Task<Message> {
        let loaded: Vec<String> = self
            .capabilities
            .modules
            .iter()
            .filter(|(_, state)| state.settings.is_some() || state.status.is_some())
            .map(|(module, _)| module.clone())
            .collect();
        Task::batch(
            loaded
                .into_iter()
                .map(|module| self.capability_op(&module, Operation::Load))
                .collect::<Vec<_>>(),
        )
    }

    /// Each job's subscription identity survives changes to the other tracked jobs.
    pub(crate) fn capability_reader_subscription(&self) -> Option<Subscription<Message>> {
        self.capabilities.live().then(|| {
            Subscription::batch(self.capabilities.live_jobs().into_iter().map(|identity| {
                Subscription::run_with(
                    Reader {
                        identity,
                        owner: self.owner.clone(),
                        client: self.client,
                        presentation_visible: self.visibility.sampling_allowed(),
                    },
                    capability_reads,
                )
            }))
        })
    }

    /// A task run's result belongs to the asset it ran for: another asset clears every run.
    pub(crate) fn capabilities_asset_changed(&mut self, asset: &AssetId) {
        for state in self.capabilities.modules.values_mut() {
            state
                .tasks
                .retain(|_, run| run.asset.as_ref().is_none_or(|ran| ran == asset));
        }
    }

    fn capability_module(&self, module_id: &str) -> Option<&ModuleDescriptor> {
        tools::module_of(&self.modules, module_id).filter(|module| declares(module))
    }

    /// A module-level setting written from the form, or the reason it cannot be sent, on the
    /// block's status line.
    fn write_setting(&mut self, module_id: &str, field: String, value: Value) -> Task<Message> {
        let state = self.capabilities.module(module_id);
        let revision = match (state.pending, state.revision()) {
            (0, Some(revision)) => Ok(revision),
            (0, None) => Err("The module's settings have not been read yet".to_owned()),
            _ => Err("Waiting for the last change".to_owned()),
        };
        match revision {
            Ok(revision) => self.capability_op(
                module_id,
                Operation::Set {
                    field,
                    value,
                    revision,
                },
            ),
            Err(reason) => self.capability_refused(module_id, reason),
        }
    }

    /// A gesture that sends nothing: its reason goes on the block's status line and the status bar.
    fn capability_refused(&mut self, module_id: &str, reason: String) -> Task<Message> {
        self.capabilities.module_mut(module_id).message = Some(reason.clone());
        self.status.text = reason;
        Task::none()
    }

    pub(crate) fn capability_update(&mut self, message: CapabilityMessage) -> Task<Message> {
        match message {
            CapabilityMessage::FieldText {
                module_id,
                field,
                text,
            } => {
                self.capabilities
                    .module_mut(&module_id)
                    .edits
                    .insert(field, text);
            }
            CapabilityMessage::FieldCommit { module_id, field } => {
                let Some(text) = self
                    .capabilities
                    .module(&module_id)
                    .edits
                    .get(&field)
                    .cloned()
                else {
                    return Task::none();
                };
                // Typed text is read back exactly as a module control's text is, against the same
                // parameter declaration; an emptied endpoint returns the field to having no value,
                // and any other endpoint text is sent for the transport policy to classify.
                let declared = self
                    .capability_module(&module_id)
                    .and_then(|module| module.settings.as_ref())
                    .and_then(|settings| settings.field(&field));
                let value = match declared {
                    Some(declared) if declared.is_endpoint() => match text.trim() {
                        "" => Ok(Value::Null),
                        trimmed => Ok(Value::from(trimmed)),
                    },
                    Some(declared)
                        if matches!(
                            declared.kind(),
                            ParameterKind::Number { .. }
                                | ParameterKind::Integer { .. }
                                | ParameterKind::String { .. }
                        ) =>
                    {
                        fields::parse_field(&declared.parameter, &text)
                    }
                    Some(_) => Err(format!("{field} is not a typed field")),
                    None => Err(format!("{module_id} declares no setting {field}")),
                };
                return match value {
                    Ok(value) => self.write_setting(&module_id, field, value),
                    Err(reason) => self.capability_refused(&module_id, reason),
                };
            }
            CapabilityMessage::FieldValue {
                module_id,
                field,
                value,
            } => return self.write_setting(&module_id, field, value),
            CapabilityMessage::Install {
                module_id,
                resource,
            } => return self.capability_op(&module_id, Operation::Install { resource }),
            CapabilityMessage::Remove {
                module_id,
                resource,
            } => return self.capability_op(&module_id, Operation::Remove { resource }),
            CapabilityMessage::Unload {
                module_id,
                resource,
            } => return self.capability_op(&module_id, Operation::Unload { resource }),
            CapabilityMessage::CopyModelRequest {
                module_id,
                resources,
                request: kind,
            } => {
                self.view_state.menu = None;
                let copied =
                    one_or_many(kind.requests(&module_id, &resources, || json!(request())));
                return self.copy_requests("model_request_copied", copied);
            }
            CapabilityMessage::Cancel { module_id, job } => {
                return self.capability_op(&module_id, Operation::Cancel { job });
            }
            CapabilityMessage::Setup(action) => {
                self.view_state.menu = None;
                let module_id = action.module_id().to_owned();
                let op = match action {
                    SetupAction::Install { setup, .. } => Operation::InstallSetup { setup },
                    SetupAction::Cancel { jobs, .. } => Operation::CancelJobs { jobs },
                };
                return self.capability_op(&module_id, op);
            }
            CapabilityMessage::CopySetupRequest(action) => {
                self.view_state.menu = None;
                let copied = one_or_many(action.requests(|| json!(request())));
                return self.copy_requests("setup_request_copied", copied);
            }
            CapabilityMessage::RemoveResources {
                module_id,
                resources,
            } => return self.capability_op(&module_id, Operation::RemoveResources { resources }),
            CapabilityMessage::RunTask { module_id, task } => {
                return match self.task_operation(&module_id, &task) {
                    Ok(op) => {
                        let Operation::RunTask { asset, profile, .. } = &op else {
                            return Task::none();
                        };
                        // A one-step control fetches what its task lacks first.
                        let missing = self.one_step_missing(&module_id, &task);
                        let run = TaskRun {
                            asset: asset.clone(),
                            profile: profile.clone(),
                            phase: match &missing {
                                Some(resource) => TaskPhase::Installing(resource.clone()),
                                None => TaskPhase::Requesting,
                            },
                            applied: false,
                        };
                        let op = missing.map_or(op, |resource| Operation::Install { resource });
                        self.capabilities
                            .module_mut(&module_id)
                            .tasks
                            .insert(task, run);
                        self.capability_op(&module_id, op)
                    }
                    Err(reason) => {
                        self.status.text = reason;
                        Task::none()
                    }
                };
            }
            CapabilityMessage::ChooseTask { module_id, task } => {
                let asset = self
                    .document
                    .state
                    .as_ref()
                    .map(|state| state.asset.id.clone());
                let held = self.held_choice(&module_id, &task);
                let state = self.capabilities.module_mut(&module_id);
                // What an earlier run had to say is about the other version.
                state
                    .tasks
                    .retain(|_, run| !matches!(run.phase, TaskPhase::Failed { .. }));
                state.chosen = Some((asset.filter(|_| held.is_none()), task));
                if let Some((action, preset)) = held {
                    return self.dispatch(Message::Action(ActionMessage::Run { action, preset }));
                }
            }
            CapabilityMessage::Apply { module_id, task } => {
                return match self.apply_preset(&module_id, &task) {
                    Ok((action, preset)) => {
                        self.dispatch(Message::Action(ActionMessage::Run { action, preset }))
                    }
                    Err(reason) => {
                        self.status.text = reason;
                        Task::none()
                    }
                };
            }
            CapabilityMessage::CopyTaskRequest { module_id, task } => {
                self.view_state.menu = None;
                return match self.task_operation(&module_id, &task) {
                    Ok(Operation::RunTask {
                        task,
                        asset,
                        profile,
                    }) => {
                        let mut params = Map::new();
                        if let Some(asset) = asset {
                            params.insert("asset_id".into(), json!(asset));
                        }
                        if let Some(profile) = profile {
                            params.insert("profile_id".into(), json!(profile));
                        }
                        params.insert("mutation".into(), json!(request()));
                        let method = format!("{TASK_PREFIX}{task}");
                        let params = redact_params(&method, &Value::Object(params));
                        self.status.text = format!("Copied the {method} request");
                        iced::clipboard::write(
                            serde_json::to_string_pretty(
                                &json!({"method": method, "params": params}),
                            )
                            .unwrap_or_default(),
                        )
                    }
                    Ok(_) => Task::none(),
                    Err(reason) => {
                        self.status.text = reason;
                        Task::none()
                    }
                };
            }
            CapabilityMessage::Consent(allow) => {
                if let Some(consent) = self.capabilities.setup_consent.take() {
                    let module_id = consent.module_id.clone();
                    return self.capability_op(
                        &module_id,
                        Operation::SetupConsent {
                            allow,
                            consent: Box::new(consent),
                        },
                    );
                }
                let Some(OpenConsent { consent, retry }) = self.capabilities.consent.take() else {
                    return Task::none();
                };
                let module_id = consent.module_id.clone();
                return self.capability_op(
                    &module_id,
                    Operation::Consent {
                        allow,
                        consent: Box::new(consent),
                        retry: retry.map(Box::new),
                    },
                );
            }
            CapabilityMessage::Answered(answer) => {
                let module_id = answer.module_id.clone();
                self.capability_answered(*answer);
                return self.continue_one_step(&module_id);
            }
            CapabilityMessage::Polled(polled) => {
                let modules: Vec<String> =
                    polled.iter().map(|(module, ..)| module.clone()).collect();
                let refreshed = self.capability_polled(polled);
                let next = modules
                    .iter()
                    .map(|module| self.continue_one_step(module))
                    .collect::<Vec<_>>();
                return Task::batch([refreshed, Task::batch(next)]);
            }
        }
        Task::none()
    }

    /// Copy `copied`, one request or several in order, and say so.
    fn copy_requests(&mut self, event: &'static str, copied: Value) -> Task<Message> {
        let first = match &copied {
            Value::Array(requests) => requests.first(),
            one => Some(one),
        };
        self.status.text = format!(
            "Copied the {} request",
            first
                .and_then(|request| request["method"].as_str())
                .unwrap_or_default()
        );
        self.event(event, || copied.clone());
        iced::clipboard::write(serde_json::to_string_pretty(&copied).unwrap_or_default())
    }

    /// The `task.<id>` operation a press on the task control sends right now: the open asset when
    /// the task takes one, and the profile it would use.
    fn task_operation(&self, module_id: &str, task: &str) -> Result<Operation, String> {
        let module = self
            .capability_module(module_id)
            .ok_or_else(|| format!("{module_id} declares no capabilities"))?;
        let declared = module
            .task(task)
            .ok_or_else(|| format!("{} declares no task {task}", module.title))?;
        let asset = match (declared.asset, &self.document.state) {
            (true, Some(state)) => Some(state.asset.id.clone()),
            (true, None) => return Err("No photo is open".into()),
            (false, _) => None,
        };
        let profile = task_profile(self.capabilities.module(module_id), declared.profile);
        if declared.profile && profile.is_none() {
            return Err("Create a profile with module.profile.create first".into());
        }
        Ok(Operation::RunTask {
            task: task.to_owned(),
            asset,
            profile,
        })
    }

    /// The missing resource a press on the module's one-step control for `task` downloads first.
    fn one_step_missing(&self, module_id: &str, task: &str) -> Option<String> {
        let module = self.capability_module(module_id)?;
        is_one_step(module, task).then_some(())?;
        let state = self.capabilities.module(module_id);
        missing_resource(module, module.task(task)?, state).map(|row| row.id.clone())
    }

    /// Take each run of a one-step control to its next step, as the requests a client sends one by
    /// one: its task once the download is installed, and its apply action once the task has a
    /// result. A download that was declined or stopped ends the run, and one that failed fails it.
    pub(super) fn continue_one_step(&mut self, module_id: &str) -> Task<Message> {
        let Some(module) = self.capability_module(module_id) else {
            return Task::none();
        };
        let state = self.capabilities.module(module_id);
        let asking = self
            .capabilities
            .consent
            .as_ref()
            .is_some_and(|open| open.consent.module_id == module_id);
        let mut next = None;
        for (task, run) in &state.tasks {
            if !is_one_step(module, task) {
                continue;
            }
            match &run.phase {
                TaskPhase::Installing(resource) if state.pending == 0 && !asking => {
                    let row = state
                        .status
                        .as_ref()
                        .and_then(|status| status.resources.iter().find(|row| row.id == *resource));
                    let step = match row.map(|row| row.state) {
                        Some(ResourceState::Installing) => continue,
                        Some(ResourceState::Installed) => Step::Run,
                        Some(ResourceState::Failed) => Step::Fail(
                            row.and_then(|row| row.error.as_ref())
                                .map_or("the download failed".into(), |error| {
                                    error.message.clone()
                                }),
                        ),
                        // Declined or stopped, unless the request itself failed.
                        _ => state.message.clone().map_or(Step::Stop, Step::Fail),
                    };
                    next = Some((task.clone(), step));
                }
                TaskPhase::Succeeded { .. } if !run.applied && !self.busy => {
                    next = Some((task.clone(), Step::Apply));
                }
                _ => continue,
            }
            break;
        }
        let Some((task, step)) = next else {
            return Task::none();
        };
        let module_id = module_id.to_owned();
        let state = self.capabilities.module_mut(&module_id);
        if let (Step::Apply, Some((on, _))) = (&step, &mut state.chosen) {
            // The photo is about to use it; the next one starts from the same choice.
            *on = None;
        }
        let tasks = &mut state.tasks;
        match step {
            Step::Run => self.capability_update(CapabilityMessage::RunTask { module_id, task }),
            Step::Apply => {
                if let Some(run) = tasks.get_mut(&task) {
                    run.applied = true;
                }
                self.capability_update(CapabilityMessage::Apply { module_id, task })
            }
            Step::Stop => {
                tasks.remove(&task);
                Task::none()
            }
            Step::Fail(message) => {
                if let Some(run) = tasks.get_mut(&task) {
                    run.phase = TaskPhase::Failed {
                        code: "download".into(),
                        message,
                    };
                }
                Task::none()
            }
        }
    }

    /// The action and preset Apply commits: the task's declared apply action with its artifact.
    fn apply_preset(
        &self,
        module_id: &str,
        task: &str,
    ) -> Result<(String, Map<String, Value>), String> {
        let apply = self
            .capability_module(module_id)
            .and_then(|module| module.task(task))
            .and_then(|task| task.apply.clone())
            .ok_or_else(|| format!("{task} declares nothing to apply"))?;
        let asset = self.document.state.as_ref().map(|state| &state.asset.id);
        let artifact = self
            .capabilities
            .module(module_id)
            .tasks
            .get(task)
            .filter(|run| run.asset.is_none() || run.asset.as_ref() == asset)
            .and_then(|run| match &run.phase {
                TaskPhase::Succeeded { artifacts, .. } => artifacts.first().cloned(),
                _ => None,
            })
            .ok_or_else(|| "The task has no result to apply".to_owned())?;
        Ok((
            apply.action,
            [(apply.parameter, Value::from(artifact))]
                .into_iter()
                .collect(),
        ))
    }

    /// The action that uses `task`'s version of a one-step edit, when the photo holds its result.
    fn held_choice(&self, module_id: &str, task: &str) -> Option<(String, Map<String, Value>)> {
        let module = self.capability_module(module_id)?;
        let choice = one_steps(module)
            .find(|control| control.task == task)?
            .choice
            .as_ref()?;
        let apply = module.task(task)?.apply.as_ref()?;
        let held = self.controls.fields.get(&apply.action, &apply.parameter)?;
        (!held.is_empty()).then(|| {
            (
                apply.action.clone(),
                Map::from_iter([(choice.parameter.clone(), Value::from(choice.option.clone()))]),
            )
        })
    }

    fn capability_answered(&mut self, answer: Answer) {
        let Answer {
            module_id,
            op,
            consent,
            outcome,
            settings,
            status,
            job,
            jobs,
            setup_answer,
            sent,
        } = answer;
        self.event(
            "capability_answer",
            || json!({
                "module_id": module_id,
                "operation": op.name(),
                "consent": consent.as_ref().map(|(allow, consent)| json!({"allow": allow, "capability": consent.capability}))
                    .or_else(|| setup_answer.as_ref().map(|(allow, setup)| json!({"allow": allow, "setup": setup}))),
                "outcome": match &outcome {
                    Outcome::Done(_) => json!("done"),
                    Outcome::Consent { consent, .. } => json!({"consent-required": consent.capability}),
                    Outcome::SetupConsent(consent) => json!({"consent-required": {
                        "setup": consent.setup,
                        "grants": consent.grants.iter().map(|grant| &grant.capability).collect::<Vec<_>>(),
                    }}),
                    Outcome::Conflict(message) => json!({"conflict": message}),
                    Outcome::Failed(error) => json!({"failed": {"code": error.code, "message": error.message}}),
                },
                "job": job.as_ref().map(|job| json!({"job_id": job.job_id, "kind": job.kind, "status": job.status})),
                "jobs": jobs.iter().map(|job| json!({"job_id": job.job_id, "resource_id": job.resource_id, "status": job.status})).collect::<Vec<_>>(),
                "requests": sent,
            }),
        );
        let state = self.capabilities.module_mut(&module_id);
        state.pending = state.pending.saturating_sub(1);
        let settings_reconciled = settings.is_some();
        if let Some(settings) = settings {
            state.settings = Some(settings);
        }
        // The jobs this status reports ended. A run waiting on one takes its result here: once a
        // read has tracked the job as ended the job reader stops, so a read made for any other
        // reason — another client's change, or the owner's wake when this desktop's own task
        // ended — is the last the desktop hears of it.
        let mut ended = Vec::new();
        match status {
            Ok(status) => {
                for record in &status.jobs {
                    state.track(record.clone(), false);
                    if record.status.is_finished() {
                        ended.push(record.clone());
                    }
                }
                state.status = Some(status);
            }
            Err(error) => state.message = Some(error),
        }
        // A declined consent ends the run it was asked for.
        if let Some((false, declined)) = &consent
            && let Operation::RunTask { task, .. } = &op
            && let Some(run) = state.tasks.get_mut(task)
        {
            run.phase = TaskPhase::Failed {
                code: "consent-required".into(),
                message: format!("{} was not allowed", declined.capability),
            };
        }
        let run = match &op {
            Operation::RunTask { task, .. } => state.tasks.get_mut(task),
            _ => None,
        };
        match outcome {
            Outcome::Done(answer) => {
                state.message = None;
                if let Operation::Set { field, .. } = &op {
                    state.edits.remove(field);
                }
                // What this install set out to fetch is what the setup's one bar covers.
                if let Operation::InstallSetup { setup } = &op {
                    let queued = answer["jobs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|queued| {
                            Some((
                                queued["resource_id"].as_str()?.to_owned(),
                                queued["job_id"].as_str()?.to_owned(),
                            ))
                        })
                        .collect();
                    state.installs.insert(setup.clone(), queued);
                }
                if let Some(record) = &job {
                    if let Some(run) = run {
                        run.phase = TaskPhase::Job(record.job_id.as_str().to_owned());
                    }
                    state.track(record.clone(), true);
                }
                for record in &jobs {
                    state.track(record.clone(), true);
                }
            }
            Outcome::Consent { consent, retry } => {
                if let Some(run) = run {
                    run.phase = TaskPhase::Consent;
                }
                self.capabilities.setup_consent = None;
                self.capabilities.consent = Some(OpenConsent {
                    consent: *consent,
                    retry: Some(*retry),
                });
            }
            Outcome::SetupConsent(consent) => {
                self.capabilities.consent = None;
                self.capabilities.setup_consent = Some(*consent);
            }
            Outcome::Conflict(message) => {
                // The settings were read again: the form shows the other client's values, and the
                // one status line says why the typed value was not written.
                if let Operation::Set { field, .. } = &op {
                    state.edits.remove(field);
                }
                let line = format!("Changed elsewhere, so the settings were read again: {message}");
                state.message = Some(line.clone());
                self.status.text = line;
            }
            Outcome::Failed(error) => {
                if error.published()
                    && settings_reconciled
                    && let Operation::Set { field, .. } = &op
                {
                    state.edits.remove(field);
                }
                if let Some(run) = run {
                    run.phase = TaskPhase::Failed {
                        code: error.code.clone(),
                        message: error.message.clone(),
                    };
                }
                state.message = Some(error.to_string());
                self.status.text = error.to_string();
            }
        }
        // A job that finished before it was first read is settled here, with the status that was
        // read after it; nothing needs to poll for it.
        if let Some(record) = job.filter(|record| record.status.is_finished()) {
            self.job_finished(&module_id, &record);
        }
        for record in jobs.iter().filter(|record| record.status.is_finished()) {
            self.job_finished(&module_id, record);
        }
        for record in &ended {
            self.job_finished(&module_id, record);
        }
    }

    /// A tracked job reached a terminal status: a task's run takes its result or its error.
    fn job_finished(&mut self, module_id: &str, record: &JobRecord) {
        let state = self.capabilities.module_mut(module_id);
        let id = record.job_id.as_str();
        for run in state.tasks.values_mut() {
            if run.phase != TaskPhase::Job(id.to_owned()) {
                continue;
            }
            run.phase = match (&record.result, &record.error) {
                (Some(result), _) => TaskPhase::Succeeded {
                    job: id.to_owned(),
                    artifacts: result["artifacts"]
                        .as_array()
                        .map(|artifacts| {
                            artifacts
                                .iter()
                                .filter_map(|artifact| artifact.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    result: result["result"].clone(),
                },
                (None, Some(error)) => TaskPhase::Failed {
                    code: error.code.clone(),
                    message: error.message.clone(),
                },
                (None, None) => TaskPhase::Failed {
                    code: "internal".into(),
                    message: format!("the job ended {:?}", record.status),
                },
            };
        }
        if matches!(
            record.kind,
            luxforge_core::jobs::JobKind::Install | luxforge_core::jobs::JobKind::Remove
        ) && let Some(error) = record.error.as_ref().filter(|error| {
            error
                .data
                .as_ref()
                .is_some_and(|data| data["published"] == true)
        }) {
            let message = format!("{}: {}", error.code, error.message);
            state.message = Some(message.clone());
            self.status.text = message;
        }
    }

    fn capability_polled(&mut self, polled: Polled) -> Task<Message> {
        let mut refresh = Vec::new();
        for (module, job, result) in polled {
            match result {
                Ok(record) => {
                    let finished = record.status.is_finished();
                    self.capabilities
                        .module_mut(&module)
                        .track(record.clone(), false);
                    if finished {
                        self.job_finished(&module, &record);
                    }
                    if finished && !refresh.contains(&module) {
                        refresh.push(module);
                    }
                }
                Err(error) => {
                    // A job the owner no longer knows cannot be followed: stop polling it.
                    let state = self.capabilities.module_mut(&module);
                    state.jobs.retain(|record| record.job_id.as_str() != job);
                    state.message = Some(format!("Job {job} could not be read: {error}"));
                    if !refresh.contains(&module) {
                        refresh.push(module);
                    }
                }
            }
        }
        let tasks: Vec<Task<Message>> = refresh
            .into_iter()
            .map(|module| self.capability_op(&module, Operation::Refresh))
            .collect();
        Task::batch(tasks)
    }

    // ---- evidence -------------------------------------------------------------------------------

    /// The envelope an `api` step's settings write carries: the settings revision the desktop
    /// holds for the module it names, as the block's own write would, so a stale one is a conflict.
    pub(crate) fn settings_envelope(
        &self,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, String> {
        let module = params
            .get("module_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{method} names no module whose settings revision is held"))?;
        self.capabilities
            .module(module)
            .revision()
            .map(|revision| json!(mutation(revision)))
            .ok_or_else(|| format!("{module}'s settings have not been read yet"))
    }

    /// A profile an `api` step names by its label or its position in the module's settings read,
    /// as the identity the host assigned it.
    pub(crate) fn resolve_profile(
        &self,
        module: Option<&str>,
        reference: &Reference,
    ) -> Result<String, String> {
        let module = module.ok_or("a profile named by label or position needs a module_id")?;
        let profiles = self
            .capabilities
            .module(module)
            .settings
            .as_ref()
            .map(|settings| settings.profiles.as_slice())
            .ok_or_else(|| format!("{module}'s settings have not been read yet"))?;
        let found: Vec<&str> = match reference {
            Reference::Id(id) => return Ok(id.clone()),
            Reference::Index(index) => profiles
                .get(*index)
                .map(|profile| profile.id.as_str())
                .into_iter()
                .collect(),
            Reference::Name { name } => profiles
                .iter()
                .filter(|profile| &profile.label == name)
                .map(|profile| profile.id.as_str())
                .collect(),
        };
        match found.as_slice() {
            [id] => Ok((*id).to_owned()),
            [] => Err(format!("{module} has no such profile")),
            many => Err(format!(
                "{} profiles of {module} carry that label",
                many.len()
            )),
        }
    }

    /// An `api` step that calls a capability method on a module reads that module again once the
    /// method answers, as another client's change would be read, so its frame shows the block
    /// the method left and the next step resolves against it.
    pub(crate) fn capability_read_after(&mut self, method: &str, params: &Map<String, Value>) {
        let module = params.get("module_id").and_then(Value::as_str);
        if let (true, Some(module), Some(evidence)) =
            (tasks::capability_event(method), module, &mut self.evidence)
        {
            // A job the method starts is captured once it reports progress, not once it ends.
            evidence.capability_wait = Some((module.to_owned(), false));
        }
    }

    /// The `api` step's capability method answered: read its module, and capture once that read
    /// has answered. `None` when the step called no capability method.
    pub(crate) fn capability_host_answered(&mut self) -> Option<Task<Message>> {
        let (module, wait) = self.evidence.as_ref()?.capability_wait.clone()?;
        let task = self.capability_op(&module, Operation::Load);
        self.await_capability(&module, wait);
        Some(task)
    }

    /// One scripted gesture on the task control or the consent notice, through exactly the
    /// messages they send. Its frame is captured once the round trips it started have answered
    /// and, unless it said `"wait": false`, its module's jobs have finished.
    pub(crate) fn capability_step(&mut self, step: CapabilityStep) -> Task<Message> {
        let module = step.module;
        if self.capability_module(&module).is_none() {
            return self.fail_step(format!("{module} declares no capabilities"));
        }
        let message = match self.step_message(&module, step.action) {
            Ok(Some(message)) => message,
            Ok(None) => {
                self.await_capability(&module, true);
                self.settle_capability();
                return Task::none();
            }
            Err(reason) => return self.fail_step(reason),
        };
        // Apply is an edit: its frame is the committed render, as an `api` step's is.
        if let CapabilityMessage::Apply { .. } = message {
            self.begin_request();
            let task = self.capability_update(message);
            if !self.busy {
                return self.fail_step(format!("the result was not applied: {}", self.status.text));
            }
            return task;
        }
        self.await_capability(&module, step.wait);
        let task = self.capability_update(message);
        // Nothing reached the owner: the step's frame is the refusal, with its reason.
        if self.capabilities.module(&module).pending == 0 {
            if let Some(evidence) = &mut self.evidence {
                evidence.capability_wait = None;
            }
            return self.fail_step(format!("the step sent nothing: {}", self.status.text));
        }
        task
    }

    /// Whether the open consent's Allow is on screen: the setup sheet's Download for a setup,
    /// otherwise the consent notice's Allow or Download.
    fn consent_allow_drawn(&self) -> bool {
        if self.capabilities.setup_consent.is_some() {
            return self
                .workspace
                .setup_sheet
                .as_ref()
                .is_some_and(|sheet| sheet.allow.is_some());
        }
        if self.capabilities.consent.is_none() {
            return false;
        }
        self.workspace.canvas.notices.iter().any(|notice| {
            notice
                .actions
                .iter()
                .any(|(_, action)| *action == crate::state::canvas::NoticeAction::AllowConsent)
        })
    }

    /// The Models tab's row of `module` that holds `resource`, while the tab is open.
    fn model_row(&self, module: &str, resource: &str) -> Option<&crate::state::models::ModelRow> {
        self.workspace
            .settings
            .models
            .as_ref()?
            .rows
            .iter()
            .find(|row| {
                row.module_id == module && row.resources.iter().any(|held| held == resource)
            })
    }

    /// The message one scripted gesture sends, `None` for a step that sends nothing, or why it
    /// cannot be sent.
    pub(super) fn step_message(
        &mut self,
        module: &str,
        action: CapabilityAction,
    ) -> Result<Option<CapabilityMessage>, String> {
        let module_id = module.to_owned();
        Ok(Some(match action {
            CapabilityAction::Settle => return Ok(None),
            CapabilityAction::Task(task) => CapabilityMessage::RunTask { module_id, task },
            // The Models tab's buttons, pressed only when the tab draws them for the row that
            // holds the resource.
            CapabilityAction::Remove(resource) => {
                let row = self
                    .model_row(module, &resource)
                    .filter(|row| row.removable && row.enabled);
                let Some(row) = row else {
                    return Err(format!(
                        "the Models tab draws no Remove for {module} {resource}"
                    ));
                };
                CapabilityMessage::RemoveResources {
                    module_id,
                    resources: row.remove.clone(),
                }
            }
            CapabilityAction::Download(resource) => {
                let action = self
                    .model_row(module, &resource)
                    .filter(|row| row.enabled)
                    .and_then(|row| row.download.clone());
                let Some(action) = action else {
                    return Err(format!(
                        "the Models tab draws no Download for {module} {resource}"
                    ));
                };
                CapabilityMessage::Setup(action)
            }
            CapabilityAction::Unload(resource) => {
                let drawn = self.workspace.settings.models.as_ref().is_some_and(|tab| {
                    tab.resident.iter().any(|row| {
                        row.module_id == module && row.resource_id == resource && row.enabled
                    })
                });
                if !drawn {
                    return Err(format!(
                        "the Models tab draws no Unload now for {module} {resource}"
                    ));
                }
                CapabilityMessage::Unload {
                    module_id,
                    resource,
                }
            }
            CapabilityAction::Consent(allow) => {
                let open = self
                    .capabilities
                    .setup_consent
                    .as_ref()
                    .map(|open| open.module_id.as_str())
                    .or_else(|| {
                        self.capabilities
                            .consent
                            .as_ref()
                            .map(|open| open.consent.module_id.as_str())
                    });
                if open != Some(module) {
                    return Err(format!("no consent notice is open for {module}"));
                }
                // Allow is pressed only where it is drawn: neither the setup sheet nor the notice
                // offers it on a machine that cannot run what it installs, and the setup sheet is
                // drawn only over Develop.
                if allow && !self.consent_allow_drawn() {
                    return Err(format!("no Allow or Download is drawn for {module}"));
                }
                CapabilityMessage::Consent(allow)
            }
            CapabilityAction::Apply => {
                let task = self
                    .capability_module(module)
                    .into_iter()
                    .flat_map(|declared| declared.tasks.iter().map(|task| task.id.clone()))
                    .find(|task| self.apply_preset(module, task).is_ok())
                    .ok_or_else(|| format!("{module} has no task result to apply"))?;
                CapabilityMessage::Apply { module_id, task }
            }
        }))
    }
}

/// One request as itself, several as their array in order: what Copy as JSON request copies.
fn one_or_many(mut requests: Vec<Value>) -> Value {
    if requests.len() == 1 {
        requests.remove(0)
    } else {
        Value::Array(requests)
    }
}

/// After the screen is derived: a capability section is read for the first time once it is on
/// screen. Its first read is what the section then shows, so the screen is derived again to show
/// it loading.
pub(super) fn after_derive(editor: &mut Editor) -> Task<Message> {
    let Some(loads) = editor.request_capability_loads() else {
        return Task::none();
    };
    editor.rederive();
    loads
}

/// Capability jobs are read while one the desktop follows is queued or running, and never
/// otherwise ([`Editor::capability_reader_subscription`]).
pub(super) fn subscription(editor: &Editor) -> Subscription<Message> {
    editor
        .capability_reader_subscription()
        .unwrap_or_else(Subscription::none)
}

//! Stable internal error categories shared by GUI and development drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ErrorKind {
    UnsupportedInput,
    UnsupportedColor,
    UnsupportedProfile,
    FileAccess,
    Decode,
    ResourceLimit,
    Render,
    /// A render, resample, colour pass or reduction that a newer request superseded. It is not a
    /// failure of the work: nothing was wrong with the recipe, the source or the budget, and the
    /// caller that cancelled already knows why. No partial frame or report accompanies it.
    Cancelled,
    Validation,
    Conflict,
    Catalog,
    Incompatible,
    SourceUnavailable,
    PreparationRequired,
    /// A gated module operation has no matching grant. The error's data carries the exact scope and
    /// the disclosure a person needs to decide, so a headless client can ask the same question the
    /// desktop does.
    ConsentRequired,
    /// The client lacks the authority the method needs, such as granting a permission.
    Forbidden,
    /// A declared requirement is not met yet: a setting, a resource, a profile or the secure
    /// store. The error's data lists what is missing; nothing was queued.
    NotReady,
    Protocol,
    Internal,
}
impl ErrorKind {
    /// Every kind, in declaration order.
    const ALL: [Self; 19] = [
        Self::UnsupportedInput,
        Self::UnsupportedColor,
        Self::UnsupportedProfile,
        Self::FileAccess,
        Self::Decode,
        Self::ResourceLimit,
        Self::Render,
        Self::Cancelled,
        Self::Validation,
        Self::Conflict,
        Self::Catalog,
        Self::Incompatible,
        Self::SourceUnavailable,
        Self::PreparationRequired,
        Self::ConsentRequired,
        Self::Forbidden,
        Self::NotReady,
        Self::Protocol,
        Self::Internal,
    ];

    /// The kind whose [`Self::code`] is `code`.
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.code() == code)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::UnsupportedInput => "unsupported-input",
            Self::UnsupportedColor => "unsupported-color",
            Self::UnsupportedProfile => "unsupported-profile",
            Self::FileAccess => "read-error",
            Self::Decode => "invalid-input",
            Self::ResourceLimit => "resource-limit",
            Self::Render => "render",
            Self::Cancelled => "cancelled",
            Self::Validation => "validation",
            Self::Conflict => "conflict",
            Self::Catalog => "catalog",
            Self::Incompatible => "incompatible",
            Self::SourceUnavailable => "source-unavailable",
            Self::PreparationRequired => "preparation-required",
            Self::ConsentRequired => "consent-required",
            Self::Forbidden => "forbidden",
            Self::NotReady => "not-ready",
            Self::Protocol => "protocol",
            Self::Internal => "internal",
        }
    }
}
/// `data.retry` of a refusal that a source job ending makes room for.
const RETRY_AFTER_SOURCE_JOB: &str = "after-source-job";

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    pub detail: String,
    /// Structured context a client acts on, such as a consent request's scope or the requirements a
    /// module is missing. Never a secret. Boxed so a `Result` stays small on the common path.
    pub data: Option<Box<serde_json::Value>>,
    /// What a `preparation-required` refusal needs prepared, or the job preparing it. Boxed for the
    /// same reason as `data`.
    pub preparation: Option<Box<Preparation>>,
}
impl Error {
    pub fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            data: None,
            preparation: None,
        }
    }
    /// One constructor per [`ErrorKind`], named after the kind, for every call site that knows its
    /// kind at compile time. `Error::new` stays for the few call sites where the kind is itself a
    /// variable.
    pub(crate) fn unsupported_input(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnsupportedInput, detail)
    }
    pub(crate) fn unsupported_color(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnsupportedColor, detail)
    }
    pub(crate) fn unsupported_profile(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnsupportedProfile, detail)
    }
    pub fn file_access(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::FileAccess, detail)
    }
    pub(crate) fn decode(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Decode, detail)
    }
    pub fn resource_limit(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::ResourceLimit, detail)
    }
    pub fn render(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Render, detail)
    }
    pub(crate) fn cancelled(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Cancelled, detail)
    }
    pub fn validation(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Validation, detail)
    }
    pub(crate) fn conflict(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, detail)
    }
    pub(crate) fn catalog(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Catalog, detail)
    }
    pub fn incompatible(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Incompatible, detail)
    }
    pub(crate) fn source_unavailable(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::SourceUnavailable, detail)
    }
    pub fn preparation_required(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::PreparationRequired, detail)
    }
    pub(crate) fn consent_required(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::ConsentRequired, detail)
    }
    pub(crate) fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, detail)
    }
    pub fn not_ready(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotReady, detail)
    }
    pub(crate) fn protocol(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Protocol, detail)
    }
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, detail)
    }
    /// `incompatible: unavailable effect <id>`, or `… (layers <ids>)` when the refused stack's
    /// layers are known: a layer whose effect no registered provider declares. `data.effect_id`
    /// names the effect, and `data.layers` the layers holding it when the message does, so a client
    /// names the missing provider without reading the message. Every producer builds it here.
    pub fn unavailable_effect(effect_id: &str, layers: &[&str]) -> Self {
        if layers.is_empty() {
            return Self::incompatible(format!("unavailable effect {effect_id}"))
                .with_data(serde_json::json!({ "effect_id": effect_id }));
        }
        Self::incompatible(format!(
            "unavailable effect {effect_id} (layers {})",
            layers.join(", ")
        ))
        .with_data(serde_json::json!({ "effect_id": effect_id, "layers": layers }))
    }
    /// The effect an [`Self::unavailable_effect`] refusal names, read from its kind and data.
    pub fn unavailable_effect_id(&self) -> Option<&str> {
        if self.kind != ErrorKind::Incompatible {
            return None;
        }
        self.data.as_deref()?.get("effect_id")?.as_str()
    }
    /// A `resource-limit` refusal because a source queue is full, the source preparation queue or
    /// the RAW mosaic queue. `data.retry` is `after-source-job`: room is made by a source job
    /// ending, so the same request is worth sending again once one does. Nothing was queued.
    pub fn source_queue_full(detail: impl Into<String>) -> Self {
        Self::resource_limit(detail)
            .with_data(serde_json::json!({ "retry": RETRY_AFTER_SOURCE_JOB }))
    }
    /// Whether this is a [`Self::source_queue_full`] refusal, read from its kind and data.
    pub fn retries_after_source_job(&self) -> bool {
        self.kind == ErrorKind::ResourceLimit
            && self
                .data
                .as_deref()
                .and_then(|data| data.get("retry"))
                .and_then(serde_json::Value::as_str)
                == Some(RETRY_AFTER_SOURCE_JOB)
    }
    /// `incompatible`: a catalog whose format marker this version does not open, left as it is.
    /// `data.catalog_format` is the marker read and `data.expected_format` the one this version
    /// opens, so a client names both without reading the message.
    pub fn unsupported_catalog(format: i64, expected: i64) -> Self {
        Self::incompatible(format!(
            "catalog format {format} is not supported; expected {expected}; choose a new catalog path"
        ))
        .with_data(serde_json::json!({ "catalog_format": format, "expected_format": expected }))
    }
    /// `incompatible`: a database with the current format marker but without the catalog's
    /// application mark, left as it is. `data.marked` is `false` beside the formats.
    pub fn unmarked_catalog(format: i64, expected: i64) -> Self {
        Self::incompatible(
            "database is not marked as a Luxforge catalog; choose a new catalog path",
        )
        .with_data(serde_json::json!({
            "catalog_format": format,
            "expected_format": expected,
            "marked": false,
        }))
    }
    /// The format marker a refused catalog carries, read from an [`Self::unsupported_catalog`] or
    /// [`Self::unmarked_catalog`] refusal's kind and data.
    pub fn refused_catalog_format(&self) -> Option<i64> {
        self.catalog_data("catalog_format")?.as_i64()
    }
    /// The catalog format this version opens, as a catalog refusal names it.
    pub fn expected_catalog_format(&self) -> Option<i64> {
        self.catalog_data("expected_format")?.as_i64()
    }
    /// Whether a refused catalog carries the catalog's application mark: `false` only for an
    /// [`Self::unmarked_catalog`] refusal.
    pub fn refused_catalog_marked(&self) -> bool {
        self.catalog_data("marked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
    }
    fn catalog_data(&self, key: &str) -> Option<&serde_json::Value> {
        if self.kind != ErrorKind::Incompatible {
            return None;
        }
        self.data.as_deref()?.get(key)
    }
    /// The same error carrying structured data for the client.
    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(Box::new(data));
        self
    }
    /// The same error naming what it needs prepared, or the job preparing it.
    pub fn with_preparation(mut self, preparation: Preparation) -> Self {
        self.preparation = Some(Box::new(preparation));
        self
    }
    /// What this refusal needs prepared, when the work that was refused named it and nothing has
    /// been queued for it yet.
    pub(crate) fn needs(&self) -> Option<&PreparationNeeds> {
        match self.preparation.as_deref() {
            Some(Preparation::Needs(needs)) => Some(needs),
            _ => None,
        }
    }
    /// The source job preparing what this refusal needs: wait for it, then ask again.
    pub fn preparation_job(&self) -> Option<&crate::JobId> {
        match self.preparation.as_deref() {
            Some(Preparation::Queued(job)) => Some(job),
            _ => None,
        }
    }
}

/// What a `preparation-required` refusal carries: what the refused work needs prepared, as the
/// service that evaluated the stack named it, or, once the catalog owner has queued that, the job
/// to wait for.
#[derive(Clone, Debug, PartialEq)]
pub enum Preparation {
    Needs(PreparationNeeds),
    Queued(crate::JobId),
}

/// Everything one evaluated stack needs prepared before it can be evaluated, named where the stack
/// is known, so the catalog owner queues exactly this as one source job and never re-derives it
/// from the request that was refused. Preparing it always includes the asset's verified original.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparationNeeds {
    /// The asset whose original the stack reads.
    pub asset_id: crate::AssetId,
    /// The saved entry that was evaluated, or the one a draft or a change was planned over.
    pub entry_id: crate::EntryId,
    /// What a RAW original's development must hold, or `None` for a JPEG: the
    /// evaluated stack's own white balance and cleaned frame, except for a drafted preview, which approximates its
    /// white balance on the development its entry holds and so names that one.
    pub development: Option<crate::Development>,
    /// The derived artifacts the stack references that are not ready.
    pub artifacts: Vec<crate::ArtifactId>,
}

/// Why an analysis action ([`crate::AnalysisAction`]) has nothing to analyse in a photograph —
/// too few usable samples, no tonal range — as distinct from a refusal of the request itself. It
/// travels as a `validation` error whose `data.analysis_refusal` is the reason alone, so a client
/// and a composite read it from the error's kind and data: a preset skips such a step for that
/// photograph and applies the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisRefusal {
    /// A stable kebab-case reason, such as `no-tonal-range`.
    pub reason: String,
    /// The refusal as a person reads it.
    pub message: String,
}

impl AnalysisRefusal {
    pub fn new(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            message: message.into(),
        }
    }

    /// The refusal `error` carries, read from its kind and data, or `None` for any other error.
    pub fn of(error: &Error) -> Option<Self> {
        if error.kind != ErrorKind::Validation {
            return None;
        }
        let reason = error.data.as_deref()?.get("analysis_refusal")?.as_str()?;
        Some(Self::new(reason, error.detail.clone()))
    }
}

impl From<AnalysisRefusal> for Error {
    fn from(refusal: AnalysisRefusal) -> Self {
        Error::validation(refusal.message)
            .with_data(serde_json::json!({ "analysis_refusal": refusal.reason }))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.code(), self.detail)
    }
}
impl std::error::Error for Error {}

#[cfg(test)]
use crate::ErrorKind;
use crate::{ArtifactId, Error, artifacts::MAX_LAYER_ARTIFACTS, modules::valid_name};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Format 2 adds the mask table a recipe carries and the optional mask reference a layer carries;
/// a recipe written before it has no `masks` field and is refused by `Recipe::validate` and by
/// deserialization rather than defaulted, because a stack whose masks are unknown is not the stack
/// that was stored.
pub const RECIPE_FORMAT: u32 = 2;
/// The payload format every delivered effect declares. A module's descriptor names its effects'
/// formats; the host writes that format on every layer a plan commits or updates.
pub const EFFECT_FORMAT: u32 = 1;

/// Whether `value` is an identity with `prefix`: the prefix, then letters, digits and hyphens, 9 to
/// 96 bytes in all. Every minted identity type checks its text here.
pub(crate) fn valid_id(value: &str, prefix: &str) -> bool {
    value.len() > prefix.len() + 8
        && value.len() <= 96
        && value.starts_with(prefix)
        && value[prefix.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Declare one minted string identity: `$prefix` and a UUID when minted, parsed and serialized as
/// its text, and refused by name when a text is not an identity of its type. Every path it names is
/// absolute, so any module of the crate declares its identities with it (`catalog_types` does).
macro_rules! identifier {
    ($(#[$attr:meta])* $name:ident, $prefix:literal) => {
        $(#[$attr])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);
        impl $name {
            /// The prefix every identity of this type starts with.
            #[allow(dead_code)]
            pub const PREFIX: &'static str = $prefix;
            pub fn new() -> Self {
                Self(format!(
                    concat!($prefix, "{}"),
                    ::uuid::Uuid::new_v4().simple()
                ))
            }
            /// Whether `value` is an identity of this type, checked in place. A request never
            /// names a layer or snapshot, so theirs goes unused.
            #[allow(dead_code)]
            pub(crate) fn is_valid(value: &str) -> bool {
                $crate::model::valid_id(value, $prefix)
            }
            pub fn parse(value: impl Into<String>) -> Result<Self, $crate::Error> {
                let value = value.into();
                if $crate::model::valid_id(&value, $prefix) {
                    Ok(Self(value))
                } else {
                    Err($crate::Error::validation(concat!("invalid ", stringify!($name))))
                }
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(
                &self,
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                let value = <String as ::serde::Deserialize>::deserialize(deserializer)?;
                Self::parse(value).map_err(::serde::de::Error::custom)
            }
        }
    };
}
pub(crate) use identifier;

identifier!(AssetId, "asset-");
identifier!(LayerId, "layer-");
identifier!(SnapshotId, "snapshot-");
identifier!(EntryId, "entry-");
identifier!(DraftId, "draft-");
identifier!(JobId, "job-");
identifier!(PresetId, "preset-");
identifier!(MaskId, "mask-");
identifier!(ComponentId, "component-");

/// One correction of a module's ordered operation list, spelled `correction-<n>`: `n` is the
/// operation's number, a decimal integer `1..=4294967295` without leading zeros, minted by the
/// module that owns the list and never reused along a lineage
/// (`docs/design/corrections.md`, "Identity and drafts"). The one identity a module's own actions
/// and queries may declare ([`crate::IdentityKind::Correction`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CorrectionId(std::num::NonZeroU32);

impl CorrectionId {
    /// The prefix every correction identity starts with.
    pub const PREFIX: &'static str = "correction-";

    /// The identity of operation number `number`, which is never zero.
    pub fn new(number: std::num::NonZeroU32) -> Self {
        Self(number)
    }

    /// The operation's number.
    pub fn number(self) -> u32 {
        self.0.get()
    }

    /// The number `text` spells, checked in place: the prefix, then `1..=4294967295` in decimal
    /// with no sign, no leading zero and nothing else.
    fn number_of(text: &str) -> Option<std::num::NonZeroU32> {
        let digits = text.strip_prefix(Self::PREFIX)?;
        if digits.is_empty()
            || digits.starts_with('0')
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        digits.parse().ok()
    }

    /// Whether `text` is a correction identity.
    pub(crate) fn is_valid(text: &str) -> bool {
        Self::number_of(text).is_some()
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        Self::number_of(text)
            .map(Self)
            .ok_or_else(|| Error::validation("invalid CorrectionId"))
    }
}

impl std::fmt::Display for CorrectionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.0)
    }
}

impl Serialize for CorrectionId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CorrectionId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// The lifecycle every job in Luxforge moves through — source, analysis, capability and export jobs
/// alike, all records of the one job table (`crate::jobs`) — and the one `status` key `job.read`
/// and `analysis.request` answer with. Not every kind reaches every value:
///
/// - **Source jobs**: `queued`, `running`, `ready`, `failed`, `cancelled`. Never `superseded`: a
///   second request for the same work joins the job already in flight rather than displacing it.
/// - **Analysis jobs**: all six. The worker runs one active job with one replaceable pending job;
///   a fresh request beyond those two displaces the pending one, which reads `superseded`.
/// - **Capability jobs**: every value but `superseded`: a capability lane never replaces a job.
/// - **Export jobs**: every value but `superseded`: the export lane never replaces a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobStatus {
    /// Accepted, not yet started.
    Queued,
    /// Running on its worker.
    Running,
    /// Finished successfully; its result is ready to read.
    Ready,
    /// Finished with an error.
    Failed,
    /// Stopped before it finished.
    Cancelled,
    /// Replaced before it started, by a newer request that only one slot could hold.
    Superseded,
}

impl JobStatus {
    /// Whether a job in this status is done: no further update will follow.
    pub fn is_finished(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// Masks per recipe, components per mask and the serialized size of one recipe's mask table: the
/// structural part of the declared masking limits, each refused with a `ResourceLimit` error that
/// names the limit. Every history entry stores a complete stack, so the byte bound is what keeps a
/// long session's snapshots bounded rather than growing with every stroke.
pub const MASKS_PER_RECIPE: usize = 16;
pub const COMPONENTS_PER_MASK: usize = 32;
pub(crate) const MASK_BYTES_PER_RECIPE: usize = 256 * 1024;
/// Stored path positions one mask's components may hold between them, summed over every stroke they
/// reference. The per-stroke bound is [`crate::path::POINTS_PER_STROKE`] and belongs to the host's
/// path primitives; this one is the mask's own and is refused with a `ResourceLimit` error naming
/// it. It is checked with the rest of the mask table when a recipe enters the service
/// ([`Recipe::validate_mask_table`]).
pub(crate) const POINTS_PER_MASK: usize = 8192;
/// Mask and component display names are a person's text, not an identity: printable, trimmed and
/// bounded, exactly as a version name is.
pub(crate) const MAX_MASK_NAME: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    pub id: LayerId,
    pub effect_id: String,
    pub effect_format: u32,
    pub payload: Value,
    /// The mask this layer is modulated by, or `None` for a layer that applies everywhere. It is
    /// always written, so a stored stack says for every layer whether it was committed through a
    /// selection. A mask is stored in content-stage coordinates, so only a layer before the
    /// geometry tail may carry one; [`crate::ModuleRegistry`] owns that rule, because the stage
    /// belongs to the effect's provider and not to the recipe.
    pub mask: Option<MaskId>,
    /// The derived artifacts this layer's payload is evaluated with, in the order the module
    /// receives them. Host-owned: only a layer of an effect that declares `artifacts` may list any,
    /// the commit checks each one is published in the catalog, and evaluation binds their verified
    /// bytes. Omitted when empty, so a layer without artifacts is stored exactly as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactId>,
}

impl Layer {
    /// A layer of `effect_id` holding `payload` at the effect's current format
    /// ([`crate::current_effect_format`]), with a new identity, no mask and no artifacts. The host
    /// builds the layers a plan commits itself, from the effect's declared format and the
    /// request's target; this is for a stack assembled directly, such as a fixture or a module's
    /// own constructor.
    pub fn new(effect_id: impl Into<String>, payload: Value) -> Self {
        let effect_id = effect_id.into();
        Self {
            id: LayerId::new(),
            effect_format: crate::modules::current_effect_format(&effect_id),
            effect_id,
            payload,
            mask: None,
            artifacts: Vec::new(),
        }
    }
    /// Structural only: effect availability, payload shape and whether the effect may reference
    /// artifacts at all belong to the providing module, reached through [`crate::ModuleRegistry`].
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.effect_id.is_empty() {
            return Err(Error::validation("layer has no effect identity"));
        }
        if self.artifacts.len() > MAX_LAYER_ARTIFACTS {
            return Err(Error::validation(format!(
                "layer {} references {} artifacts, more than {MAX_LAYER_ARTIFACTS}",
                self.id,
                self.artifacts.len()
            )));
        }
        let mut seen = HashSet::with_capacity(self.artifacts.len());
        if let Some(duplicate) = self.artifacts.iter().find(|id| !seen.insert(*id)) {
            return Err(Error::validation(format!(
                "layer {} references artifact {duplicate} twice",
                self.id
            )));
        }
        Ok(())
    }
}

/// The action vocabulary of the crop module: what a person or a client asks for. The stack
/// stores the resulting [`Orientation`], not the gestures that reached it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transform {
    RotateLeft,
    RotateRight,
    MirrorHorizontal,
    FlipVertical,
}

impl Transform {
    pub(crate) fn action_id(self) -> &'static str {
        match self {
            Self::RotateLeft => "rotate-left",
            Self::RotateRight => "rotate-right",
            Self::MirrorHorizontal => "mirror-horizontal",
            Self::FlipVertical => "flip-vertical",
        }
    }
}

/// The composed exact orientation one layer holds: mirror horizontally when `mirror` is set, then
/// rotate clockwise by `turns` quarter turns. Each of the eight exact orientations is exactly one
/// of these payloads, so any number of [`Transform`] actions applied to one stage stay one layer.
/// [`Orientation::NEUTRAL`] maps every pixel to itself and leaves the stage unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Orientation {
    pub mirror: bool,
    pub turns: u8,
}

impl Orientation {
    /// The identity mapping: no reflection and no quarter turn.
    pub const NEUTRAL: Self = Self {
        mirror: false,
        turns: 0,
    };
}

impl Default for Orientation {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// How one component joins the coverage the components before it composed. The first component of
/// a mask is always [`ComponentMode::Add`], because there is nothing yet to subtract from or
/// intersect with. Serialized kebab-case like [`Transform`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComponentMode {
    Add,
    Subtract,
    Intersect,
}

impl ComponentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Subtract => "subtract",
            Self::Intersect => "intersect",
        }
    }
}

/// One selection a mask composes: the geometry a person drew, its role in the composition and its
/// own inversion.
///
/// `kind` and `payload` are to a component what `effect_id` and `payload` are to a [`Layer`]: the
/// host stores them and the provider of that kind reads them, so a component whose kind this build
/// does not know is retained byte for byte instead of being dropped or rewritten. This model
/// validates the pair structurally only — a well-formed kind token and a payload it never
/// inspects; which kinds exist, and what each payload means, belongs to the kind's provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub id: ComponentId,
    /// The display name a history row names, such as `Brush 1`: renameable, never an identity.
    pub name: String,
    pub mode: ComponentMode,
    pub invert: bool,
    pub kind: String,
    pub payload: Value,
}

impl Component {
    /// A component of `kind` carrying the payload its provider will read. The name comes from the
    /// mask, through [`Mask::next_component_name`], because the ordinal it spends belongs there.
    pub fn new(
        name: impl Into<String>,
        mode: ComponentMode,
        kind: impl Into<String>,
        payload: Value,
    ) -> Self {
        Self {
            id: ComponentId::new(),
            name: name.into(),
            mode,
            invert: false,
            kind: kind.into(),
            payload,
        }
    }

    /// Structural only: the identity is checked by its own type, the kind is a well-formed token
    /// and the payload is the kind provider's business, unread here.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        valid_display_name("component", &self.name)?;
        if !valid_name(&self.kind) {
            return Err(Error::validation(format!(
                "component {} has an invalid kind {:?}",
                self.name, self.kind
            )));
        }
        Ok(())
    }
}

/// An editable selection in the recipe: an ordered list of components, a whole-mask amount and a
/// whole-mask inversion. A mask is a host object beside the layers, not a layer and not a module's
/// state, so every history entry's complete snapshot already carries it and undo, redo, preview,
/// Restore and versions need no new machinery.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mask {
    pub id: MaskId,
    /// The display name the masks list and the history labels show, such as `Mask 1`.
    pub name: String,
    /// 0..=100, multiplying the composed coverage.
    pub amount: f64,
    /// Inverts the composed coverage before `amount`.
    pub invert: bool,
    /// The next ordinal to spend on a component display name, per component kind, so an ordinal is
    /// never reused: deleting `Brush 1` and adding another brush yields `Brush 2`. That is what
    /// makes a stored history label honest — an entry that says `Update Brush 1` can only ever mean
    /// the one component it was written about. A [`BTreeMap`] keeps the serialized object's keys in
    /// one order, so a mask that did not change serializes to the same bytes.
    pub next_ordinal: BTreeMap<String, u32>,
    pub components: Vec<Component>,
}

/// Equality on the stored values, with `amount` compared by its bits. A mask therefore stays
/// [`Eq`], and so do the recipe, snapshot and history entry that carry one: comparing two stored
/// recipes asks whether they hold the same numbers, which is reflexive for every `f64` pattern,
/// unlike `==` on a float.
impl PartialEq for Mask {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.amount.to_bits() == other.amount.to_bits()
            && self.invert == other.invert
            && self.next_ordinal == other.next_ordinal
            && self.components == other.components
    }
}

impl Eq for Mask {}

impl Mask {
    /// The default whole-mask amount: the composed coverage, unattenuated.
    pub const FULL_AMOUNT: f64 = 100.0;

    /// A mask with no components yet, named by the caller. The components a gesture or a request
    /// adds carry their own ordinals from [`Self::next_component_name`].
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: MaskId::new(),
            name: name.into(),
            amount: Self::FULL_AMOUNT,
            invert: false,
            next_ordinal: BTreeMap::new(),
            components: Vec::new(),
        }
    }

    /// The display name the next component of `kind` gets, spending this mask's ordinal for that
    /// kind: `brush` reads as `Brush 1`, then `Brush 2`, whatever was deleted in between. The
    /// counter advances even when the caller does not go on to add the component, because a spent
    /// ordinal must never name a second component.
    pub fn next_component_name(&mut self, kind: &str) -> String {
        let ordinal = self.next_ordinal.entry(kind.to_string()).or_insert(0);
        *ordinal = ordinal.saturating_add(1);
        format!("{} {}", crate::mask::kind_title(kind), ordinal)
    }

    /// Structural only: identities, display names, the composition's first mode, the amount range
    /// and the component-count limit. Coverage mathematics and payload shapes belong elsewhere.
    pub fn validate(&self) -> Result<(), Error> {
        valid_display_name("mask", &self.name)?;
        if !self.amount.is_finite() || !(0.0..=Self::FULL_AMOUNT).contains(&self.amount) {
            return Err(Error::validation(format!(
                "mask {} amount must be a number within 0..=100",
                self.name
            )));
        }
        if self.components.len() > COMPONENTS_PER_MASK {
            return Err(Error::resource_limit(format!(
                "mask {} has {} components; the limit is {COMPONENTS_PER_MASK} components per mask",
                self.name,
                self.components.len()
            )));
        }
        // Nothing precedes the first component, so it can only add to an empty coverage. A stored
        // mask that begins by subtracting or intersecting is refused as it stands, with the mode
        // named, rather than read as if its first component had been an add.
        if let Some(first) = self.components.first() {
            crate::mask::rules::leading(&self.name, first.mode)?;
        }
        let mut ids = HashSet::with_capacity(self.components.len());
        let mut names = HashSet::with_capacity(self.components.len());
        for component in &self.components {
            component.validate()?;
            if !ids.insert(&component.id) {
                return Err(Error::validation(format!(
                    "duplicate component identity in mask {}",
                    self.name
                )));
            }
            if !names.insert(&component.name) {
                return Err(Error::validation(format!(
                    "duplicate component name {} in mask {}",
                    component.name, self.name
                )));
            }
        }
        Ok(())
    }
}

/// A person's text for a mask or a component, held to the same shape a version name is: trimmed,
/// printable and bounded, so a display name cannot carry control characters into a history label or
/// grow a snapshot.
fn valid_display_name(what: &str, name: &str) -> Result<(), Error> {
    if name.trim() != name
        || name.is_empty()
        || name.chars().count() > MAX_MASK_NAME
        || name.chars().any(char::is_control)
    {
        return Err(Error::validation(format!(
            "{what} name must contain 1..={MAX_MASK_NAME} printable characters"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub format: u32,
    pub layers: Vec<Layer>,
    /// The masks the layers of this recipe may reference, in the order the masks list shows.
    pub masks: Vec<Mask>,
    /// The strokes this recipe's mask table references, resolved from the content-addressed store
    /// ([`crate::path`]), and the references that could not be resolved.
    ///
    /// **Never serialized.** A stored recipe holds stroke *addresses* in its payloads and no
    /// positions at all, so "no catalog ever holds embedded stroke points" is a property of this
    /// type and not of the code that happens to write it. It is filled in when a recipe is read out
    /// of a store that has the strokes, and it is empty on a recipe that references none — which is
    /// every recipe without a painted edit.
    #[serde(skip)]
    pub strokes: crate::path::StrokeTable,
    /// The verified bytes of the derived artifacts this recipe's layers list, which compilation
    /// hands each layer's module (`crate::artifacts`).
    ///
    /// **Never serialized.** A stored recipe holds artifact identities in its layers and never
    /// their bytes. It is filled by the catalog owner's binding step,
    /// `crate::EditorService::bind_artifacts`, where a recipe enters evaluation or admission, and
    /// it is empty on a recipe that lists no artifact and on every recipe read out of a catalog.
    /// Compiling a layer whose artifact is not in it is refused by name.
    #[serde(skip)]
    pub artifacts: crate::artifacts::ArtifactTable,
    /// The scene white of the RAW development this recipe is evaluated over
    /// (`docs/design/basic-local-tone.md`): what Basic's Highlights, Shadows and Whites act
    /// relative to on a scene-referred stack.
    ///
    /// **Never serialized.** It is measured from the developed pixels, not edited, and bound where
    /// an evaluation reads its source, as the artifacts are bound where a recipe enters
    /// evaluation; `None` on every recipe read out of a catalog and on every source but a RAW
    /// development, where Basic's scene part takes the rendered domain.
    #[serde(skip)]
    pub scene_white: Option<f64>,
    /// The print a preview of this recipe is drawn as (`docs/design/soft-proofing.md`): a colour
    /// table compiled after every layer.
    ///
    /// **Never serialized.** It is how one client's canvas shows the photograph, bound where that
    /// client's preview is planned; `None` on every recipe read out of a catalog and on everything
    /// an analysis, a sample or an export evaluates.
    #[serde(skip)]
    pub proof: Option<std::sync::Arc<crate::Proof>>,
}

/// Equality on the stored recipe, which is what two recipes being the same means: the format, the
/// layers and the mask table, and the same proof, whose picture is another one. The resolved stroke table, the bound artifacts and the scene white are
/// excluded
/// because they are not stored — they are what the addresses and identities in those layers
/// resolved to, so two recipes that compare equal reference the same strokes and artifacts by
/// construction, and a hydrated or bound recipe must not compare unequal to the recipe it was
/// hydrated or bound from.
impl PartialEq for Recipe {
    fn eq(&self, other: &Self) -> bool {
        self.format == other.format
            && self.layers == other.layers
            && self.masks == other.masks
            && self.proof == other.proof
    }
}

impl Eq for Recipe {}

impl Default for Recipe {
    fn default() -> Self {
        Self {
            format: RECIPE_FORMAT,
            layers: Vec::new(),
            masks: Vec::new(),
            strokes: crate::path::StrokeTable::default(),
            artifacts: crate::artifacts::ArtifactTable::default(),
            scene_white: None,
            proof: None,
        }
    }
}

impl Recipe {
    /// This recipe with `white` as its scene white ([`Self::scene_white`]): itself, borrowed, when
    /// it already holds it, otherwise a copy of its stack bound with it. `O(layers)`.
    pub(crate) fn with_scene_white(&self, white: Option<f64>) -> std::borrow::Cow<'_, Recipe> {
        if self.scene_white.map(f64::to_bits) == white.map(f64::to_bits) {
            return std::borrow::Cow::Borrowed(self);
        }
        std::borrow::Cow::Owned(Recipe {
            scene_white: white,
            ..self.clone()
        })
    }

    /// Structural validation of the stack's layers: the format marker, unique layer identities, each
    /// layer's own structure and every layer's mask reference, `O(layers · masks)` identity checks.
    /// It reads no pixels, asks no provider anything and does not read the mask table itself, so a
    /// layer edit and every evaluation path can afford it — [`crate::ModuleRegistry`] compiles
    /// through it, which is how a stack that names a mask it does not carry fails compiling,
    /// rendering, sampling and planning alike instead of quietly rendering unmasked.
    ///
    /// The mask table is [`Self::validate_mask_table`]'s, checked once when a recipe enters the
    /// service.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.format != RECIPE_FORMAT {
            return Err(Error::incompatible(format!(
                "unsupported recipe format {}",
                self.format
            )));
        }
        let mut ids = HashSet::with_capacity(self.layers.len());
        for layer in &self.layers {
            if !ids.insert(&layer.id) {
                return Err(Error::validation("duplicate layer identity"));
            }
            layer.validate()?;
            // A layer's mask must be in the same snapshot. A missing one is incompatible data, not
            // a layer that applies everywhere: the effect was committed through a selection, so the
            // host refuses the stack and names both rather than rendering something else.
            if let Some(mask) = &layer.mask
                && !self.masks.iter().any(|candidate| candidate.id == *mask)
            {
                return Err(Error::incompatible(format!(
                    "layer {} references mask {mask}, which this recipe does not carry",
                    layer.id
                )));
            }
        }
        Ok(())
    }

    /// Every stroke reference this recipe carries, in stored order, each with the stroke type its
    /// consumer declared for it and the object that carries it named for a refusal.
    ///
    /// Each part of the recipe that carries strokes declares its own references
    /// ([`crate::path::StrokeCarrier`]), and this is the list of those parts: the masks, whose
    /// brush components carry mask brush strokes, then the Corrections repair layer, whose
    /// operations carry correction strokes ([`crate::modules::RepairCarrier`]). No other layer
    /// payload is read. Cost is `O(components + operations)` and no store is touched: this answers
    /// what a recipe references, not what it resolves to.
    pub(crate) fn stroke_references(&self) -> Result<Vec<crate::path::StrokeReference>, Error> {
        use crate::path::StrokeCarrier;
        let mut found = Vec::new();
        for mask in &self.masks {
            mask.stroke_references(&mut found)?;
        }
        for layer in &self.layers {
            if layer.effect_id == crate::modules::CORRECTIONS_EFFECT {
                crate::modules::RepairCarrier(layer).stroke_references(&mut found)?;
            }
        }
        Ok(found)
    }

    /// The whole mask table, checked once, where a recipe enters the service: the admission every
    /// new snapshot passes (a commit, a composite, a `mask.*` command, a Restore and an import's
    /// Original) and a drafted `mask.*` gesture's effective recipe. Compiling trusts a recipe that
    /// entered this way and does not check the table again.
    ///
    /// In order: the per-recipe limits, unique identities, each mask's own structure and the
    /// serialized-bytes bound; then every stroke the table references, resolved against the table
    /// the recipe was hydrated with, and the per-mask point bound; then every component through the
    /// host's kind table. The strokes come before the kinds because they are the more basic fact: a
    /// kind this build does not know is a statement about the build, while a reference the store
    /// cannot answer is the stored data disagreeing with itself. Each refusal is the store's or the
    /// kind table's own, naming what it refused. It reads the recipe and rewrites nothing.
    ///
    /// Cost is `O(components + strokes)` plus one serialization of the mask table, and nothing at
    /// all for a recipe without masks — every recipe without a local adjustment.
    pub(crate) fn validate_mask_table(&self) -> Result<(), Error> {
        self.validate_masks()?;
        self.validate_strokes()?;
        for mask in &self.masks {
            crate::mask::validate_component_kinds(mask)?;
        }
        Ok(())
    }

    /// Resolve every stroke the mask table references against the table the recipe was hydrated
    /// with, and enforce the per-mask point bound while the strokes are in hand, so a missing or
    /// corrupt stroke refuses by name instead of drawing something else. The store's own refusal is
    /// returned, naming the component that referenced it.
    fn validate_strokes(&self) -> Result<(), Error> {
        let references = self.stroke_references()?;
        if references.is_empty() {
            return Ok(());
        }
        for reference in &references {
            self.strokes.check_reference(reference).map_err(|error| {
                Error::new(
                    error.kind,
                    format!("{} referenced by {}", error.detail, reference.what),
                )
            })?;
        }
        for mask in &self.masks {
            let mut points = 0_usize;
            for component in &mask.components {
                let what = format!("component {} of mask {}", component.name, mask.name);
                for id in crate::path::references(&component.payload, &what)? {
                    points += self
                        .strokes
                        .get::<crate::mask::Stroke>(&id)
                        .map_or(0, crate::mask::Stroke::point_count);
                }
            }
            if points > POINTS_PER_MASK {
                return Err(Error::resource_limit(format!(
                    "mask {} holds {points} stored path positions; the limit is \
                         {POINTS_PER_MASK} points per mask",
                    mask.name
                )));
            }
        }
        Ok(())
    }

    /// The mask table's structure: the per-recipe limits, unique identities and each mask's own
    /// structure. The serialized-bytes bound is measured only when there are masks, so an unmasked
    /// recipe — every recipe without a local adjustment — pays nothing for it.
    fn validate_masks(&self) -> Result<(), Error> {
        if self.masks.is_empty() {
            return Ok(());
        }
        if self.masks.len() > MASKS_PER_RECIPE {
            return Err(Error::resource_limit(format!(
                "recipe has {} masks; the limit is {MASKS_PER_RECIPE} masks per recipe",
                self.masks.len()
            )));
        }
        let mut ids = HashSet::with_capacity(self.masks.len());
        for mask in &self.masks {
            mask.validate()?;
            if !ids.insert(&mask.id) {
                return Err(Error::validation("duplicate mask identity"));
            }
        }
        // Every history entry stores a complete stack, so the mask table's size is multiplied by
        // the number of entries a session writes. The bound fails explicitly instead of letting a
        // brush session grow the catalog without a stated limit.
        let bytes = serde_json::to_vec(&self.masks)
            .map_err(|e| Error::internal(format!("cannot measure masks: {e}")))?
            .len();
        if bytes > MASK_BYTES_PER_RECIPE {
            return Err(Error::resource_limit(format!(
                "recipe masks serialize to {bytes} bytes; the limit is {MASK_BYTES_PER_RECIPE} serialized mask bytes per recipe"
            )));
        }
        Ok(())
    }
    /// Insert a layer at `index`, keeping every other layer and its order; `layers.len()` appends.
    /// The host chooses the index from the effect's declared stage, so a pixel-stage layer joins
    /// the stack before the geometry tail that must carry it. An index past the end is a
    /// validation error.
    pub(crate) fn with_layer_inserted(&self, index: usize, layer: Layer) -> Result<Self, Error> {
        layer.validate()?;
        if index > self.layers.len() {
            return Err(Error::validation(format!(
                "layer index {index} is outside the {} layers of the stack",
                self.layers.len()
            )));
        }
        let mut next = self.clone();
        next.layers.insert(index, layer);
        next.validate()?;
        Ok(next)
    }
    /// Replace the layer with the same identity in place, keeping every other layer and every
    /// position. An identity that is not in this recipe is a validation error.
    pub(crate) fn with_layer_replaced(&self, layer: Layer) -> Result<Self, Error> {
        layer.validate()?;
        let position = self
            .layers
            .iter()
            .position(|existing| existing.id == layer.id)
            .ok_or_else(|| Error::validation("plan updates a layer that is not in the stack"))?;
        let mut next = self.clone();
        next.layers[position] = layer;
        next.validate()?;
        Ok(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub asset_id: AssetId,
    pub recipe: Recipe,
}

impl Snapshot {
    pub fn original(asset_id: AssetId) -> Self {
        Self {
            id: SnapshotId::new(),
            asset_id,
            recipe: Recipe::default(),
        }
    }
    pub fn append(&self, layer: Layer) -> Result<Self, Error> {
        self.with_layer_inserted(self.recipe.layers.len(), layer)
    }
    /// A new snapshot whose stack carries this layer at `index`. Earlier snapshots keep their own
    /// recipe, so history stays immutable whatever the position.
    pub fn with_layer_inserted(&self, index: usize, layer: Layer) -> Result<Self, Error> {
        Ok(Self {
            id: SnapshotId::new(),
            asset_id: self.asset_id.clone(),
            recipe: self.recipe.with_layer_inserted(index, layer)?,
        })
    }
    /// A new snapshot of the same asset holding this stack, which the host resolved from this one:
    /// the result of one plan or of every step of a composite. Earlier snapshots keep their own
    /// recipe, so history stays immutable.
    #[cfg(test)]
    pub(crate) fn with_recipe(&self, recipe: Recipe) -> Result<Self, Error> {
        recipe.validate()?;
        Ok(Self {
            id: SnapshotId::new(),
            asset_id: self.asset_id.clone(),
            recipe,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub id: EntryId,
    pub asset_id: AssetId,
    pub sequence: u64,
    pub action_id: String,
    /// The one-line label history rows show: the requested action's module label
    /// ([`crate::ToolModule::label`]), or its title, when the entry was committed. Stored with the
    /// entry so a row reads the same however the providers change.
    pub label: String,
    pub parameters: Value,
    pub actor: String,
    pub timestamp_ms: i64,
    pub request_id: Option<String>,
    pub base_revision: u64,
    pub result_revision: u64,
    pub snapshot: Snapshot,
    pub undo_parent: Option<EntryId>,
    pub restore_target: Option<EntryId>,
}

/// One history entry as a history listing shows it: what its row says and where it sits in the
/// graph, without its stack. The catalog keeps these fields in the entry's own columns, so a page of
/// rows decodes no entry; [`HistoryEntry`] is the whole entry, which `history.inspect` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRow {
    pub id: EntryId,
    pub sequence: u64,
    pub action_id: String,
    pub label: String,
    pub actor: String,
    pub timestamp_ms: i64,
    pub undo_parent: Option<EntryId>,
    pub restore_target: Option<EntryId>,
    /// Auto-collapse hid this entry: a later edit of the same control replaced its value, so a page
    /// lists it only when asked for collapsed entries. The entry itself is kept as it was written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
}

impl From<&HistoryEntry> for HistoryRow {
    fn from(entry: &HistoryEntry) -> Self {
        Self {
            id: entry.id.clone(),
            sequence: entry.sequence,
            action_id: entry.action_id.clone(),
            label: entry.label.clone(),
            actor: entry.actor.clone(),
            timestamp_ms: entry.timestamp_ms,
            undo_parent: entry.undo_parent.clone(),
            restore_target: entry.restore_target.clone(),
            collapsed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation {
    pub expected_revision: u64,
    pub request_id: String,
    pub actor: String,
}

impl Mutation {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        validate_request(&self.request_id, &self.actor)
    }
}

/// The mutation envelope of a method that changes nothing with a revision: the preset library,
/// versions, the catalog's import and artifact collection, and module permissions, resources and
/// capability jobs. It is [`Mutation`] without `expected_revision`, and a retry of the
/// same `request_id` returns the first answer exactly as it does for an edit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationRequest {
    pub request_id: String,
    pub actor: String,
}

impl MutationRequest {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        validate_request(&self.request_id, &self.actor)
    }
}

/// The request identity and actor every mutation envelope carries: 1..128 bytes each.
fn validate_request(request_id: &str, actor: &str) -> Result<(), Error> {
    if request_id.is_empty() || request_id.len() > 128 {
        return Err(Error::validation(
            "request_id must contain 1..128 characters",
        ));
    }
    if actor.is_empty() || actor.len() > 128 {
        return Err(Error::validation("actor must contain 1..128 characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A mask with one component of a kind this build knows nothing about, which is the case the
    /// model has to carry: a well-formed kind token and a payload nothing here reads.
    fn future_mask() -> Mask {
        let mut mask = Mask::new("Mask 1");
        let name = mask.next_component_name("future-kind");
        mask.components.push(Component::new(
            name,
            ComponentMode::Add,
            "future-kind",
            json!({"nested": {"points": [[0.25, 0.5], [0.75, 0.5]]}, "flag": true, "n": 3.5}),
        ));
        mask
    }

    fn masked_layer(mask: &Mask) -> Layer {
        Layer {
            mask: Some(mask.id.clone()),
            ..Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}))
        }
    }

    #[test]
    fn masks_ride_in_the_snapshot_and_an_unknown_component_kind_survives_byte_for_byte() {
        let mask = future_mask();
        let mut snapshot = Snapshot::original(AssetId::new());
        snapshot.recipe.masks.push(mask.clone());
        snapshot.recipe.layers.push(masked_layer(&mask));
        snapshot.recipe.validate().unwrap();
        let encoded = serde_json::to_vec(&snapshot).unwrap();
        let reopened: Snapshot = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(reopened, snapshot, "the whole snapshot round-trips");
        // Retention is about the bytes, not about equality of a type this build understands: the
        // stored kind and payload come back exactly as they were written, unparsed and unrewritten.
        let stored = &reopened.recipe.masks[0].components[0];
        assert_eq!(stored.kind, "future-kind");
        assert_eq!(
            serde_json::to_string(&stored.payload).unwrap(),
            serde_json::to_string(&mask.components[0].payload).unwrap()
        );
        assert_eq!(
            reopened.recipe.layers[0].mask.as_ref(),
            Some(&mask.id),
            "the layer still names the mask it was committed through"
        );
        // Nothing in validation asks what a kind means, so an unknown one is not a reason to refuse
        // a stack; the provider table that parses payloads reports an unknown kind on its own.
        assert!(reopened.recipe.validate().is_ok());
    }

    #[test]
    fn a_recipe_stored_without_a_mask_table_is_refused_rather_than_defaulted() {
        let current = serde_json::to_value(Recipe::default()).unwrap();
        assert_eq!(current["masks"], json!([]), "masks are always written");
        let older = json!({"format": RECIPE_FORMAT, "layers": []});
        assert!(
            serde_json::from_value::<Recipe>(older).is_err(),
            "a recipe shape without masks fails explicitly instead of becoming an unmasked one"
        );
        // A layer always writes its mask reference, so a stored stack states for every layer
        // whether it was committed through a selection. The recipe is the unit whose shape is
        // marked, and the required table above is what refuses the older one.
        let layer = serde_json::to_value(Layer::new(
            "test.layer",
            json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}),
        ))
        .unwrap();
        assert_eq!(layer["mask"], Value::Null);
    }

    #[test]
    fn a_layer_may_only_name_a_mask_its_own_recipe_carries() {
        let mask = future_mask();
        let layer = masked_layer(&mask);
        let dangling = Recipe {
            format: RECIPE_FORMAT,
            layers: vec![layer.clone()],
            masks: Vec::new(),
            ..Recipe::default()
        };
        let error = dangling.validate().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Incompatible);
        assert!(
            error.detail.contains(layer.id.as_str()) && error.detail.contains(mask.id.as_str()),
            "the error names both the layer and the mask: {}",
            error.detail
        );
        assert_eq!(
            dangling.layers.len(),
            1,
            "the refused stack is left as it stands"
        );
        assert!(
            Recipe {
                masks: vec![mask],
                ..dangling
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn mask_structure_is_validated_and_names_what_it_refuses() {
        let mut mask = future_mask();
        let subtract = Component {
            mode: ComponentMode::Subtract,
            ..mask.components[0].clone()
        };
        let first_subtracts = Mask {
            components: vec![subtract.clone()],
            ..mask.clone()
        };
        let error = first_subtracts.validate().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(
            error.detail,
            "Mask 1 would start with subtract; the first component of a mask is always add"
        );
        // A second component in any mode is ordinary: only the first is constrained.
        let second = Component::new("Radial 1", ComponentMode::Intersect, "radial", json!({}));
        mask.components.push(second.clone());
        mask.validate().unwrap();

        let duplicate_identity = Mask {
            components: vec![mask.components[0].clone(), mask.components[0].clone()],
            ..mask.clone()
        };
        assert_eq!(
            duplicate_identity.validate().unwrap_err().detail,
            "duplicate component identity in mask Mask 1"
        );
        let duplicate_name = Mask {
            components: vec![
                mask.components[0].clone(),
                Component {
                    name: mask.components[0].name.clone(),
                    ..second
                },
            ],
            ..mask.clone()
        };
        assert_eq!(
            duplicate_name.validate().unwrap_err().detail,
            "duplicate component name Future kind 1 in mask Mask 1"
        );
        for amount in [-0.5, 100.5, f64::NAN, f64::INFINITY] {
            let error = Mask {
                amount,
                ..mask.clone()
            }
            .validate()
            .unwrap_err();
            assert_eq!(error.kind, ErrorKind::Validation, "amount {amount}");
            assert_eq!(
                error.detail,
                "mask Mask 1 amount must be a number within 0..=100"
            );
        }
        for edge in [0.0, Mask::FULL_AMOUNT] {
            assert!(
                Mask {
                    amount: edge,
                    ..mask.clone()
                }
                .validate()
                .is_ok()
            );
        }
        for name in ["", " Mask 1", "Mask\n1", &"M".repeat(MAX_MASK_NAME + 1)] {
            assert_eq!(
                Mask {
                    name: name.into(),
                    ..mask.clone()
                }
                .validate()
                .unwrap_err()
                .detail,
                format!("mask name must contain 1..={MAX_MASK_NAME} printable characters")
            );
        }
        // A kind is an identity token, whether or not this build knows it; a display name is not.
        for kind in ["", "Brush", "future kind"] {
            let refused = Mask {
                components: vec![Component::new(
                    "Brush 1",
                    ComponentMode::Add,
                    kind,
                    json!({}),
                )],
                ..mask.clone()
            };
            assert_eq!(
                refused.validate().unwrap_err().detail,
                format!("component Brush 1 has an invalid kind {kind:?}")
            );
        }
    }

    #[test]
    fn a_component_ordinal_is_spent_once_and_never_reused() {
        let mut mask = Mask::new("Mask 1");
        assert_eq!(mask.next_component_name("brush"), "Brush 1");
        assert_eq!(mask.next_component_name("radial"), "Radial 1");
        assert_eq!(mask.next_component_name("brush"), "Brush 2");
        assert_eq!(
            mask.next_component_name("luminance-range"),
            "Luminance range 1"
        );
        // Deleting a component does not return its ordinal: a history row that says Brush 1 can
        // only ever have meant the component it was written about.
        mask.components.push(Component::new(
            "Brush 3",
            ComponentMode::Add,
            "brush",
            json!({}),
        ));
        mask.components.clear();
        assert_eq!(mask.next_component_name("brush"), "Brush 3");
        assert_eq!(mask.next_ordinal["brush"], 3);
        assert_eq!(mask.next_ordinal["radial"], 1);
    }

    /// Strokes are found from the mask table only: a layer payload is never scanned, so a layer
    /// that happens to carry the reserved field references nothing and resolves nothing, while a
    /// component carrying it is read in stored order and named for a refusal.
    #[test]
    fn strokes_are_found_from_the_mask_table_and_never_from_a_layer_payload() {
        let held = "a".repeat(32);
        let ignored = "b".repeat(32);
        let mut mask = Mask::new("Mask 1");
        let name = mask.next_component_name("brush");
        mask.components.push(Component::new(
            name,
            ComponentMode::Add,
            "brush",
            json!({ crate::path::STROKES_FIELD: [held] }),
        ));
        let recipe = Recipe {
            layers: vec![Layer {
                payload: json!({ crate::path::STROKES_FIELD: [ignored], "x": 0 }),
                ..Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}))
            }],
            masks: vec![mask],
            ..Recipe::default()
        };
        let found = recipe.stroke_references().unwrap();
        assert_eq!(
            found
                .iter()
                .map(|reference| (reference.what.as_str(), reference.id.as_str()))
                .collect::<Vec<_>>(),
            [("component Brush 1 of mask Mask 1", held.as_str())],
            "the component's reference and nothing from the layer"
        );
        assert_eq!(
            found[0].kind,
            crate::path::StrokeType::of::<crate::mask::Stroke>(),
            "a mask declares its references as brush strokes"
        );
        // A malformed field in a layer payload is not the host's to read either.
        let unread = Recipe {
            layers: vec![Layer {
                payload: json!({ crate::path::STROKES_FIELD: 7 }),
                ..Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}))
            }],
            ..Recipe::default()
        };
        assert!(unread.stroke_references().unwrap().is_empty());
    }

    #[test]
    fn the_declared_mask_limits_are_refused_by_the_limit_they_name() {
        let mask = future_mask();
        let mut recipe = Recipe {
            masks: (0..MASKS_PER_RECIPE)
                .map(|index| Mask {
                    name: format!("Mask {index}"),
                    ..Mask::new("Mask")
                })
                .collect(),
            ..Recipe::default()
        };
        recipe.validate_mask_table().unwrap();
        recipe.masks.push(Mask::new("One too many"));
        let error = recipe.validate_mask_table().unwrap_err();
        assert_eq!(error.kind, ErrorKind::ResourceLimit);
        assert_eq!(
            error.detail,
            format!(
                "recipe has {} masks; the limit is {MASKS_PER_RECIPE} masks per recipe",
                MASKS_PER_RECIPE + 1
            )
        );

        let components = |count: usize| {
            (0..count)
                .map(|index| {
                    Component::new(
                        format!("Brush {index}"),
                        ComponentMode::Add,
                        "brush",
                        json!({}),
                    )
                })
                .collect::<Vec<_>>()
        };
        let full = Mask {
            components: components(COMPONENTS_PER_MASK),
            ..mask.clone()
        };
        full.validate().unwrap();
        let error = Mask {
            components: components(COMPONENTS_PER_MASK + 1),
            ..mask.clone()
        }
        .validate()
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::ResourceLimit);
        assert_eq!(
            error.detail,
            format!(
                "mask Mask 1 has {} components; the limit is {COMPONENTS_PER_MASK} components per \
                 mask",
                COMPONENTS_PER_MASK + 1
            )
        );

        // One payload well inside every other limit, whose bytes are not: the bound is on what a
        // snapshot stores, because every history entry stores all of it.
        let heavy = Mask {
            components: vec![Component::new(
                "Brush 1",
                ComponentMode::Add,
                "brush",
                json!({"points": vec![[0.123_456_7_f64, 0.765_432_1]; 14_000]}),
            )],
            ..mask
        };
        let bytes = serde_json::to_vec(&vec![heavy.clone()]).unwrap().len();
        assert!(bytes > MASK_BYTES_PER_RECIPE, "{bytes} bytes");
        let error = Recipe {
            masks: vec![heavy],
            ..Recipe::default()
        }
        .validate_mask_table()
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::ResourceLimit);
        assert_eq!(
            error.detail,
            format!(
                "recipe masks serialize to {bytes} bytes; the limit is {MASK_BYTES_PER_RECIPE} \
                 serialized mask bytes per recipe"
            )
        );
    }

    #[test]
    fn snapshots_are_complete_immutable_and_round_trip() {
        let original = Snapshot::original(AssetId::new());
        let a = original
            .append(Layer::new(
                "test.layer",
                json!({"x": 1, "y": 2, "rgb": [3, 4, 5]}),
            ))
            .unwrap();
        let b = a
            .append(Layer::new(
                "test.layer",
                json!({"x": 1, "y": 2, "rgb": [6, 7, 8]}),
            ))
            .unwrap();
        assert!(original.recipe.layers.is_empty());
        assert_eq!(a.recipe.layers.len(), 1);
        assert_eq!(b.recipe.layers.len(), 2);
        let encoded = serde_json::to_vec(&b).unwrap();
        assert_eq!(serde_json::from_slice::<Snapshot>(&encoded).unwrap(), b);
    }

    #[test]
    fn invalid_identity_structure_and_duplicates_are_rejected() {
        assert!(serde_json::from_str::<AssetId>("\"bad\"").is_err());
        let mut recipe = Recipe::default();
        let layer = Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}));
        recipe.layers.extend([layer.clone(), layer]);
        assert!(recipe.validate().is_err());
        let unsupported = Recipe {
            format: 99,
            layers: Vec::new(),
            masks: Vec::new(),
            ..Recipe::default()
        };
        assert_eq!(
            unsupported.validate().unwrap_err().kind,
            ErrorKind::Incompatible
        );
        let nameless = Layer {
            id: LayerId::new(),
            effect_id: String::new(),
            effect_format: EFFECT_FORMAT,
            payload: json!({}),
            mask: None,
            artifacts: Vec::new(),
        };
        assert_eq!(nameless.validate().unwrap_err().kind, ErrorKind::Validation);
        // Payload shape and effect format are the providing module's business, not the model's.
        assert!(
            Layer {
                effect_format: 99,
                payload: json!({"x": 1}),
                ..Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}))
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn a_layer_is_inserted_at_its_position_and_an_index_past_the_end_is_rejected() {
        let recipe = Recipe {
            format: RECIPE_FORMAT,
            layers: vec![
                Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]})),
                Layer::new("test.layer", json!({"x": 1, "y": 1, "rgb": [4, 5, 6]})),
            ],
            masks: Vec::new(),
            ..Recipe::default()
        };
        let joined = Layer::orientation(Orientation::NEUTRAL);
        for index in 0..=recipe.layers.len() {
            let next = recipe.with_layer_inserted(index, joined.clone()).unwrap();
            assert_eq!(next.layers.len(), 3);
            assert_eq!(next.layers[index], joined, "inserted at {index}");
            let kept: Vec<&Layer> = next
                .layers
                .iter()
                .filter(|layer| layer.id != joined.id)
                .collect();
            assert_eq!(kept, recipe.layers.iter().collect::<Vec<_>>(), "order kept");
            assert_eq!(recipe.layers.len(), 2, "the original recipe is untouched");
        }
        let error = recipe.with_layer_inserted(3, joined).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(
            error.detail,
            "layer index 3 is outside the 2 layers of the stack"
        );
        let duplicate = recipe.layers[1].clone();
        assert_eq!(
            recipe.with_layer_inserted(0, duplicate).unwrap_err().kind,
            ErrorKind::Validation,
            "a duplicate identity is rejected wherever it is inserted"
        );
    }

    #[test]
    fn a_layer_lists_each_artifact_once_and_at_most_sixteen() {
        let artifact = |index: usize| ArtifactId::for_hash(&format!("{index:064x}")).unwrap();
        let plain = Layer::new("test.layer", json!({"x": 0, "y": 0, "rgb": [1, 2, 3]}));
        assert_eq!(
            serde_json::to_value(&plain).unwrap().get("artifacts"),
            None,
            "a layer without artifacts serializes exactly as before"
        );
        let full = Layer {
            artifacts: (0..MAX_LAYER_ARTIFACTS).map(artifact).collect(),
            ..plain.clone()
        };
        full.validate().unwrap();
        let encoded = serde_json::to_value(&full).unwrap();
        assert_eq!(encoded["artifacts"][0], json!(artifact(0).as_str()));
        assert_eq!(serde_json::from_value::<Layer>(encoded).unwrap(), full);
        let excess = Layer {
            artifacts: (0..=MAX_LAYER_ARTIFACTS).map(artifact).collect(),
            ..plain.clone()
        };
        let error = excess.validate().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(
            error.detail.contains("17 artifacts, more than 16"),
            "{error}"
        );
        let repeated = Layer {
            artifacts: vec![artifact(1), artifact(2), artifact(1)],
            ..plain
        };
        let error = repeated.validate().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(
            error
                .detail
                .ends_with(&format!("references artifact {} twice", artifact(1))),
            "{error}"
        );
    }
}

//! Plain-data module descriptors: one serializable source for API discovery, generated controls
//! and every validation limit a module declares.
//!
//! `types` holds the shapes a module declares and a client reads, the control variants and their
//! resolution among them; `validate` the rules a descriptor is registered against; `values` the
//! checks a request's values meet against their declarations, the settings check among them; and
//! `labels` how a label or a refusal names a value.
#[cfg(test)]
mod brush_tests;
mod chord;
mod labels;
#[cfg(test)]
mod labels_tests;
#[cfg(test)]
mod testing;
mod types;
#[cfg(test)]
mod types_tests;
mod validate;
#[cfg(test)]
mod validate_tests;
mod values;
#[cfg(test)]
mod values_tests;

pub use chord::{Chord, HOST_CHORDS, host_chord};
pub(crate) use labels::{label_value, not_applicable, title_case};
pub use types::{
    ActionControl, ActionDescriptor, ActionStyle, AnalysisAction, Availability, CanvasInteraction,
    ChoiceStyle, ColorStyle, Control, CurveBackground, CurveChannel, CurveControl, CurveRegions,
    EffectDescriptor, EffectStage, GroupControl, GroupSwatch, ModuleDescriptor, ModuleLayout,
    NumberControl, NumberStyle, ParameterDescriptor, ParameterKind, PickerControl, PresetsControl,
    QueryChoiceControl, RailDecoration, ResetAction, StoredControl, resolve_control,
    resolve_group_reset,
};
pub use types::{
    BrushEdit, BrushSource, ChoiceControl, ColorControl, ControlCondition, ControlVariant,
    EffectOperations, IdentityKind, MAX_OPERATIONS, OPERATIONS_FIELD, RangeControl,
    ResolvedControl, ResolvedReset, TaskChoice, TaskControl, ToggleControl, ViewControl,
    WheelControl, WheelStyle,
};
pub use types::{MAX_LOCK_REASON, ModuleLock, Toolset};
pub(crate) use types::{MAX_SECRET_LENGTH, PRESET_SETTINGS, SETTINGS_ORIGIN};
pub(crate) use validate::{
    check_declaration, check_parameter_declarations, valid_identity, valid_name,
};
pub(crate) use values::{
    MAX_SETTINGS_ACTIONS, MAX_SETTINGS_FIELDS, check_declared_values, check_settings, check_target,
    decode_parameters, take_parameters,
};
pub use values::{check_parameters, check_value};

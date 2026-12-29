//! The rules a descriptor is registered against: identities, declared parameters and their hints,
//! controls and their bindings, resets, canvas interactions and the presets control, for a module
//! and, with the host's three differences, for the host's own descriptors.
use super::chord::{Chord, host_chord};
use super::types::{
    ActionControl, ActionDescriptor, BrushEdit, BrushSource, CanvasInteraction, ChoiceControl,
    ColorControl, Control, CurveControl, EffectStage, GroupControl, IdentityKind,
    MAX_ARTIFACTS_PARAMETER, MAX_OPERATIONS, MAX_SECRET_LENGTH, ModuleDescriptor, ModuleLayout,
    NumberControl, PRESET_SETTINGS, ParameterDescriptor, ParameterKind, PickerControl,
    PresetsControl, QueryChoiceControl, RailDecoration, RangeControl, ResetAction, SETTINGS_ORIGIN,
    StoredControl, TaskControl, ToggleControl, ViewControl, WheelControl,
};
use super::values::check_value;
use crate::Error;
use std::collections::HashSet;

/// Groups nest for layout only; a descriptor deeper than this is rejected rather than walked.
const MAX_CONTROL_DEPTH: usize = 8;

/// The longest text a `string` parameter may declare, in characters.
const MAX_STRING_LENGTH: usize = 256;

fn valid_segments(value: &str, separator: char, alphabetic_segments: bool) -> bool {
    !value.is_empty()
        && value.split(separator).enumerate().all(|(index, segment)| {
            let mut bytes = segment.bytes();
            let Some(first) = bytes.next() else {
                return false;
            };
            let starts = first.is_ascii_lowercase()
                || (!alphabetic_segments && index > 0 && first.is_ascii_digit());
            starts && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Module and effect identity: lowercase words separated by dots, e.g. `example.module.effect`.
pub(crate) fn valid_identity(value: &str) -> bool {
    valid_segments(value, '.', true)
}

/// Action and parameter identity: lowercase words separated by hyphens, e.g. `set-pixel`.
pub(crate) fn valid_name(value: &str) -> bool {
    valid_segments(value, '-', false)
}

impl ModuleDescriptor {
    /// Reject every descriptor a client could not render or validate against.
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_as(Declarer::Module)
    }

    /// [`Self::validate`] for a descriptor the **host** publishes for its own objects
    /// ([`crate::ModuleRegistry::host_descriptors`]), which meets every rule a module's does except
    /// the three that describe what only the host may declare:
    ///
    /// - an action or query identity is the method a client calls, one lowercase family word, a dot
    ///   and a hyphenated name (`mask.create-linear`, `mask.list`): the host's commands live in its
    ///   own method namespace, as `history.*` does, and a module identity may carry no dot, which is
    ///   what keeps the two namespaces apart;
    /// - a parameter name may join its words with `_` as well as `-`, because a host command's
    ///   geometry parameters are its stored payload's field names (`radius_x`);
    /// - a parameter may be of a host-only kind ([`ParameterKind::host_only`]), which names one of
    ///   the host's own objects.
    ///
    /// It adds one rule a module does not have: **a host control declares no variants**. A variant
    /// applies only on the global target, and a host control always addresses one of the host's
    /// objects — a mask control is always masked — so a variant on one could never apply.
    pub(crate) fn validate_host(&self) -> Result<(), Error> {
        self.validate_as(Declarer::Host)
    }

    fn validate_as(&self, declarer: Declarer) -> Result<(), Error> {
        if !valid_identity(&self.id) {
            return Err(Error::validation(format!(
                "invalid module identity {}",
                self.id
            )));
        }
        if self.title.trim().is_empty() {
            return Err(Error::validation(format!(
                "module {} has no title",
                self.id
            )));
        }
        if let Some(lock) = &self.locked
            && (lock.reason.trim().is_empty()
                || lock.reason.len() > super::MAX_LOCK_REASON
                || lock.reason.chars().any(char::is_control))
        {
            return Err(Error::validation(format!(
                "module {} is locked without a reason of 1..={} printable bytes",
                self.id,
                super::MAX_LOCK_REASON
            )));
        }
        let mut effects = HashSet::with_capacity(self.effects.len());
        for effect in &self.effects {
            if !valid_identity(&effect.id) {
                return Err(Error::validation(format!(
                    "invalid effect identity {}",
                    effect.id
                )));
            }
            if !effects.insert(effect.id.as_str()) {
                return Err(Error::validation(format!("duplicate effect {}", effect.id)));
            }
            if let Some(repeated) = effect
                .sources
                .iter()
                .enumerate()
                .find_map(|(at, kind)| effect.sources[..at].contains(kind).then_some(kind))
            {
                return Err(Error::validation(format!(
                    "effect {} lists source kind {} twice",
                    effect.id,
                    repeated.label()
                )));
            }
            if let Some(operations) = effect.operations {
                // The list is one layer's, addressed by the one identity a module may mint.
                if !effect.single
                    || !(1..=MAX_OPERATIONS).contains(&operations.max)
                    || operations.identity != IdentityKind::Correction
                {
                    return Err(Error::validation(format!(
                        "effect {} declares operations {{identity: {}, max: {}}}; an operation \
                         list is a single effect's, of at most 1..={MAX_OPERATIONS} corrections",
                        effect.id,
                        serde_json::to_value(operations.identity)
                            .ok()
                            .and_then(|value| value.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                        operations.max
                    )));
                }
            }
            // A mask is stored in content-stage coordinates, so an effect whose input is not that
            // content stage has nothing to read one in: a geometry effect changes the stage and a
            // finish effect is defined in the output coordinates the geometry tail produced.
            if effect.maskable
                && matches!(effect.stage, EffectStage::Geometry | EffectStage::Finish)
            {
                return Err(Error::validation(format!(
                    "effect {} declares maskable at the {} stage, which a mask stored in \
                     content-stage coordinates cannot reach",
                    effect.id,
                    effect.stage.as_str()
                )));
            }
        }
        let mut actions = HashSet::with_capacity(self.actions.len());
        for action in &self.actions {
            check_declared(declarer, action, "action", &mut actions)?;
        }
        // A query declares and validates exactly like an action, in its own identity namespace.
        let mut queries = HashSet::with_capacity(self.queries.len());
        for query in &self.queries {
            check_declared(declarer, query, "query", &mut queries)?;
            if query.analysis.is_some() {
                return Err(Error::validation(
                    "a query cannot declare an analysis action",
                ));
            }
            if query.shortcut.is_some() {
                return Err(Error::validation(format!(
                    "query {} declares a shortcut; only an action can",
                    query.id
                )));
            }
        }
        if declarer == Declarer::Module {
            self.check_operation_identities()?;
        }
        let mut chords = HashSet::new();
        for action in &self.actions {
            let Some(chord) = action.shortcut else {
                continue;
            };
            check_shortcut(action, chord)?;
            if !chords.insert(chord) {
                return Err(Error::validation(format!(
                    "shortcut {chord} of action {} is declared twice in module {}",
                    action.id, self.id
                )));
            }
        }
        for action in &self.actions {
            let Some(analysis) = &action.analysis else {
                continue;
            };
            if action.patch || !action.parameters.is_empty() || analysis.writes.is_empty() {
                return Err(Error::validation(
                    "an analysis action has no parameters, is not a patch and declares the fields it writes",
                ));
            }
            self.declared_query(&analysis.query)?;
            for (patch, fields) in &analysis.writes {
                let patch = self.declared_action(patch)?;
                if !patch.patch || fields.is_empty() {
                    return Err(Error::validation(
                        "analysis writes must name non-empty field patches",
                    ));
                }
                let mut unique = HashSet::new();
                for field in fields {
                    self.declared_parameter(patch, field)?;
                    if !unique.insert(field) {
                        return Err(Error::validation("analysis writes a field more than once"));
                    }
                }
            }
        }
        // Settings, capabilities, resources and tasks refer to each other and to the
        // actions above, so they are checked together once those are known to be sound.
        crate::capabilities::descriptor::validate(self)?;
        self.validate_controls()?;
        if declarer == Declarer::Host
            && let Some(control) = with_variants(&self.controls)
        {
            return Err(Error::validation(format!(
                "{} control of host descriptor {} declares variants, which apply only on the \
                 global target a host control never addresses",
                control.kind_name(),
                self.id
            )));
        }
        // One picker stands for one pick mode, so two on screen would be two ways into the same
        // mode. Each tab of a row may hold one, since only one tab shows.
        let pickers = Self::pickers_shown(&self.controls, self.layout);
        if pickers > 1 {
            return Err(Error::validation(format!(
                "module {} shows {pickers} picker controls at once; a module shows at most one",
                self.id
            )));
        }
        // One library per module: two would show the same presets twice with no way to say which
        // one a client should render.
        let presets = Self::count(&self.controls, &|control| {
            matches!(control, Control::Presets(_))
        });
        if presets > 1 {
            return Err(Error::validation(format!(
                "module {} declares {presets} presets controls; a module declares at most one",
                self.id
            )));
        }
        if Self::count(&self.controls, &|control| {
            matches!(control, Control::QueryChoice(_))
        }) > 1
        {
            return Err(Error::validation(format!(
                "module {} declares more than one query-choice control",
                self.id
            )));
        }
        self.check_reset(self.reset.as_ref())?;
        match &self.canvas {
            Some(CanvasInteraction::PointPick {
                action,
                x,
                y,
                title,
                shortcut,
                icon,
                commit,
            }) => {
                self.check_canvas_mode(title, shortcut.as_deref(), icon.as_deref())?;
                let declared = self.declared_action(action)?;
                for name in [x, y] {
                    let parameter = self.declared_parameter(declared, name)?;
                    if !matches!(parameter.kind, ParameterKind::Integer { .. }) {
                        return Err(Error::validation(format!(
                            "canvas parameter {name} of action {action} is not an integer"
                        )));
                    }
                }
                // A committing pick sends the two coordinates and nothing else, so they must be
                // the whole request its action takes.
                if *commit
                    && let Some(other) = declared
                        .parameters
                        .iter()
                        .find(|parameter| parameter.name != *x && parameter.name != *y)
                {
                    return Err(Error::validation(format!(
                        "canvas action {action} commits on a pick but declares parameter {}",
                        other.name
                    )));
                }
            }
            Some(CanvasInteraction::SampleApply {
                query,
                x,
                y,
                action,
                title,
                shortcut,
                icon,
                drag: _,
            }) => {
                self.check_canvas_mode(title, shortcut.as_deref(), icon.as_deref())?;
                // The query answers the pick and the action receives its result, so both identities
                // and both coordinate parameters must be declared here before a client sees them.
                let declared = self.declared_query(query)?;
                for name in [x, y] {
                    let parameter = self.declared_parameter(declared, name)?;
                    if !matches!(parameter.kind, ParameterKind::Integer { .. }) {
                        return Err(Error::validation(format!(
                            "canvas parameter {name} of query {query} is not an integer"
                        )));
                    }
                }
                self.declared_action(action)?;
            }
            Some(CanvasInteraction::DrawLines {
                action,
                lines,
                title,
                shortcut,
                icon,
            }) => {
                self.check_canvas_mode(title, shortcut.as_deref(), icon.as_deref())?;
                let declared = self.declared_action(action)?;
                // The lines are the whole request, and each has two ends.
                let whole = declared.parameters.len() == 1;
                match self.declared_parameter(declared, lines)?.kind {
                    ParameterKind::Points {
                        points_min,
                        points_max,
                    } if whole && points_min % 2 == 0 && points_max % 2 == 0 => {}
                    _ => {
                        return Err(Error::validation(format!(
                            "canvas action {action} must take only {lines}, a points parameter bounded by whole lines"
                        )));
                    }
                }
            }
            // The host's pick into a mask: a module's pick is a point pick or a sample-apply.
            Some(CanvasInteraction::AreaPick { .. }) => {
                return Err(Error::validation(format!(
                    "module {} declares an area-pick canvas, which only the host declares for a mask",
                    self.id
                )));
            }
            Some(CanvasInteraction::CropFrame {
                effect,
                action,
                angle,
                x,
                y,
                width,
                height,
                fit_action,
                aspect,
                level,
                title,
                shortcut,
                icon,
            }) => {
                self.check_canvas_mode(title, shortcut.as_deref(), icon.as_deref())?;
                if !self
                    .effects
                    .iter()
                    .any(|owned| owned.id == *effect && owned.stage == EffectStage::Geometry)
                {
                    return Err(Error::validation(format!(
                        "crop-frame effect {effect} is not an owned geometry effect of module {}",
                        self.id
                    )));
                }
                let declared = self.declared_action(action)?;
                for name in [angle, x, y, width, height] {
                    self.canvas_number(declared, name)?;
                }
                let fit = self.declared_action(fit_action)?;
                let chosen = self.declared_parameter(fit, aspect)?;
                if !matches!(chosen.kind, ParameterKind::Enum { .. }) {
                    return Err(Error::validation(format!(
                        "canvas parameter {aspect} of action {fit_action} is not an enum"
                    )));
                }
                // Fitting a ratio needs the draft angle, so the fit action declares one too.
                self.canvas_number(fit, angle)?;
                if let Some(level) = level
                    && !self.declared_query(level)?.parameters.is_empty()
                {
                    return Err(Error::validation(format!(
                        "crop-frame level query {level} takes parameters, which the frame has none for"
                    )));
                }
            }
            Some(CanvasInteraction::BrushMask {
                action,
                points,
                radius,
                feather,
                opacity,
                mode,
                source,
                edit,
                title,
                shortcut,
                icon,
            }) => {
                self.check_canvas_mode(title, shortcut.as_deref(), icon.as_deref())?;
                self.check_brush(
                    action,
                    points,
                    radius,
                    [feather, opacity, mode],
                    source.as_ref(),
                    edit.as_ref(),
                )?;
            }
            None => {}
        }
        Ok(())
    }

    /// Every binding of a declared brush ([`CanvasInteraction::BrushMask`]): each named parameter
    /// exists on its action with the kind it binds — the path a `points` parameter, the radius and
    /// the source coordinates `number`s, feather and opacity a `number` or an `integer`, the mode an
    /// `enum` — no name is bound twice, the queries are declared, and the edit is a field patch
    /// whose identity parameter is required and of the identity an effect's operation list
    /// declares, and which declares the path, the radius and the source as the action does, so a
    /// dragged value is valid for both. A new path is added whole and names no operation, and is
    /// one photograph's geometry, so the action is not a patch, declares no identity and is not
    /// presettable.
    fn check_brush(
        &self,
        action: &str,
        points: &str,
        radius: &str,
        settings: [&Option<String>; 3],
        source: Option<&BrushSource>,
        edit: Option<&BrushEdit>,
    ) -> Result<(), Error> {
        let [feather, opacity, mode] = settings;
        let numbers: Vec<&str> = std::iter::once(radius)
            .chain(
                source
                    .into_iter()
                    .flat_map(|source| [&*source.x, &*source.y]),
            )
            .collect();
        let named: Vec<&str> = std::iter::once(points)
            .chain(numbers.iter().copied())
            .chain(
                [feather, opacity, mode]
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            )
            .collect();
        let mut bound = HashSet::with_capacity(named.len());
        if let Some(twice) = named.iter().find(|name| !bound.insert(**name)) {
            return Err(Error::validation(format!(
                "brush-mask canvas of module {} binds parameter {twice} twice",
                self.id
            )));
        }
        let add = self.declared_action(action)?;
        if add.patch {
            return Err(Error::validation(format!(
                "brush-mask action {action} is a field patch; a painted path is added whole"
            )));
        }
        if add.preset {
            return Err(Error::validation(format!(
                "brush-mask action {action} paints one photo's path and must declare \
                 preset: false"
            )));
        }
        if let Some(identity) = add
            .parameters
            .iter()
            .find(|parameter| parameter.kind.is_identity())
        {
            return Err(Error::validation(format!(
                "brush-mask action {action} declares identity {}; a new path names no operation",
                identity.name
            )));
        }
        let setting = |declared: &ActionDescriptor, name: &str| -> Result<(), Error> {
            let parameter = self.declared_parameter(declared, name)?;
            if matches!(
                parameter.kind,
                ParameterKind::Number { .. } | ParameterKind::Integer { .. }
            ) {
                Ok(())
            } else {
                Err(Error::validation(format!(
                    "canvas parameter {name} of action {} is not a number or an integer",
                    declared.id
                )))
            }
        };
        self.canvas_points(add, points)?;
        for name in &numbers {
            self.canvas_number(add, name)?;
        }
        for name in [feather, opacity].into_iter().flatten() {
            setting(add, name)?;
        }
        if let Some(mode) = mode
            && !matches!(
                self.declared_parameter(add, mode)?.kind,
                ParameterKind::Enum { .. }
            )
        {
            return Err(Error::validation(format!(
                "canvas parameter {mode} of action {action} is not an enum"
            )));
        }
        if let Some(source) = source {
            self.declared_query(&source.query)?;
        }
        let Some(edit) = edit else {
            return Ok(());
        };
        self.declared_query(&edit.list)?;
        let patch = self.declared_action(&edit.action)?;
        if !patch.patch {
            return Err(Error::validation(format!(
                "brush-mask edit {} is not a field patch",
                edit.action
            )));
        }
        let identity = self.declared_parameter(patch, &edit.operation)?;
        let declared_list = identity.kind.module_identity().is_some_and(|kind| {
            self.effects.iter().any(|effect| {
                effect
                    .operations
                    .is_some_and(|operations| operations.identity == kind)
            })
        });
        if !identity.required || !declared_list {
            return Err(Error::validation(format!(
                "brush-mask edit {} does not require parameter {} as the identity of an \
                 operation list module {} declares",
                edit.action, edit.operation, self.id
            )));
        }
        // What a pin, source or size drag sends must mean on the edit what it means on the add;
        // a setting the edit declares too must agree as well.
        let dragged = std::iter::once(points).chain(numbers.iter().copied());
        let settings = [feather, opacity, mode]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|name| patch.parameter(name).is_some());
        for name in dragged.chain(settings) {
            if self.declared_parameter(patch, name)?.kind
                != self.declared_parameter(add, name)?.kind
            {
                return Err(Error::validation(format!(
                    "brush-mask parameter {name} of edit {} is not declared as action {action} \
                     declares it",
                    edit.action
                )));
            }
        }
        Ok(())
    }

    /// A module action or query may name a correction only when one of the module's effects
    /// declares the operation list that identity addresses ([`EffectDescriptor::operations`]): the
    /// module resolves it against that list, so without one there is nothing it could name.
    fn check_operation_identities(&self) -> Result<(), Error> {
        if let Some(action) = self.actions.iter().find(|action| action.accepts_candidate)
            && !self.effects.iter().any(|effect| effect.artifacts)
        {
            return Err(Error::validation(format!(
                "action {} accepts a candidate, but no effect of module {} declares artifacts",
                action.id, self.id
            )));
        }
        for (kind, declared) in self
            .actions
            .iter()
            .map(|action| ("action", action))
            .chain(self.queries.iter().map(|query| ("query", query)))
        {
            for parameter in &declared.parameters {
                let Some(identity) = parameter.kind.module_identity() else {
                    continue;
                };
                if !self.effects.iter().any(|effect| {
                    effect
                        .operations
                        .is_some_and(|operations| operations.identity == identity)
                }) {
                    return Err(Error::validation(format!(
                        "parameter {} of {kind} {} names {}, but no effect of module {} declares \
                         an operation list of that identity",
                        parameter.name,
                        declared.id,
                        identity.with_article(),
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// A brush's path parameter is a declared `points` path, bounded by the host's per-stroke limit
    /// ([`check_declaration`] has already held its bounds to that limit).
    fn canvas_points(&self, action: &ActionDescriptor, name: &str) -> Result<(), Error> {
        let parameter = self.declared_parameter(action, name)?;
        if matches!(parameter.kind, ParameterKind::Points { .. }) {
            Ok(())
        } else {
            Err(Error::validation(format!(
                "canvas parameter {name} of action {} is not a points path",
                action.id
            )))
        }
    }

    /// A canvas mode needs a name for the mode strip, its optional shortcut is exactly one
    /// uppercase ASCII letter so a keymap can hold it without parsing, and its optional icon is a
    /// name from the vocabulary an action control's `icon` uses.
    fn check_canvas_mode(
        &self,
        title: &str,
        shortcut: Option<&str>,
        icon: Option<&str>,
    ) -> Result<(), Error> {
        if title.trim().is_empty() {
            return Err(Error::validation(format!(
                "module {} declares a canvas interaction without a title",
                self.id
            )));
        }
        match shortcut {
            Some(letter)
                if letter.len() != 1 || !letter.starts_with(|c: char| c.is_ascii_uppercase()) =>
            {
                return Err(Error::validation(format!(
                    "canvas shortcut {letter} of module {} must be one uppercase ASCII letter",
                    self.id
                )));
            }
            _ => {}
        }
        match icon {
            Some(icon) if !valid_name(icon) => Err(Error::validation(format!(
                "canvas mode of module {} has invalid icon name {icon}",
                self.id
            ))),
            _ => Ok(()),
        }
    }

    /// Whether this module declares a pick canvas (`point-pick`, `sample-apply` or `draw-lines`) that none of its
    /// own controls reaches. A pick mode is entered from the panel, so such a module is valid only
    /// when another module's picker variant reaches it, which only the complete registry can say
    /// ([`crate::ModuleRegistry::check_complete`]). Without that a pick would be reachable only by
    /// its letter.
    pub(crate) fn needs_foreign_picker(&self) -> bool {
        matches!(
            self.canvas,
            Some(
                CanvasInteraction::PointPick { .. }
                    | CanvasInteraction::SampleApply { .. }
                    | CanvasInteraction::DrawLines { .. }
            )
        ) && Self::count(&self.controls, &|control| {
            matches!(control, Control::Picker(_))
        }) == 0
    }

    /// A reset is validated exactly like an action control: the action must be declared here and
    /// every preset value must be in its parameter's range.
    pub(crate) fn check_reset(&self, reset: Option<&ResetAction>) -> Result<(), Error> {
        let Some(reset) = reset else {
            return Ok(());
        };
        let declared = self.declared_action(&reset.action)?;
        for (name, value) in &reset.preset {
            check_value(self.declared_parameter(declared, name)?, value)?;
        }
        Ok(())
    }

    fn canvas_number(&self, action: &ActionDescriptor, name: &str) -> Result<(), Error> {
        let parameter = self.declared_parameter(action, name)?;
        if matches!(parameter.kind, ParameterKind::Number { .. }) {
            Ok(())
        } else {
            Err(Error::validation(format!(
                "canvas parameter {name} of action {} is not a number",
                action.id
            )))
        }
    }

    fn declared_action(&self, id: &str) -> Result<&ActionDescriptor, Error> {
        self.action(id).ok_or_else(|| {
            Error::validation(format!(
                "module {} references undeclared action {id}",
                self.id
            ))
        })
    }

    fn declared_query(&self, id: &str) -> Result<&ActionDescriptor, Error> {
        self.query(id).ok_or_else(|| {
            Error::validation(format!(
                "module {} references undeclared query {id}",
                self.id
            ))
        })
    }

    fn declared_parameter<'a>(
        &self,
        action: &'a ActionDescriptor,
        name: &str,
    ) -> Result<&'a ParameterDescriptor, Error> {
        action.parameter(name).ok_or_else(|| {
            Error::validation(format!("action {} has no parameter {name}", action.id))
        })
    }

    /// What one control's variants must be on their own, before the registry is complete: another
    /// module's valid identity, at most one per source kind, and the right replacement — a `reset`
    /// on a group that has a reset of its own, and on a number, action or picker a `control` of the
    /// same kind that carries no variants itself. Whether the named module exists, applies to the
    /// kind and declares what the replacement names is [`crate::ModuleRegistry::check_complete`]'s.
    fn check_variant_shapes(&self, control: &Control) -> Result<(), Error> {
        let variants = control.variants();
        let kind = control.kind_name();
        for (at, variant) in variants.iter().enumerate() {
            let source = variant.source.label();
            if variants[..at]
                .iter()
                .any(|earlier| earlier.source == variant.source)
            {
                return Err(Error::validation(format!(
                    "{kind} control of module {} declares two variants for {source}",
                    self.id
                )));
            }
            if !valid_identity(&variant.module) || variant.module == self.id {
                return Err(Error::validation(format!(
                    "{source} variant of a {kind} control of module {} must name another module, \
                     not {}",
                    self.id, variant.module
                )));
            }
            match (control, &variant.control, &variant.reset) {
                (Control::Group(GroupControl { reset, .. }), None, Some(_)) => {
                    if reset.is_none() {
                        return Err(Error::validation(format!(
                            "group of module {} declares a {source} reset variant but no reset",
                            self.id
                        )));
                    }
                }
                (Control::Group(_), _, _) => {
                    return Err(Error::validation(format!(
                        "{source} variant of a group of module {} needs a reset and no control",
                        self.id
                    )));
                }
                (_, Some(replacement), None) => {
                    if replacement.kind_name() != kind {
                        return Err(Error::validation(format!(
                            "{source} variant of a {kind} control of module {} is a {} control",
                            self.id,
                            replacement.kind_name()
                        )));
                    }
                    if !replacement.variants().is_empty() {
                        return Err(Error::validation(format!(
                            "{source} variant of a {kind} control of module {} declares variants \
                             of its own",
                            self.id
                        )));
                    }
                }
                _ => {
                    return Err(Error::validation(format!(
                        "{source} variant of a {kind} control of module {} needs a control and no \
                         reset",
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_control(&self, control: &Control, depth: usize) -> Result<(), Error> {
        if depth > MAX_CONTROL_DEPTH {
            return Err(Error::validation(format!(
                "module {} nests controls deeper than {MAX_CONTROL_DEPTH} levels",
                self.id
            )));
        }
        self.check_variant_shapes(control)?;
        match control {
            Control::Group(GroupControl {
                id,
                label,
                controls,
                reset,
                layout,
                swatch,
                ..
            }) => {
                if let Some(swatch) = swatch {
                    let action = self.declared_action(&swatch.action)?;
                    for name in [&swatch.hue, &swatch.chroma, &swatch.lightness] {
                        let declared = self.declared_parameter(action, name)?;
                        if !matches!(declared.kind, ParameterKind::Number { .. }) {
                            return Err(Error::validation(format!(
                                "group {label} of module {} shows {name}, which is not a number, \
                                 in its swatch",
                                self.id
                            )));
                        }
                    }
                }
                if label.trim().is_empty() {
                    return Err(Error::validation(format!(
                        "module {} has an unlabelled group",
                        self.id
                    )));
                }
                if let Some(id) = id
                    && !valid_name(id)
                {
                    return Err(Error::validation(format!(
                        "group {label} of module {} has invalid id {id}",
                        self.id
                    )));
                }
                self.check_reset(reset.as_ref())?;
                let owner = format!("group {label}");
                if *layout == ModuleLayout::Tabs {
                    // A session selects the row's tab by the group's id.
                    if id.is_none() {
                        return Err(Error::validation(format!(
                            "group {label} of module {} declares layout: tabs but no id to \
                             select its tabs by",
                            self.id
                        )));
                    }
                    self.check_tabs(controls, &owner)?;
                } else {
                    self.check_no_views(controls, &owner)?;
                }
                for child in controls {
                    self.check_control(child, depth + 1)?;
                }
            }
            // A view is a tab of the row that holds it, which `check_tabs` checks; it lays its own
            // controls out stacked.
            Control::View(ViewControl {
                id,
                label,
                controls,
            }) => {
                if label.trim().is_empty() || !valid_name(id) {
                    return Err(Error::validation(format!(
                        "view {id} of module {} needs a label and a valid id",
                        self.id
                    )));
                }
                self.check_no_views(controls, &format!("view {label}"))?;
                for child in controls {
                    self.check_control(child, depth + 1)?;
                }
            }
            Control::Number(NumberControl {
                action,
                parameter,
                rail,
                reset,
                enabled_when,
                ..
            }) => {
                self.check_reset(reset.as_ref())?;
                let declared_action = self.declared_action(action)?;
                let declared = self.declared_parameter(declared_action, parameter)?;
                // A condition names another parameter of the same action: an enum and only its
                // options, a boolean and `true` or `false`, or a string or an artifact and no values,
                // which holds while it is not empty.
                if let Some(condition) = enabled_when {
                    let other = (condition.parameter != *parameter)
                        .then(|| declared_action.parameter(&condition.parameter))
                        .flatten();
                    let values = &condition.values;
                    if !other.is_some_and(|other| match &other.kind {
                        ParameterKind::Enum { options } => {
                            !values.is_empty() && values.iter().all(|value| options.contains(value))
                        }
                        ParameterKind::Boolean => {
                            matches!(values.as_slice(), [value] if value == "true" || value == "false")
                        }
                        ParameterKind::String { .. } | ParameterKind::Artifact => values.is_empty(),
                        _ => false,
                    }) {
                        return Err(Error::validation(format!(
                            "number control for {parameter} of action {action} is enabled by {} \
                             {:?}, which is not another parameter of the action and the values that enable it",
                            condition.parameter, condition.values
                        )));
                    }
                }
                if !matches!(
                    declared.kind,
                    ParameterKind::Integer { .. } | ParameterKind::Number { .. }
                ) {
                    return Err(Error::validation(format!(
                        "number control for {parameter} of action {action} is not an integer or a number"
                    )));
                }
                if rail.is_some() && !matches!(declared.kind, ParameterKind::Number { .. }) {
                    return Err(Error::validation(format!(
                        "number control for {parameter} of action {action} declares a rail hint on a non-number parameter"
                    )));
                }
                if let Some(RailDecoration::Gradient { stops }) = rail
                    && !(2..=8).contains(&stops.len())
                {
                    return Err(Error::validation(format!(
                        "number control for {parameter} of action {action} needs 2..=8 gradient stops"
                    )));
                }
            }
            Control::Toggle(ToggleControl {
                action, parameter, ..
            }) => {
                let declared = self.declared_parameter(self.declared_action(action)?, parameter)?;
                if !matches!(declared.kind, ParameterKind::Boolean) {
                    return Err(Error::validation(format!(
                        "toggle control for {parameter} of action {action} is not a boolean"
                    )));
                }
            }
            Control::Choice(ChoiceControl {
                action,
                parameter,
                labels,
                ..
            }) => {
                let declared = self.declared_parameter(self.declared_action(action)?, parameter)?;
                let ParameterKind::Enum { options } = &declared.kind else {
                    return Err(Error::validation(format!(
                        "choice control for {parameter} of action {action} is not an enum"
                    )));
                };
                if !labels.is_empty()
                    && (labels.len() != options.len()
                        || labels.iter().any(|label| label.trim().is_empty()))
                {
                    return Err(Error::validation(format!(
                        "choice control for {parameter} of action {action} labels {} of its {} options",
                        labels.len(),
                        options.len()
                    )));
                }
            }
            Control::Color(ColorControl {
                action, parameter, ..
            }) => {
                let declared = self.declared_action(action)?;
                let declared = self.declared_parameter(declared, parameter)?;
                if !matches!(declared.kind, ParameterKind::Color) {
                    return Err(Error::validation(format!(
                        "color control for {parameter} of action {action} is not a color"
                    )));
                }
            }
            Control::Curve(CurveControl {
                action,
                channels,
                sample_query,
                regions,
                ..
            }) => {
                self.declared_action(action)?;
                let query = self.declared_query(sample_query)?;
                if channels.is_empty() || channels.len() > 8 {
                    return Err(Error::validation(format!(
                        "curve control of action {action} needs 1..=8 channels"
                    )));
                }
                let mut seen = HashSet::with_capacity(channels.len());
                for channel in channels {
                    let parameter = &channel.parameter;
                    let declared =
                        self.declared_parameter(self.declared_action(action)?, parameter)?;
                    if !matches!(declared.kind, ParameterKind::Curve { .. }) {
                        return Err(Error::validation(format!(
                            "curve control for {parameter} of action {action} is not a curve"
                        )));
                    }
                    let query_parameter = self.declared_parameter(query, parameter)?;
                    if query_parameter.kind != declared.kind {
                        return Err(Error::validation(format!(
                            "curve control for {parameter} of action {action} has a mismatched sample query {sample_query}"
                        )));
                    }
                    if query_parameter.required || query_parameter.default.is_some() {
                        return Err(Error::validation(format!(
                            "curve control for {parameter} of action {action} needs an optional sample query field without a default"
                        )));
                    }
                    if channel.label.trim().is_empty() || !seen.insert(parameter) {
                        return Err(Error::validation(format!(
                            "curve control for {parameter} of action {action} needs distinct labelled channels"
                        )));
                    }
                }
                for name in regions.iter().flat_map(|regions| regions.parameters()) {
                    let declared = self.declared_parameter(self.declared_action(action)?, name)?;
                    let asked = self.declared_parameter(query, name)?;
                    if !matches!(declared.kind, ParameterKind::Number { .. })
                        || asked.kind != declared.kind
                        || asked.required
                        || asked.default.is_some()
                    {
                        return Err(Error::validation(format!(
                            "curve control of action {action} has region {name}, which is not a number its sample query {sample_query} may be given"
                        )));
                    }
                }
                if query
                    .parameters
                    .iter()
                    .any(|parameter| parameter.required && !seen.contains(&parameter.name))
                {
                    return Err(Error::validation(format!(
                        "curve control of action {action} has sample query {sample_query} with unrelated required parameters"
                    )));
                }
            }
            Control::Range(RangeControl {
                action,
                low,
                high,
                low_feather,
                high_feather,
                label,
                rail,
            }) => {
                if label.trim().is_empty() {
                    return Err(Error::validation(format!(
                        "range control of action {action} has no label"
                    )));
                }
                let declared = self.declared_action(action)?;
                let names: Vec<&String> = [Some(low), Some(high)]
                    .into_iter()
                    .chain([low_feather.as_ref(), high_feather.as_ref()])
                    .flatten()
                    .collect();
                for (at, name) in names.iter().enumerate() {
                    let parameter = self.declared_parameter(declared, name)?;
                    if !matches!(parameter.kind, ParameterKind::Number { .. }) {
                        return Err(Error::validation(format!(
                            "range control for {name} of action {action} is not a number"
                        )));
                    }
                    if names[..at].contains(name) {
                        return Err(Error::validation(format!(
                            "range control of action {action} binds {name} twice"
                        )));
                    }
                }
                // The two edges are two positions on the one axis the rail spans, so they declare
                // the same range; a shoulder is a width on that axis and declares its own.
                let edge = |name: &str| declared.parameter(name).map(|p| &p.kind);
                if edge(low) != edge(high) {
                    return Err(Error::validation(format!(
                        "range control of action {action} binds {low} and {high}, which declare \
                         different ranges"
                    )));
                }
                if let Some(RailDecoration::Gradient { stops }) = rail
                    && !(2..=8).contains(&stops.len())
                {
                    return Err(Error::validation(format!(
                        "range control of action {action} needs 2..=8 gradient stops"
                    )));
                }
            }
            Control::Wheel(wheel) => self.check_wheel(wheel)?,
            Control::Action(ActionControl {
                action,
                preset,
                icon,
                ..
            }) => {
                let declared = self.declared_action(action)?;
                // A button on a patch sends the fields it names and nothing else, so it names at
                // least one; a group's worth, such as As shot's temperature and tint, is allowed.
                if declared.patch && preset.is_empty() {
                    return Err(Error::validation(format!(
                        "action control for patch action {action} needs at least one preset field"
                    )));
                }
                for (name, value) in preset {
                    check_value(self.declared_parameter(declared, name)?, value)?;
                }
                if let Some(icon) = icon
                    && !valid_name(icon)
                {
                    return Err(Error::validation(format!(
                        "action control {action} has invalid icon name {icon}"
                    )));
                }
            }
            // A picker is the panel's way into this module's own pick mode, so the module must
            // declare one. A crop frame takes the whole canvas and has its own controls; it is not
            // a pick and a picker cannot stand for it.
            Control::Picker(PickerControl { label, .. }) => {
                if label.trim().is_empty() {
                    return Err(Error::validation(format!(
                        "module {} has an unlabelled picker",
                        self.id
                    )));
                }
                match &self.canvas {
                    Some(CanvasInteraction::PointPick { .. })
                    | Some(CanvasInteraction::SampleApply { .. })
                    | Some(CanvasInteraction::DrawLines { .. }) => {}
                    Some(CanvasInteraction::CropFrame { .. })
                    | Some(CanvasInteraction::BrushMask { .. })
                    | Some(CanvasInteraction::AreaPick { .. })
                    | None => {
                        return Err(Error::validation(format!(
                            "module {} declares a picker control without a point-pick, sample-apply or draw-lines canvas",
                            self.id
                        )));
                    }
                }
            }
            Control::Task(TaskControl {
                task,
                label,
                one_step,
                choice,
            }) => {
                if label.trim().is_empty() {
                    return Err(Error::validation(format!(
                        "task control for {task} of module {} has no label",
                        self.id
                    )));
                }
                let Some(declared) = self.task(task) else {
                    return Err(Error::validation(format!(
                        "task control of module {} names undeclared task {task}",
                        self.id
                    )));
                };
                if *one_step && declared.apply.is_none() {
                    return Err(Error::validation(format!(
                        "one-step task control for {task} of module {} has nothing to apply",
                        self.id
                    )));
                }
                if let Some(choice) = choice {
                    let offered = declared
                        .apply
                        .as_ref()
                        .and_then(|apply| self.action(&apply.action))
                        .and_then(|action| {
                            action
                                .parameters
                                .iter()
                                .find(|held| held.name == choice.parameter)
                        })
                        .is_some_and(|held| {
                            matches!(&held.kind, ParameterKind::Enum { options }
                                if options.contains(&choice.option))
                        });
                    if !one_step || !offered || choice.label.trim().is_empty() {
                        return Err(Error::validation(format!(
                            "task control for {task} of module {} offers no option of its apply action",
                            self.id
                        )));
                    }
                }
            }
            Control::Stored(StoredControl {
                action,
                parameter,
                label,
                carries,
                ..
            }) => {
                let action = self.declared_action(action)?;
                let shown = self.declared_parameter(action, parameter)?;
                for name in carries {
                    self.declared_parameter(action, name)?;
                }
                if label.trim().is_empty()
                    || !action.patch
                    || !matches!(shown.kind, ParameterKind::String { .. })
                {
                    return Err(Error::validation(format!(
                        "module {} stored control for {parameter} needs a label and a string \
                         parameter of a field-patch action",
                        self.id
                    )));
                }
            }
            Control::Presets(PresetsControl { action }) => {
                let declared = self.declared_action(action)?;
                self.check_presets_action(declared)?;
            }
            Control::QueryChoice(control) => {
                if control.label.trim().is_empty() {
                    return Err(Error::validation(format!(
                        "module {} has an unlabelled query-choice",
                        self.id
                    )));
                }
                let query = self.declared_query(&control.query)?;
                let action = self.declared_action(&control.action)?;
                if action.patch
                    || !matches!(
                        self.declared_parameter(query, &control.text)?.kind,
                        ParameterKind::String { .. }
                    )
                    || !matches!(
                        self.declared_parameter(query, &control.page)?.kind,
                        ParameterKind::Integer { .. }
                    )
                    || !matches!(
                        self.declared_parameter(action, &control.key)?.kind,
                        ParameterKind::String { .. }
                    )
                {
                    return Err(Error::validation(format!(
                        "module {} query-choice needs string text/key, integer page and a non-patch action",
                        self.id
                    )));
                }
                let mut shared = HashSet::new();
                for name in &control.shared {
                    if !shared.insert(name)
                        || name == &control.text
                        || name == &control.page
                        || name == &control.key
                        || self.declared_parameter(query, name)?.kind
                            != self.declared_parameter(action, name)?.kind
                    {
                        return Err(Error::validation(format!(
                            "module {} query-choice shared parameter {name} is duplicated, reserved or has mismatched kinds",
                            self.id
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// The control tree's own rules: every control against the declarations it binds, every tab
    /// row's shape, every view's place, the groups' ids and the copies of each wheel. A field-patch
    /// spec runs these when it is built, before the module is registered.
    pub(crate) fn validate_controls(&self) -> Result<(), Error> {
        for control in &self.controls {
            self.check_control(control, 1)?;
        }
        if self.layout == ModuleLayout::Tabs {
            self.check_tabs(&self.controls, "the top level")?;
        } else {
            self.check_no_views(&self.controls, "the top level")?;
        }
        let mut groups = HashSet::new();
        let mut wheels: Vec<&WheelControl> = Vec::new();
        self.check_ids_and_wheels(&self.controls, &mut groups, &mut wheels)
    }

    /// A tab row's controls: at least two, every one a group or a view with an id distinct in the
    /// row, since a session selects a tab by its id ([`ModuleDescriptor::views_at`]). `owner`
    /// names where the row is.
    fn check_tabs(&self, controls: &[Control], owner: &str) -> Result<(), Error> {
        let mut ids = HashSet::with_capacity(controls.len());
        let distinct = controls
            .iter()
            .all(|control| control.tab_id().is_some_and(|id| ids.insert(id)));
        if controls.len() < 2 || !distinct {
            return Err(Error::validation(format!(
                "{owner} of module {} declares layout: tabs but needs at least two groups or \
                 views, each with an id distinct in the row",
                self.id
            )));
        }
        Ok(())
    }

    /// A view is one tab of a tab row, so a stacked list of controls holds none.
    fn check_no_views(&self, controls: &[Control], owner: &str) -> Result<(), Error> {
        match controls.iter().find_map(|control| match control {
            Control::View(view) => Some(&view.label),
            _ => None,
        }) {
            Some(label) => Err(Error::validation(format!(
                "view {label} of module {} is not a tab: {owner} does not declare layout: tabs",
                self.id
            ))),
            None => Ok(()),
        }
    }

    /// Every declared group id is unique in the module, so a session's view selection names
    /// exactly one tab row ([`ModuleDescriptor::group`]); and every copy of a wheel — each wheel
    /// that binds the same hue of the same action — is the same wheel in its own style
    /// ([`WheelControl::same_wheel`]), so its label and its reset are one.
    /// `O(controls + wheels²)`, and a module draws a handful of wheels.
    fn check_ids_and_wheels<'a>(
        &self,
        controls: &'a [Control],
        groups: &mut HashSet<&'a str>,
        wheels: &mut Vec<&'a WheelControl>,
    ) -> Result<(), Error> {
        for control in controls {
            match control {
                Control::Group(GroupControl { id: Some(id), .. }) if !groups.insert(id) => {
                    return Err(Error::validation(format!(
                        "module {} declares two groups with id {id}",
                        self.id
                    )));
                }
                Control::Wheel(wheel) => {
                    if let Some(first) = wheels
                        .iter()
                        .find(|seen| seen.action == wheel.action && seen.hue == wheel.hue)
                    {
                        if !first.same_wheel(wheel) {
                            return Err(Error::validation(format!(
                                "wheels {} and {} of module {} bind hue {} of action {} but \
                                 differ in more than their style",
                                first.label, wheel.label, self.id, wheel.hue, wheel.action
                            )));
                        }
                    } else {
                        wheels.push(wheel);
                    }
                }
                _ => {}
            }
            self.check_ids_and_wheels(control.children(), groups, wheels)?;
        }
        Ok(())
    }

    /// A wheel binds number parameters of one field-patch action: a hue of exactly `0..=360`
    /// degrees, a saturation whose centre is 0, and optionally a luminance rail, all distinct.
    fn check_wheel(&self, wheel: &WheelControl) -> Result<(), Error> {
        let WheelControl {
            action,
            hue,
            saturation,
            label,
            ..
        } = wheel;
        if label.trim().is_empty() {
            return Err(Error::validation(format!(
                "wheel control of action {action} has no label"
            )));
        }
        let declared = self.declared_action(action)?;
        if !declared.patch {
            return Err(Error::validation(format!(
                "wheel control of action {action} needs a field-patch action, since one gesture \
                 patches its hue and saturation together"
            )));
        }
        let names: Vec<&str> = wheel.parameters().collect();
        for (at, name) in names.iter().enumerate() {
            let parameter = self.declared_parameter(declared, name)?;
            if !matches!(parameter.kind, ParameterKind::Number { .. }) {
                return Err(Error::validation(format!(
                    "wheel control for {name} of action {action} is not a number"
                )));
            }
            // The wheel's reset is its fields back to their defaults ([`Self::wheel_reset`]).
            if parameter.default.is_none() {
                return Err(Error::validation(format!(
                    "wheel control for {name} of action {action} declares no default for its \
                     reset to return to"
                )));
            }
            if names[..at].contains(name) {
                return Err(Error::validation(format!(
                    "wheel control of action {action} binds {name} twice"
                )));
            }
        }
        let range = |name: &str| match declared.parameter(name).map(|p| &p.kind) {
            Some(ParameterKind::Number { min, max }) => (*min, *max),
            _ => (f64::NAN, f64::NAN),
        };
        let (min, max) = range(hue);
        if min != 0.0 || max != 360.0 {
            return Err(Error::validation(format!(
                "wheel hue {hue} of action {action} declares {min}..={max}, not the 0..=360 \
                 degrees a wheel's angle spans"
            )));
        }
        let (min, max) = range(saturation);
        if min != 0.0 || max <= 0.0 {
            return Err(Error::validation(format!(
                "wheel saturation {saturation} of action {action} declares {min}..={max}; a \
                 wheel's radius runs from 0 at its centre to a positive rim"
            )));
        }
        Ok(())
    }

    /// A presets control submits its action with a preset's settings set and its origin, and optionally an Amount, so the action declares those parameters with the kinds that carry
    /// them. A field patch makes every parameter optional, so it cannot require them.
    fn check_presets_action(&self, action: &ActionDescriptor) -> Result<(), Error> {
        let id = &action.id;
        if action.patch {
            return Err(Error::validation(format!(
                "presets control action {id} is a field patch, so it cannot require its settings and origin"
            )));
        }
        let required = |name: &str, kind: &str, matches: fn(&ParameterKind) -> bool| {
            let parameter = self.declared_parameter(action, name)?;
            // A paste of nothing but its source's crop sends no settings, so they may be optional.
            let optional = name == PRESET_SETTINGS;
            if !matches(&parameter.kind)
                || !(parameter.required || optional)
                || parameter.default.is_some()
            {
                return Err(Error::validation(format!(
                    "presets control action {id} needs a {}{kind} parameter {name}",
                    if optional { "" } else { "required " }
                )));
            }
            Ok(())
        };
        required(PRESET_SETTINGS, "settings", |kind| {
            matches!(kind, ParameterKind::Settings)
        })?;
        required(SETTINGS_ORIGIN, "settings-origin", |kind| {
            matches!(kind, ParameterKind::SettingsOrigin)
        })?;
        if let Some(extra) = action.parameters.iter().find(|parameter| {
            ![PRESET_SETTINGS, SETTINGS_ORIGIN, "amount"].contains(&&*parameter.name)
        }) {
            return Err(Error::validation(format!(
                "presets control action {id} declares parameter {} beyond {PRESET_SETTINGS} and {SETTINGS_ORIGIN}",
                extra.name
            )));
        }
        if let Some(amount) = action.parameter("amount")
            && (amount.required
                || !matches!(
                    amount.kind,
                    ParameterKind::Number {
                        min: 0.0,
                        max: 200.0
                    }
                )
                || amount.default != Some(serde_json::json!(100.0)))
        {
            return Err(Error::validation(format!(
                "presets control action {id} amount must be optional, 0..=200 with default 100"
            )));
        }
        Ok(())
    }

    /// How many controls of one kind this module declares, at any depth.
    /// The most pickers a client shows at once: a row of tabs shows one of its groups.
    fn pickers_shown(controls: &[Control], layout: ModuleLayout) -> usize {
        let shown = controls.iter().map(|control| match control {
            Control::Picker(_) => 1,
            Control::Group(group) => Self::pickers_shown(control.children(), group.layout),
            control => Self::pickers_shown(control.children(), ModuleLayout::Stacked),
        });
        if layout == ModuleLayout::Tabs {
            shown.max().unwrap_or(0)
        } else {
            shown.sum()
        }
    }

    fn count(controls: &[Control], kind: &dyn Fn(&Control) -> bool) -> usize {
        controls
            .iter()
            .map(|control| match control {
                Control::Group(_) | Control::View(_) => Self::count(control.children(), kind),
                control => usize::from(kind(control)),
            })
            .sum()
    }
}

impl ModuleDescriptor {
    /// Verify a module's query-choice answer at the host boundary, before any client sees it: the
    /// rows, and the optional status vocabulary a client draws without knowing the module
    /// (`summary`, `visible_shared`, `search`, the `current` and `suggestion` cards, a `notice` and
    /// a `report` link). A row's or the suggestion's `parameters` may name only the bound action's
    /// own declared parameters other than its key, each with a value valid for its declaration.
    pub(crate) fn validate_query_choice_answer(
        &self,
        query: &str,
        answer: &serde_json::Value,
    ) -> Result<(), Error> {
        use serde_json::Value;
        fn bound<'c>(controls: &'c [Control], query: &str) -> Option<&'c QueryChoiceControl> {
            controls.iter().find_map(|control| match control {
                Control::QueryChoice(control) if control.query == query => Some(control),
                control => bound(control.children(), query),
            })
        }
        let Some(control) = bound(&self.controls, query) else {
            return Ok(());
        };
        let invalid = |what: &str| {
            Error::internal(format!(
                "module {} query-choice query {query} returned invalid {what}",
                self.id
            ))
        };
        let optional_text = |value: Option<&Value>| value.is_none_or(Value::is_string);
        let required_text = |value: Option<&Value>, limit: usize| {
            value
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty() && text.chars().count() <= limit)
        };
        let reasons = |value: Option<&Value>| {
            value.is_none_or(|value| {
                value
                    .as_array()
                    .is_some_and(|values| values.iter().all(Value::is_string))
            })
        };
        let action = self.action(&control.action);
        let parameters = |value: Option<&Value>| {
            value.is_none_or(|value| {
                value.as_object().is_some_and(|named| {
                    named.iter().all(|(name, value)| {
                        *name != control.key
                            && action
                                .and_then(|action| action.parameter(name))
                                .is_some_and(|parameter| check_value(parameter, value).is_ok())
                    })
                })
            })
        };
        let choice = |value: &Value, eligible_required: bool| {
            value.is_object()
                && value.get("key").and_then(Value::as_str).is_some()
                && value.get("title").and_then(Value::as_str).is_some()
                && (if eligible_required {
                    value.get("eligible").is_some_and(Value::is_boolean)
                } else {
                    value.get("eligible").is_none_or(Value::is_boolean)
                })
                && ["subtitle", "note", "label"]
                    .into_iter()
                    .all(|field| optional_text(value.get(field)))
                && reasons(value.get("reasons"))
                && parameters(value.get("parameters"))
        };
        let rows = answer
            .get("rows")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("rows"))?;
        if rows.len() > 100 || !rows.iter().all(|row| choice(row, true)) {
            return Err(invalid("rows"));
        }
        let Some(status) = answer.get("status") else {
            return Ok(());
        };
        let status = status.as_object().ok_or_else(|| invalid("status"))?;
        let shared = status.get("visible_shared").is_none_or(|names| {
            names.as_array().is_some_and(|names| {
                names.iter().all(|name| {
                    name.as_str()
                        .is_some_and(|name| control.shared.iter().any(|shared| shared == name))
                })
            })
        });
        let notice = status.get("notice").is_none_or(|notice| {
            notice
                .get("level")
                .and_then(Value::as_str)
                .is_some_and(|level| matches!(level, "info" | "warning"))
                && required_text(notice.get("text"), 512)
        });
        // A page the client opens in the default browser: https, one token, bounded.
        let report = status.get("report").is_none_or(|report| {
            required_text(report.get("label"), 64)
                && report
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| {
                        url.starts_with("https://")
                            && url.len() <= 8192
                            && url.bytes().all(|byte| byte.is_ascii_graphic())
                    })
        });
        if !optional_text(status.get("summary"))
            || !shared
            || !status.get("search").is_none_or(Value::is_boolean)
            || !status.get("current").is_none_or(|card| choice(card, false))
            || !status
                .get("suggestion")
                .is_none_or(|card| choice(card, true))
            || !notice
            || !report
        {
            return Err(invalid("status"));
        }
        Ok(())
    }
}

/// One declared action or query: a valid, unique identity, a title, and parameters whose names,
/// ranges, hints and defaults a caller can be validated against. Actions and queries are checked by
/// the same rules because a client calls them the same way; only the method prefix differs.
fn check_declared<'a>(
    declarer: Declarer,
    declared: &'a ActionDescriptor,
    kind: &str,
    seen: &mut HashSet<&'a str>,
) -> Result<(), Error> {
    let valid = match declarer {
        Declarer::Module => valid_name(&declared.id),
        Declarer::Host => valid_host_method(&declared.id),
    };
    if !valid {
        return Err(Error::validation(format!(
            "invalid {kind} identity {}",
            declared.id
        )));
    }
    if !seen.insert(declared.id.as_str()) {
        return Err(Error::validation(format!(
            "duplicate {kind} {}",
            declared.id
        )));
    }
    if declared.title.trim().is_empty() {
        return Err(Error::validation(format!(
            "{kind} {} has no title",
            declared.id
        )));
    }
    let accepting = declared.accepts_candidate && kind == "action";
    declared_parameters(
        declarer,
        kind,
        &declared.id,
        &declared.parameters,
        accepting,
    )?;
    if declared.accepts_candidate {
        check_accepting(declarer, kind, declared)?;
    }
    // A correction is one photograph's: its identity, and the geometry and sources an action on it
    // carries, mean nothing on another photograph, so no preset may capture or apply an action
    // that names one (`docs/design/corrections.md`).
    if declarer == Declarer::Module
        && kind == "action"
        && declared.preset
        && let Some(parameter) = declared
            .parameters
            .iter()
            .find(|parameter| parameter.kind.module_identity().is_some())
    {
        return Err(Error::validation(format!(
            "{kind} {} names a correction through parameter {} and must declare preset: false",
            declared.id, parameter.name
        )));
    }
    Ok(())
}

/// An action's shortcut holds `Command`, so it never takes a letter a canvas mode or a text field
/// answers; runs the action with no parameters, so the action needs none; and is not a chord the
/// host keeps for its own commands ([`super::chord::HOST_CHORDS`]).
fn check_shortcut(action: &ActionDescriptor, chord: Chord) -> Result<(), Error> {
    if !chord.command {
        return Err(Error::validation(format!(
            "shortcut {chord} of action {} must hold Command",
            action.id
        )));
    }
    if let Some(parameter) = action
        .parameters
        .iter()
        .find(|parameter| parameter.required)
    {
        return Err(Error::validation(format!(
            "action {} declares shortcut {chord} but requires parameter {}, which a chord cannot \
             supply",
            action.id, parameter.name
        )));
    }
    if let Some(command) = host_chord(chord) {
        return Err(Error::validation(format!(
            "shortcut {chord} of action {} is the host's {command}",
            action.id
        )));
    }
    Ok(())
}

/// Who declares a descriptor, which decides the three things only the host may declare
/// ([`ModuleDescriptor::validate_host`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Declarer {
    Module,
    Host,
}

/// A host action or query identity: the method a client calls, one lowercase family word, a dot and
/// a hyphenated name, e.g. `mask.create-linear`.
fn valid_host_method(value: &str) -> bool {
    value
        .split_once('.')
        .is_some_and(|(family, name)| valid_segments(family, '.', true) && valid_name(name))
}

/// The first control, at any depth, that declares variants.
fn with_variants(controls: &[Control]) -> Option<&Control> {
    controls.iter().find_map(|control| {
        if !control.variants().is_empty() {
            return Some(control);
        }
        with_variants(control.children())
    })
}

/// The parameters one action, query or task declares: valid, unique names, sound kinds, hints and
/// defaults, so every caller can be validated against them the same way.
pub(crate) fn check_parameter_declarations(
    kind: &str,
    id: &str,
    declared: &[ParameterDescriptor],
) -> Result<(), Error> {
    declared_parameters(Declarer::Module, kind, id, declared, false)
}

/// The names a candidate-accepting action addresses its candidate by.
pub(crate) const ACCEPT_JOB: &str = "job_id";
pub(crate) const ACCEPT_CANDIDATE: &str = "candidate";

/// A candidate-accepting action ([`ActionDescriptor::accepts_candidate`]): a module's action, not a
/// preset's, requiring `job_id` (a job) and `candidate` (`0..=3`). That the module declares an
/// artifact effect is checked with the whole descriptor.
fn check_accepting(
    declarer: Declarer,
    kind: &str,
    declared: &ActionDescriptor,
) -> Result<(), Error> {
    let refuse = |why: &str| {
        Err(Error::validation(format!(
            "{kind} {} accepts a candidate, so it {why}",
            declared.id
        )))
    };
    if declarer != Declarer::Module || kind != "action" {
        return refuse("must be a module's action");
    }
    if declared.preset || declared.patch {
        return refuse("must declare preset: false and not be a field patch");
    }
    let job = declared.parameter(ACCEPT_JOB).is_some_and(|parameter| {
        parameter.required
            && parameter.kind
                == ParameterKind::Identity {
                    of: IdentityKind::Job,
                }
    });
    let candidate = declared
        .parameter(ACCEPT_CANDIDATE)
        .is_some_and(|parameter| {
            parameter.required
                && matches!(parameter.kind, ParameterKind::Integer { min: 0, max: 3 })
        });
    if !job || !candidate {
        return refuse("must require job_id, a job, and candidate, an integer within 0..=3");
    }
    Ok(())
}

fn declared_parameters(
    declarer: Declarer,
    kind: &str,
    id: &str,
    declared: &[ParameterDescriptor],
    accepting: bool,
) -> Result<(), Error> {
    let host = declarer == Declarer::Host;
    let mut parameters = HashSet::with_capacity(declared.len());
    for parameter in declared {
        // A candidate-accepting action names its job as every host job method does.
        let valid = valid_name(&parameter.name)
            || (host && valid_segments(&parameter.name, '_', false))
            || (accepting && parameter.name == ACCEPT_JOB);
        if !valid {
            return Err(Error::validation(format!(
                "invalid parameter name {} of {kind} {id}",
                parameter.name
            )));
        }
        if !parameters.insert(parameter.name.as_str()) {
            return Err(Error::validation(format!(
                "duplicate parameter {} of {kind} {id}",
                parameter.name
            )));
        }
        if parameter.kind.setting_only() {
            return Err(Error::validation(format!(
                "parameter {} of {kind} {id} declares kind {}, which only a module setting declares",
                parameter.name,
                parameter.kind.name()
            )));
        }
        if parameter.kind.task_only() && kind != "task" {
            return Err(Error::validation(format!(
                "parameter {} of {kind} {id} declares kind {}, which only a task declares",
                parameter.name,
                parameter.kind.name()
            )));
        }
        // An identity names one of the host's own objects, which only the host's commands address;
        // a module edits through the host's `mask` target and never names a mask itself. The one
        // exception is the identity of a correction in the module's own ordered list, which its
        // actions and queries name — never a task's or a setting's; that the module declares the
        // list is checked where the whole descriptor is known (`check_operation_identities`).
        let admitted = (parameter.kind.module_identity().is_some()
            && matches!(kind, "action" | "query"))
            || (accepting
                && parameter.name == ACCEPT_JOB
                && parameter.kind
                    == ParameterKind::Identity {
                        of: IdentityKind::Job,
                    });
        if !host && parameter.kind.host_only() && !admitted {
            return Err(Error::validation(format!(
                "parameter {} of {kind} {id} declares kind {}, which only a host command declares",
                parameter.name,
                parameter.kind.name()
            )));
        }
        check_declaration(parameter)?;
    }
    Ok(())
}

/// One declared parameter's kind, hints and default, wherever it is declared: an action, a query, a
/// task or a module setting.
pub(crate) fn check_declaration(parameter: &ParameterDescriptor) -> Result<(), Error> {
    match &parameter.kind {
        ParameterKind::Integer { min, max } if min > max => {
            return Err(Error::validation(format!(
                "parameter {} declares an empty range {min}..={max}",
                parameter.name
            )));
        }
        ParameterKind::Number { min, max } if !min.is_finite() || !max.is_finite() || min > max => {
            return Err(Error::validation(format!(
                "parameter {} declares an empty range {min}..={max}",
                parameter.name
            )));
        }
        ParameterKind::Enum { options } => {
            if options.is_empty() {
                return Err(Error::validation(format!(
                    "parameter {} declares no options",
                    parameter.name
                )));
            }
            let mut seen = HashSet::with_capacity(options.len());
            if let Some(option) = options
                .iter()
                .find(|option| option.is_empty() || !seen.insert(option.as_str()))
            {
                return Err(Error::validation(format!(
                    "parameter {} declares an empty or duplicate option {option:?}",
                    parameter.name
                )));
            }
        }
        ParameterKind::String { max_length }
            if *max_length == 0 || *max_length > MAX_STRING_LENGTH =>
        {
            return Err(Error::validation(format!(
                "parameter {} declares a max_length {max_length} outside 1..={MAX_STRING_LENGTH}",
                parameter.name
            )));
        }
        ParameterKind::Text { max_bytes: 0 } => {
            return Err(Error::validation(format!(
                "parameter {} declares a max_bytes of 0",
                parameter.name
            )));
        }
        ParameterKind::Points {
            points_min,
            points_max,
        } if *points_min < 1
            || *points_max > crate::path::POSTED_POINTS_PER_STROKE
            || points_min > points_max =>
        {
            return Err(Error::validation(format!(
                "parameter {} declares invalid path point bounds; 1..={} is the limit",
                parameter.name,
                crate::path::POSTED_POINTS_PER_STROKE
            )));
        }
        ParameterKind::Artifacts {
            artifacts_min,
            artifacts_max,
        } if *artifacts_min < 1
            || *artifacts_max > MAX_ARTIFACTS_PARAMETER
            || artifacts_min > artifacts_max =>
        {
            return Err(Error::validation(format!(
                "parameter {} declares invalid artifact bounds; 1..={MAX_ARTIFACTS_PARAMETER} is the limit",
                parameter.name
            )));
        }
        ParameterKind::Curve {
            points_min,
            points_max,
            fixed_x,
            ..
        } => {
            if *points_min < 2 || *points_max > 32 || points_min > points_max {
                return Err(Error::validation(format!(
                    "parameter {} declares invalid curve point bounds",
                    parameter.name
                )));
            }
            if let Some(xs) = fixed_x
                && (xs.len() < *points_min
                    || xs.len() > *points_max
                    || xs
                        .iter()
                        .any(|x| !x.is_finite() || !(0.0..=1.0).contains(x))
                    || xs.windows(2).any(|pair| pair[0] >= pair[1]))
            {
                return Err(Error::validation(format!(
                    "parameter {} declares invalid fixed_x curve points",
                    parameter.name
                )));
            }
        }
        ParameterKind::Secret { max_length }
            if *max_length == 0 || *max_length > MAX_SECRET_LENGTH =>
        {
            return Err(Error::validation(format!(
                "parameter {} declares a max_length {max_length} outside 1..={MAX_SECRET_LENGTH}",
                parameter.name
            )));
        }
        ParameterKind::Endpoint { classes } => {
            if classes.is_empty() {
                return Err(Error::validation(format!(
                    "endpoint parameter {} declares no class",
                    parameter.name
                )));
            }
            let mut seen = HashSet::with_capacity(classes.len());
            if !classes.iter().all(|class| seen.insert(class)) {
                return Err(Error::validation(format!(
                    "endpoint parameter {} declares a class twice",
                    parameter.name
                )));
            }
        }
        _ => {}
    }
    check_hints(parameter)?;
    let Some(default) = &parameter.default else {
        return Ok(());
    };
    match parameter.kind {
        // A secret is never plain data, and a destination is a person's choice, never a
        // module's.
        ParameterKind::Secret { .. } => Err(Error::validation(format!(
            "secret parameter {} declares a default; a secret never has one",
            parameter.name
        ))),
        ParameterKind::Endpoint { .. } => Err(Error::validation(format!(
            "endpoint parameter {} declares a default; a destination is the person's choice",
            parameter.name
        ))),
        _ => check_value(parameter, default),
    }
}

/// The largest number of decimals a client is asked to display. Beyond this a slider's text is
/// noise rather than information, so a descriptor declaring more is rejected at registration.
const MAX_PRECISION: u8 = 6;

/// Steps and precision describe numeric and curve controls. They remain client hints: requests
/// are validated against the hard kind and are never rounded to a hint.
fn check_hints(parameter: &ParameterDescriptor) -> Result<(), Error> {
    let name = &parameter.name;
    if !matches!(
        parameter.kind,
        ParameterKind::Integer { .. } | ParameterKind::Number { .. } | ParameterKind::Curve { .. }
    ) && (parameter.step.is_some() || parameter.precision.is_some())
    {
        return Err(Error::validation(format!(
            "parameter {name} declares a step or precision but is not numeric or a curve"
        )));
    }
    let bounds = match parameter.kind {
        ParameterKind::Integer { min, max } => Some((min as f64, max as f64)),
        ParameterKind::Number { min, max } => Some((min, max)),
        _ => None,
    };
    if bounds.is_none()
        && [parameter.soft_min, parameter.soft_max, parameter.zero]
            .iter()
            .any(Option::is_some)
    {
        return Err(Error::validation(format!(
            "parameter {name} declares numeric hints but is not a number"
        )));
    }
    if bounds.is_none()
        && !matches!(parameter.kind, ParameterKind::Curve { .. })
        && parameter.fine_step.is_some()
    {
        return Err(Error::validation(format!(
            "parameter {name} declares a fine step but is not numeric or a curve"
        )));
    }
    if let Some((min, max)) = bounds {
        let soft_min = parameter.soft_min.unwrap_or(min);
        let soft_max = parameter.soft_max.unwrap_or(max);
        if !soft_min.is_finite()
            || !soft_max.is_finite()
            || soft_min < min
            || soft_max > max
            || (min < max && soft_min >= soft_max)
        {
            return Err(Error::validation(format!(
                "parameter {name} declares a soft range outside {min}..={max}"
            )));
        }
        if let Some(fine_step) = parameter.fine_step
            && (!fine_step.is_finite() || fine_step <= 0.0)
        {
            return Err(Error::validation(format!(
                "parameter {name} declares a fine step that is not finite and positive"
            )));
        }
        if let Some(zero) = parameter.zero
            && (!zero.is_finite() || zero < min || zero > max)
        {
            return Err(Error::validation(format!(
                "parameter {name} declares a zero outside {min}..={max}"
            )));
        }
    }
    if let Some(fine_step) = parameter.fine_step
        && (!fine_step.is_finite() || fine_step <= 0.0)
    {
        return Err(Error::validation(format!(
            "parameter {name} declares a fine step that is not finite and positive"
        )));
    }
    if let Some(step) = parameter.step
        && (!step.is_finite() || step <= 0.0)
    {
        return Err(Error::validation(format!(
            "parameter {name} declares a step that is not finite and positive"
        )));
    }
    if let Some(precision) = parameter.precision
        && precision > MAX_PRECISION
    {
        return Err(Error::validation(format!(
            "parameter {name} declares a precision above {MAX_PRECISION}"
        )));
    }
    Ok(())
}

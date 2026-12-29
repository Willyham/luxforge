//! The keyboard table, as one pure function. Key codes never reach the update function: an event
//! becomes a semantic message here or nothing at all, so the whole mapping is testable without a
//! window.
use crate::app::Editor;
use crate::app::message::object_pick::ObjectPickMessage;
use crate::app::message::{
    Message,
    crop::CropMessage,
    draft::DraftMessage,
    export::{ExportMessage, SheetMessage},
    history::HistoryMessage,
    mask::BrushEdit,
    mask::KindMenu,
    mask::MaskKey,
    mask::MaskMessage,
    mask::TypingEdit,
    modules::ModulesMessage,
    overlay::OverlayMessage,
    palette::PaletteMessage,
    preset::PresetMessage,
    settings::SettingsMessage,
    sync::SyncMessage,
    theme::ThemeMessage,
    view::ViewMessage,
};
use crate::app::message::{
    develop::DevelopMessage,
    loupe::LoupeMessage,
    select::{SelectMessage, Step},
    select_catalog::CatalogMessage,
    select_merge::MergeMessage,
};
use crate::state::host_commands::HostCommand;
use crate::state::module_layout::Move;
use crate::state::palette::Panel;
use crate::state::select::{SelectPanel, Shown};
use crate::state::select_catalog::CatalogAction;
use crate::state::select_merge::MergeAction;
use iced::{
    Event, Subscription,
    event::Status,
    keyboard::{Event as Keys, Key, key::Named},
};
use luxforge_core::{Chord, MASK_MODE, POINTER_MODE};
use std::time::{Duration, Instant};

pub(crate) const COMPARE_HOLD_DELAY: Duration = Duration::from_millis(200);

/// One physical press. A deadline exists only while deciding between a tap and a hold; the
/// sequence rejects a deadline delivered after release, cancellation or a newer press.
#[derive(Default)]
pub(crate) struct CompareKey {
    sequence: u64,
    down: Option<ComparePress>,
}

struct ComparePress {
    sequence: u64,
    started: Instant,
    holding: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompareRelease {
    Tap,
    Hold,
}

impl CompareKey {
    pub(crate) fn press(&mut self, now: Instant, uncropped: bool) -> bool {
        if self.down.is_some() {
            return false;
        }
        self.sequence = self.sequence.saturating_add(1);
        self.down = Some(ComparePress {
            sequence: self.sequence,
            started: now,
            holding: uncropped,
        });
        true
    }

    pub(crate) fn pending(&self) -> Option<u64> {
        self.down
            .as_ref()
            .filter(|press| !press.holding)
            .map(|press| press.sequence)
    }

    pub(crate) fn is_down(&self) -> bool {
        self.down.is_some()
    }

    pub(crate) fn elapsed(&mut self, sequence: u64) -> bool {
        let Some(press) = self
            .down
            .as_mut()
            .filter(|press| press.sequence == sequence && !press.holding)
        else {
            return false;
        };
        press.holding = true;
        true
    }

    pub(crate) fn release(&mut self, now: Instant) -> Option<CompareRelease> {
        self.down.take().map(|press| {
            if press.holding || now.duration_since(press.started) >= COMPARE_HOLD_DELAY {
                CompareRelease::Hold
            } else {
                CompareRelease::Tap
            }
        })
    }

    pub(crate) fn cancel(&mut self) {
        self.down = None;
    }
}

/// What the mapping depends on: whether a draft is open, whether the palette has the keyboard, and
/// the canvas modes the registry offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyContext {
    /// The usage statistics notice is on screen, so an Escape nothing else takes answers it No
    /// thanks.
    pub(crate) usage_notice: bool,
    /// The Select introduction is open: it is modal, so Return and Escape close it and no other
    /// key reaches the window behind it.
    pub(crate) introduction: bool,
    pub(crate) gallery_open: bool,
    pub(crate) comparing: bool,
    /// A crop draft or a mask shape gesture is open, so Enter applies it and Escape cancels it
    /// through the one draft lifecycle, whichever it is.
    pub(crate) drafting: bool,
    /// The open draft is the crop's, so Space pans the photograph and Option scales a handle about
    /// the centre. No other draft has these keys.
    pub(crate) crop: bool,
    /// A slider gesture's draft is open, so Escape discards it and the arrow key that is stepping
    /// it commits it on key-up.
    pub(crate) slider_drafting: bool,
    /// Mask mode is active, so the brush's own keys are live: the brackets size it, the shifted
    /// brackets feather it, and the erase modifier erases while it is held. They are here rather
    /// than only while a stroke is down, because the brush is sized before it is put down.
    pub(crate) mask_brush: bool,
    /// Space is held for a pan in Mask mode or Corrections, so its release ends it.
    pub(crate) pan_held: bool,
    /// The command palette is open, so Escape closes it rather than reaching a draft.
    pub(crate) palette_open: bool,
    /// The Settings sheet is open: it is modal, so the workspace behind it takes no key but the
    /// ones that close the sheet.
    pub(crate) settings_open: bool,
    /// The sheet is open at Modules, which takes its own keys: the arrows, Space, Cmd+Z while its
    /// Undo toast shows and Escape while a row is dragged.
    pub(crate) settings_modules: Option<ModulesKeys>,
    /// A download's setup sheet is open, with whether it can be allowed: it is modal, so Return
    /// answers its primary action, Escape answers Not now and no other key reaches the workspace.
    pub(crate) setup_sheet: Option<bool>,
    /// The title bar's Export menu is open, so Escape closes it.
    pub(crate) export_menu_open: bool,
    /// The Export sheet is open: it is modal, so Escape closes it without exporting and no other
    /// key reaches the workspace behind it.
    pub(crate) export_sheet_open: bool,
    /// A mask component's help sheet is open: it is modal, so Escape and Return close it and no
    /// other key reaches the workspace behind it, an armed eyedropper's included.
    pub(crate) help_sheet_open: bool,
    /// A module's canvas mode is active, so Escape leaves it. A mode that owns a draft answers
    /// Escape with its own cancel first; a mode without one has nothing to discard.
    pub(crate) mode_active: bool,
    /// Where Escape leaves a pick mode for: Mask for a pick taken on a mask, which returns to the
    /// Masks panel it was entered from, and the pointer otherwise (`None`).
    pub(crate) leave_to: Option<String>,
    /// The declared canvas-mode shortcut letters and the module each one selects: only the letters
    /// each module holds and only of modules the person has on
    /// ([`crate::state::tools::mode_shortcuts`]).
    pub(crate) modes: Vec<(char, String)>,
    /// A section band's menu is open, on this module: Escape closes it and ⌥↑ and ⌥↓ move the band.
    pub(crate) band_menu: Option<String>,
    /// The Masks panel's text field is open, so Escape closes it without sending anything,
    /// whichever widget last saw the key.
    pub(crate) mask_typing: bool,
    /// The preset Amount text field closes on Escape without changing settings.
    pub(crate) preset_typing: bool,
    /// A Corrections band slider's text field is open, so Escape closes it with nothing sent.
    pub(crate) correction_typing: bool,
    /// One of the Masks panel's menus is open, so Escape closes it before anything else hears it.
    pub(crate) mask_menu_open: bool,
    /// The New mask or Add component menu is open, with the letter of each kind it lists: while it
    /// is, a kind's letter starts that kind, ahead of any canvas-mode letter.
    pub(crate) kind_menu: Option<(KindMenu, Vec<(char, String)>)>,
    /// The range picker is armed in Mask mode: Escape cancels a drag in progress or puts the
    /// eyedropper down, and Return puts it down, before either reaches the mode.
    pub(crate) range_picking: bool,
    /// A tool picks objects: Escape drops a press, then pins or the Nothing notice, then leaves
    /// picking; Return uses the chosen pins, or else leaves picking.
    pub(crate) object_picking: bool,
    /// Mask mode is active with no shape gesture open, so the panel's keys act on its selection:
    /// `X` inverts, `⌫` deletes, the arrows move the selection and `⌥` with them reorders.
    pub(crate) mask_keys: bool,
    /// The Select workspace is shown: its own keys act, and none of Develop's.
    pub(crate) select: bool,
    /// One of Select's chip or sort menus is open, so Escape closes it.
    pub(crate) select_menu_open: bool,
    /// The loupe is open over Select's centre, so Escape returns to the grid.
    pub(crate) loupe_open: bool,
    /// The merge preview sheet is open: it is modal, so Escape cancels it and no other key reaches
    /// the grid behind it.
    pub(crate) merge_sheet_open: bool,
    /// Develop N's confirmation is open, so Escape cancels it and Return develops.
    pub(crate) develop_confirm: bool,
    /// Develop holds a filmstrip, so `←` and `→` move through it.
    pub(crate) filmstrip: bool,
    /// What of Copy settings is open over the workspace, which takes the keyboard while it is.
    pub(crate) copy_settings_modal: Option<CopySettingsModal>,
    /// The chords the registered modules declare for their actions, with the action each runs
    /// ([`crate::state::host_commands::action_shortcuts`]).
    pub(crate) actions: Vec<(Chord, String)>,
    /// The Corrections mode is active, by its module: its keys act on the selection and the next
    /// press, and its letter leaves it.
    pub(crate) corrections: Option<String>,
}

/// What the Settings sheet's Modules tab has that its keys act on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModulesKeys {
    /// A row is held by its grip, so Escape lets it go with nothing written.
    pub(crate) dragging: bool,
    /// The Undo toast shows, so Cmd+Z undoes the last change.
    pub(crate) undo: bool,
    /// The review sheet or the uninstall confirmation is open: Escape dismisses it, Return
    /// answers it, and the list takes no key.
    pub(crate) dialog: bool,
}

/// A key the Modules tab takes ([`KeyContext::settings_modules`]): ↑ ↓ select, ⌥↑ ⌥↓ move the
/// selected row one place, ⌥⇧↑ ⌥⇧↓ to its group's ends, Space turns it on or off, Cmd+Z undoes
/// while the toast shows and Escape lets go of a dragged row. Every other key falls through to the
/// sheet's own.
fn modules_key(keyboard: &Keys, status: Status, keys: ModulesKeys) -> Option<Message> {
    use crate::app::message::settings::{ModuleDragEdit, ModulesKey, ModulesMessage};
    use crate::state::module_settings::Move;
    let modules = |message| Some(Message::Settings(SettingsMessage::Modules(message)));
    let Keys::KeyPressed { key, modifiers, .. } = keyboard else {
        return None;
    };
    // The review sheet or the uninstall confirmation is modal over the list: Escape puts it away
    // and Return answers the review's Install or Replace, never a destructive button.
    if keys.dialog {
        return match key {
            Key::Named(Named::Escape) => modules(ModulesMessage::Dismiss),
            Key::Named(Named::Enter) if plain(modifiers) => modules(ModulesMessage::Return),
            _ => None,
        };
    }
    match key {
        Key::Named(Named::Escape) if keys.dragging => {
            modules(ModulesMessage::Drag(ModuleDragEdit::Cancel))
        }
        Key::Named(direction @ (Named::ArrowUp | Named::ArrowDown))
            if !modifiers.command() && !modifiers.control() =>
        {
            let up = *direction == Named::ArrowUp;
            modules(ModulesMessage::Key(
                match (modifiers.alt(), modifiers.shift()) {
                    (true, true) => ModulesKey::Move(if up { Move::Top } else { Move::Bottom }),
                    (true, false) => ModulesKey::Move(if up { Move::Up } else { Move::Down }),
                    (false, _) => ModulesKey::Step(if up { -1 } else { 1 }),
                },
            ))
        }
        Key::Named(Named::Space) if status == Status::Ignored && plain(modifiers) => {
            modules(ModulesMessage::Key(ModulesKey::Toggle))
        }
        _ if keys.undo && modifiers.command() && !modifiers.shift() && character(key, "z") => {
            modules(ModulesMessage::Undo)
        }
        _ => None,
    }
}

/// What of Copy settings is open over the workspace. Escape cancels any of them; Return answers
/// the chooser and the confirmation, and nothing in a menu or the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopySettingsModal {
    /// The chooser, whose Return copies the checked groups.
    Chooser,
    /// The paste confirmation, whose Return pastes.
    Confirm,
    /// A filmstrip cell's menu or the batch report, which Return does not answer.
    Menu,
}

impl HostCommand {
    /// The message running this command sends, whichever of its chord, its palette entry or a
    /// script runs it.
    pub(crate) fn message(self) -> Message {
        use crate::app::message::copy_settings::CopySettingsMessage as C;
        Message::CopySettings(match self {
            Self::CopySettings | Self::CopySettingsChoosing => C::Copy {
                choose: self == Self::CopySettingsChoosing,
                source: None,
            },
            Self::PasteSettings => C::Paste,
            Self::PastePrevious => C::Previous,
        })
    }
}

/// The chord a press is, when its key is one a chord can name.
pub(crate) fn chord_of(key: &Key, modifiers: &iced::keyboard::Modifiers) -> Option<Chord> {
    let Key::Character(value) = key else {
        return None;
    };
    let mut characters = value.chars();
    let (Some(key), None) = (characters.next(), characters.next()) else {
        return None;
    };
    Some(Chord {
        command: modifiers.command(),
        option: modifiers.alt(),
        shift: modifiers.shift(),
        key: key.to_ascii_uppercase(),
    })
}

/// One event as one message, or nothing. `status` is Iced's: a key a text field already consumed
/// arrives as `Captured` and never reaches a letter shortcut or a draft key.
///
/// The usage statistics notice holds no key of its own: Escape answers it No thanks only when
/// nothing else in the window — a sheet, a menu, a draft, a mode, a field — takes Escape, so it
/// never cancels work or traps the keyboard.
pub(crate) fn keymap(event: &Event, status: Status, context: &KeyContext) -> Option<Message> {
    let message = route(event, status, context);
    if message.is_none()
        && context.usage_notice
        && status == Status::Ignored
        && matches!(
            event,
            Event::Keyboard(Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            })
        )
    {
        return Some(Message::Usage(
            crate::app::message::usage::UsageMessage::Decline,
        ));
    }
    message
}

/// Every key but the usage statistics notice's Escape.
fn route(event: &Event, status: Status, context: &KeyContext) -> Option<Message> {
    if matches!(event, Event::Window(iced::window::Event::CloseRequested)) {
        return Some(Message::Close);
    }
    if matches!(event, Event::Window(iced::window::Event::Unfocused)) {
        return Some(Message::History(HistoryMessage::CompareKeyCancelled));
    }
    let Event::Keyboard(keyboard) = event else {
        return None;
    };
    // Gallery previews must never send editor shortcuts to the hidden photograph.
    if context.gallery_open {
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::View(ViewMessage::Gallery(None))),
            Keys::KeyPressed {
                key: Key::Named(Named::Tab),
                modifiers,
                ..
            } => Some(if modifiers.shift() {
                Message::View(ViewMessage::FocusPrevious)
            } else {
                Message::View(ViewMessage::FocusNext)
            }),
            _ => None,
        };
    }
    // Compare is a hold, so its release must arrive whatever has focus: a field that swallowed the
    // press would otherwise leave the original preview on screen with nothing to end it. Shift+\
    // arrives as `|` on a layout that shifts the backslash to it, so either key ends either hold,
    // whichever of the two keys is let go first.
    if let Keys::KeyReleased { key, .. } = keyboard
        && (character(key, "\\") || character(key, "|"))
    {
        return Some(Message::History(HistoryMessage::CompareKeyReleased));
    }
    // So is Space's pan, whatever took the focus or opened over the canvas meanwhile.
    if context.pan_held
        && let Keys::KeyReleased {
            key: Key::Named(Named::Space),
            ..
        } = keyboard
    {
        return Some(Message::View(ViewMessage::PanHold(false)));
    }
    // The Select introduction is modal and comes first: Return and Escape close it, before
    // anything else that takes them, and no other key reaches the window behind it.
    if context.introduction {
        use crate::{
            app::message::select_introduction::IntroductionMessage,
            state::select_introduction::Closing,
        };
        let close = |how| Some(Message::Introduction(IntroductionMessage::Close(how)));
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => close(Closing::Escape),
            Keys::KeyPressed {
                key: Key::Named(Named::Enter),
                modifiers,
                repeat: false,
                ..
            } if status == Status::Ignored && !modifiers.command() => close(Closing::Return),
            _ => None,
        };
    }
    // A download's setup sheet is modal: Return downloads, or closes it when it cannot, Escape
    // answers Not now, and no other key reaches the workspace behind it.
    if let Some(can_allow) = context.setup_sheet {
        use crate::app::message::capability::CapabilityMessage;
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::Capability(CapabilityMessage::Consent(false))),
            // As the Select introduction's: a fresh, plain Return no widget took, so a held key
            // or a chord never answers the download.
            Keys::KeyPressed {
                key: Key::Named(Named::Enter),
                modifiers,
                repeat: false,
                ..
            } if status == Status::Ignored && !modifiers.command() => {
                Some(Message::Capability(CapabilityMessage::Consent(can_allow)))
            }
            _ => None,
        };
    }
    // The Settings sheet is modal: Escape and its own shortcut close it, and no other key reaches
    // the workspace behind it, Select's included. Its fields still receive their own typing.
    if context.settings_open {
        if let Some(message) = context
            .settings_modules
            .and_then(|keys| modules_key(keyboard, status, keys))
        {
            return Some(message);
        }
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::Settings(SettingsMessage::Close)),
            Keys::KeyPressed { key, modifiers, .. }
                if modifiers.command() && character(key, ",") =>
            {
                Some(Message::Settings(SettingsMessage::Close))
            }
            _ => None,
        };
    }
    // The Export sheet is modal as the Settings sheet is: Escape closes it without exporting, and
    // no other key reaches the workspace behind it. Its fields still receive their own typing.
    if context.export_sheet_open {
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::Export(ExportMessage::Sheet(SheetMessage::Close))),
            _ => None,
        };
    }
    // A help sheet is modal as the Export sheet is. Escape and Return close it, the eyedropper
    // behind it staying armed, and nothing else reaches the workspace.
    if context.help_sheet_open {
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape | Named::Enter),
                ..
            } => Some(Message::View(ViewMessage::CloseMenu)),
            _ => None,
        };
    }
    if let Some(modal) = context.copy_settings_modal {
        use crate::app::message::copy_settings::CopySettingsMessage as C;
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::CopySettings(C::Cancel)),
            Keys::KeyPressed {
                key: Key::Named(Named::Enter),
                ..
            } if status == Status::Ignored => match modal {
                CopySettingsModal::Confirm => Some(Message::CopySettings(C::Confirm)),
                CopySettingsModal::Chooser => Some(Message::CopySettings(C::Chosen)),
                CopySettingsModal::Menu => None,
            },
            _ => None,
        };
    }
    if !context.palette_open
        && status == Status::Ignored
        && let Keys::KeyPressed { key, modifiers, .. } = keyboard
        && modifiers.command()
    {
        // The host's own commands, from their one table.
        if let Some(command) =
            chord_of(key, modifiers).and_then(|chord| HostCommand::bound(chord, context.select))
        {
            return Some(command.message());
        }
        if character(key, "a")
            && !context.select
            && context.filmstrip
            && !modifiers.alt()
            && !modifiers.shift()
        {
            return Some(Message::Develop(DevelopMessage::SelectAll));
        }
    }
    // The Select workspace has its own keys (`docs/design/catalog.md#keyboard`). None of Develop's
    // reaches it, so nothing acts on a photograph it does not show.
    if context.select {
        return select_keys(keyboard, status, context);
    }
    // The slider guard emits one release for keyboard stepping. The window keymap must not send a
    // second commit for the same key-up; it only handles Escape for an open gesture below.
    // The modifier the canvas reads lives in the app, so it follows every change while drafting.
    // The brush's erase modifier is a hold, not a latch: it erases while it is down, and a stroke
    // already on the photograph keeps the flag it started with, which the draft enforces. The
    // modifier has to arrive whatever has focus, exactly as the crop's does.
    if context.mask_brush
        && let Keys::ModifiersChanged(modifiers) = keyboard
    {
        return Some(Message::Mask(MaskMessage::Brush(BrushEdit::EraseHeld(
            modifiers.alt(),
        ))));
    }
    if context.crop {
        match keyboard {
            Keys::ModifiersChanged(modifiers) => {
                return Some(Message::Crop(CropMessage::Option(modifiers.alt())));
            }
            Keys::KeyReleased {
                key: Key::Named(Named::Space),
                ..
            } => return Some(Message::Crop(CropMessage::Space(false))),
            _ => {}
        }
    }
    let Keys::KeyPressed {
        key,
        modifiers,
        repeat,
        ..
    } = keyboard
    else {
        return None;
    };
    if modifiers.command() {
        // A module action's declared chord runs it with nothing preset, as its control does.
        if status == Status::Ignored
            && !repeat
            && let Some(chord) = chord_of(key, modifiers)
            && let Some((_, action)) = context.actions.iter().find(|(bound, _)| *bound == chord)
        {
            return Some(Message::Action(
                crate::app::message::action::ActionMessage::Run {
                    action: action.clone(),
                    preset: serde_json::Map::new(),
                },
            ));
        }
        if character(key, "o") {
            return Some(Message::Sync(SyncMessage::Open));
        }
        if character(key, "z") {
            return Some(if modifiers.shift() {
                Message::History(HistoryMessage::Redo)
            } else {
                Message::History(HistoryMessage::Undo)
            });
        }
        if character(key, "k") {
            return Some(Message::Palette(PaletteMessage::Open));
        }
        if character(key, ",") {
            return Some(Message::Settings(SettingsMessage::Toggle));
        }
        // Zoom in and out a stop at a time. `=` is the plus key unshifted; a layout that reports
        // the shifted `+` reaches the same step. Held, they repeat, as stepping a zoom does.
        if character(key, "=") || character(key, "+") {
            return Some(Message::View(ViewMessage::ZoomStep(1)));
        }
        if character(key, "-") {
            return Some(Message::View(ViewMessage::ZoomStep(-1)));
        }
        // Back to Fit, as `f` is without the modifier.
        if character(key, "0") {
            return Some(Message::View(ViewMessage::Fit));
        }
        // The Export sheet over the displayed entry; Shift exports again at once with the last
        // export's settings.
        if character(key, "e") {
            return Some(Message::Export(if modifiers.shift() {
                ExportMessage::Again
            } else {
                ExportMessage::OpenSheet { reference: false }
            }));
        }
        // The panel toggles are the one pair that also needs Option, so they cannot collide with a
        // bracket a field might want.
        if modifiers.alt() {
            if character(key, "[") {
                return Some(Message::View(ViewMessage::TogglePanel(Panel::State)));
            }
            if character(key, "]") {
                return Some(Message::View(ViewMessage::TogglePanel(Panel::Tools)));
            }
            // The filmstrip collapses and expands with the side panels' modifiers.
            if context.filmstrip && character(key, "f") {
                return Some(Message::Develop(DevelopMessage::Collapse));
            }
        }
        return None;
    }
    // The palette owns Escape and the arrow keys while it is open, whatever its own query field
    // did with the key: the field has focus, so these must act regardless of `status`.
    if context.palette_open {
        match key {
            Key::Named(Named::Escape) => return Some(Message::Palette(PaletteMessage::Close)),
            Key::Named(Named::ArrowUp) => return Some(Message::Palette(PaletteMessage::Move(-1))),
            Key::Named(Named::ArrowDown) => return Some(Message::Palette(PaletteMessage::Move(1))),
            _ => {}
        }
    }
    // An open Export menu closes on Escape before anything else hears it, as a native menu does.
    if context.export_menu_open && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::View(ViewMessage::CloseMenu));
    }
    if context.comparing && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::History(HistoryMessage::CompareExit));
    }
    // The Masks panel's text field answers Escape by closing with nothing sent. The field has
    // focus and has already taken the key, so this acts whatever `status` says.
    if context.mask_typing && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Mask(MaskMessage::Typing(TypingEdit::Cancel)));
    }
    if context.preset_typing && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Preset(PresetMessage::AmountCancel));
    }
    if context.correction_typing && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Corrections(
            crate::app::message::corrections::CorrectionMessage::Typing(
                crate::app::message::corrections::TypingEdit::Cancel,
            ),
        ));
    }
    // So does an open Masks panel menu: Escape puts the menu away before it reaches an armed brush
    // or the mode.
    if context.mask_menu_open && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::View(ViewMessage::CloseMenu));
    }
    // A section band's open menu stands in for the band's focus: Escape puts it away, and ⌥↑ and
    // ⌥↓ move the band, as the menu's Move up and Move down do, leaving the menu open.
    if context.band_menu.is_some() {
        if matches!(key, Key::Named(Named::Escape)) {
            return Some(Message::View(ViewMessage::CloseMenu));
        }
        let to = match key {
            Key::Named(Named::ArrowUp) => Some(Move::Up),
            Key::Named(Named::ArrowDown) => Some(Move::Down),
            _ => None,
        };
        if let Some(to) = to.filter(|_| modifiers.alt() && !modifiers.logo()) {
            return Some(Message::Modules(ModulesMessage::MoveOpenBand(to)));
        }
    }
    // Tab walks the generated fields; shift is the only modifier it tolerates.
    if matches!(key, Key::Named(Named::Tab))
        && !modifiers.alt()
        && !modifiers.control()
        && !modifiers.logo()
    {
        return Some(if modifiers.shift() {
            Message::View(ViewMessage::FocusPrevious)
        } else {
            Message::View(ViewMessage::FocusNext)
        });
    }
    // Escape discards an open slider gesture. It is checked before `status` because the slider's
    // rail captures the arrow keys that may be driving it, and a discarded gesture must never
    // depend on which widget last saw a key.
    if context.slider_drafting && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Draft(DraftMessage::Cancel));
    }
    if status != Status::Ignored {
        return None;
    }
    if !*repeat && character(key, "d") && plain(modifiers) {
        return Some(Message::Select(SelectMessage::Switch(Shown::Develop)));
    }
    // `G` shows the Select workspace. The switch answers the one start refusal, so an open draft
    // refuses it with its reason.
    if !*repeat && character(key, "g") && plain(modifiers) {
        return Some(Message::Select(SelectMessage::Switch(Shown::Select)));
    }
    // While a kind menu is open its letters start its kinds. The menu is what the person is looking
    // at, so its letters win over a canvas-mode letter that happens to be the same.
    if let Some((menu, letters)) = &context.kind_menu
        && !*repeat
        && let Some((_, kind)) = letters
            .iter()
            .find(|(letter, _)| character(key, letter.to_string().as_str()))
    {
        return Some(Message::Mask(MaskMessage::Choose {
            menu: *menu,
            kind: kind.clone(),
        }));
    }
    if context.crop && matches!(key, Key::Named(Named::Space)) {
        return Some(Message::Crop(CropMessage::Space(true)));
    }
    // Mask mode's and Corrections' canvases take every press, so Space held makes a drag pan, as it
    // does while cropping. A focused toggle or a text field took its Space above.
    if (context.mask_brush || context.corrections.is_some())
        && !*repeat
        && matches!(key, Key::Named(Named::Space))
    {
        return Some(Message::View(ViewMessage::PanHold(true)));
    }
    if context.crop && character(key, "x") && !repeat && modifiers.is_empty() {
        return Some(Message::Crop(CropMessage::Swap));
    }
    // The armed eyedropper answers Escape and Return ahead of the mode: Escape cancels a drag in
    // progress, keeping the eyedropper, or puts it down, and Return is the pick bar's Done. A
    // second Escape then leaves Mask mode as ever.
    // A tool picking objects answers the same two keys ahead of the mode: Escape steps back one
    // thing at a time and Return uses the chosen pins or leaves picking.
    if context.object_picking && !context.drafting {
        match key {
            Key::Named(Named::Escape) => {
                return Some(Message::ObjectPick(ObjectPickMessage::Escape));
            }
            Key::Named(Named::Enter) if !*repeat && plain(modifiers) => {
                return Some(Message::ObjectPick(ObjectPickMessage::Done));
            }
            _ => {}
        }
    }
    if context.range_picking && !context.drafting {
        match key {
            Key::Named(Named::Escape) => return Some(Message::Mask(MaskMessage::PickEscape)),
            Key::Named(Named::Enter) if !*repeat && plain(modifiers) => {
                return Some(Message::Mask(MaskMessage::PickDone));
            }
            _ => {}
        }
    }
    // The crop draft and a mask shape gesture answer the same two keys, because they are the same
    // kind of draft.
    if context.drafting {
        match key {
            Key::Named(Named::Enter) => return Some(Message::Draft(DraftMessage::Commit)),
            Key::Named(Named::Escape) => return Some(Message::Draft(DraftMessage::Cancel)),
            _ => {}
        }
    }
    // The Corrections workspace's keys (`docs/design/corrections-workspace.md#keys`). Escape with a
    // draft open was answered above by cancelling it; here it deselects, clears a set source and
    // leaves, one level at a time.
    if let Some(mode) = &context.corrections {
        use crate::app::message::corrections::CorrectionMessage as C;
        let corrections = |message: C| Some(Message::Corrections(message));
        match key {
            Key::Named(Named::Escape) if !context.drafting => return corrections(C::Escape),
            Key::Named(Named::Backspace | Named::Delete) if !*repeat => {
                return corrections(C::Delete(None));
            }
            Key::Named(Named::ArrowUp) => {
                return corrections(if modifiers.alt() {
                    C::Shift(-1)
                } else {
                    C::Step(-1)
                });
            }
            Key::Named(Named::ArrowDown) => {
                return corrections(if modifiers.alt() {
                    C::Shift(1)
                } else {
                    C::Step(1)
                });
            }
            _ => {}
        }
        if character(key, "/") && !*repeat {
            return corrections(C::NewSource(None));
        }
        for (letter, shifted, up) in [("[", "{", false), ("]", "}", true)] {
            if character(key, letter) || character(key, shifted) {
                return corrections(C::Nudge {
                    feather: modifiers.shift(),
                    up,
                });
            }
        }
        if character(key, "h") && modifiers.is_empty() && !*repeat {
            return corrections(C::ToggleHidden);
        }
        // The mode's own letter leaves it.
        if !*repeat
            && context.modes.iter().any(|(letter, module)| {
                module == mode && character(key, letter.to_lowercase().to_string().as_str())
            })
            && plain(modifiers)
        {
            return Some(Message::View(ViewMessage::SetMode(POINTER_MODE.into())));
        }
    }
    // The brush's own keys, in Mask mode: `[` and `]` size it, `Shift+[` and `Shift+]` feather it.
    // They move by the parameter's **declared** step, so a key and the panel's own nudge can never
    // disagree, and they repeat while held because sizing a brush is a held gesture. The panel
    // toggles above already claimed the brackets with Command and Option, so these cannot collide.
    if context.mask_brush {
        for (letter, steps) in [("[", -1.0), ("]", 1.0)] {
            if character(key, letter) {
                return Some(Message::Mask(MaskMessage::Brush(BrushEdit::Nudge {
                    name: if modifiers.shift() { "feather" } else { "size" }.to_owned(),
                    steps,
                })));
            }
        }
    }
    // The Masks panel's keys, on its selection. The arrows move it, and with Option reorder it;
    // they repeat while held, as walking a list does.
    if context.mask_keys {
        let step = match key {
            Key::Named(Named::ArrowUp) => Some(-1),
            Key::Named(Named::ArrowDown) => Some(1),
            _ => None,
        };
        if let Some(step) = step {
            return Some(Message::Mask(MaskMessage::Key(if modifiers.alt() {
                MaskKey::Move(step)
            } else {
                MaskKey::Select(step)
            })));
        }
        if !*repeat {
            if matches!(key, Key::Named(Named::Backspace | Named::Delete)) {
                return Some(Message::Mask(MaskMessage::Key(MaskKey::Delete)));
            }
            if character(key, "x") && !modifiers.shift() {
                return Some(Message::Mask(MaskMessage::Key(MaskKey::Invert)));
            }
        }
    }
    // `←` and `→` move through the filmstrip when no text field, draft or gesture holds
    // them, and repeat while held. A slider on the pointer's rail captures them itself.
    if context.filmstrip
        && !context.drafting
        && !context.slider_drafting
        && !context.mask_keys
        && !modifiers.shift()
        && !modifiers.alt()
        && !modifiers.control()
        && !modifiers.logo()
    {
        match key {
            Key::Named(Named::ArrowLeft) => {
                return Some(Message::Develop(DevelopMessage::Step(-1)));
            }
            Key::Named(Named::ArrowRight) => {
                return Some(Message::Develop(DevelopMessage::Step(1)));
            }
            _ => {}
        }
    }
    // A canvas mode without a draft of its own — a pick mode — is left with Escape, which commits
    // nothing. A mode that owns a draft answered Escape above by cancelling that draft, which is
    // what returns it to the pointer.
    if context.mode_active && !context.drafting && matches!(key, Key::Named(Named::Escape)) {
        let leave = context.leave_to.as_deref().unwrap_or(POINTER_MODE);
        return Some(Message::View(ViewMessage::SetMode(leave.into())));
    }
    if context.filmstrip && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Develop(DevelopMessage::SelectOnly));
    }
    // Single-key shortcuts act only when no text field took the key, and only on the first press:
    // holding a letter down must not re-run its command once per repeat.
    if *repeat {
        return None;
    }
    if character(key, "f") {
        return Some(Message::View(ViewMessage::Fit));
    }
    if character(key, "1") {
        return Some(Message::View(ViewMessage::HundredPercent));
    }
    if character(key, "i") {
        return (!context.palette_open && modifiers.is_empty())
            .then_some(Message::View(ViewMessage::ToggleInformation));
    }
    if character(key, "h") && context.mask_brush && modifiers.is_empty() {
        return Some(Message::Mask(MaskMessage::ToggleHandles));
    }
    // O is the mask overlay in Mask mode and the thirds guide elsewhere; modified, it is neither.
    if character(key, "o") {
        // While a crop is open they are its frame's guides, as in Lightroom.
        if context.crop && (modifiers.is_empty() || *modifiers == iced::keyboard::Modifiers::SHIFT)
        {
            return Some(Message::View(ViewMessage::CropGuides {
                turn: modifiers.shift(),
            }));
        }
        if modifiers.alt() || modifiers.control() || modifiers.shift() || modifiers.logo() {
            return None;
        }
        return Some(if context.mask_brush {
            Message::Mask(MaskMessage::ToggleOverlay)
        } else {
            Message::View(ViewMessage::ToggleThirds)
        });
    }
    // Both clipping overlays at once. The histogram's triangles toggle them one at a time; this
    // key and the title bar's Clipping button move the pair together.
    if character(key, "j") {
        return Some(Message::Overlay(OverlayMessage::ToggleClipping(None)));
    }
    if character(key, "v") {
        return Some(Message::View(ViewMessage::SetMode(POINTER_MODE.into())));
    }
    // M enters Mask mode. It is a host key, because a mask is a host
    // object: no module declares this mode, so no module's letter can claim them.
    if character(key, "m") {
        return (!modifiers.shift() && !modifiers.alt() && !modifiers.control())
            .then(|| Message::View(ViewMessage::SetMode(MASK_MODE.into())));
    }
    // Backslash is classified on release or at its hold deadline. Shift keeps the immediate
    // whole-original hold; a layout that shifts backslash to `|` reports that character.
    if character(key, "|") || (character(key, "\\") && modifiers.shift()) {
        return Some(Message::History(HistoryMessage::CompareKeyPressed {
            uncropped: true,
        }));
    }
    if character(key, "\\") && !modifiers.alt() && !modifiers.control() {
        return Some(Message::History(HistoryMessage::CompareKeyPressed {
            uncropped: false,
        }));
    }
    // Shift+R, as in Lightroom; R alone is Crop's declared letter.
    if character(key, "r") && modifiers.shift() {
        return (!modifiers.alt() && !modifiers.control() && !modifiers.logo())
            .then_some(Message::View(ViewMessage::ToggleReference));
    }
    // A module's declared canvas-mode letter. The host's own letters above are reserved: the
    // registry rejects a duplicate shortcut, but not one that collides with a host key.
    context
        .modes
        .iter()
        .find(|(letter, _)| character(key, letter.to_lowercase().to_string().as_str()))
        .map(|(_, module)| Message::View(ViewMessage::SetMode(module.clone())))
}

fn character(key: &Key, letter: &str) -> bool {
    matches!(key, Key::Character(value) if value.eq_ignore_ascii_case(letter))
}

/// No modifier held.
fn plain(modifiers: &iced::keyboard::Modifiers) -> bool {
    !modifiers.shift() && !modifiers.alt() && !modifiers.control() && !modifiers.logo()
}

/// The Select workspace's keys: Escape closes an open menu whatever has focus; otherwise only a key
/// no text field took acts. The arrows move the active item and repeat while held, with Shift
/// extending the selection; `Cmd+A` and `Cmd+D` select all and none; `Cmd+Z` and `Shift+Cmd+Z`
/// undo and redo this desktop's library changes; `Cmd+F` puts the focus in the search field (the
/// catalog's over the catalog, the sources panel's otherwise); `Tab` toggles the side panels, and
/// `Cmd+Option+[` and `]` one each, as in Develop; `Cmd+O` adds a folder to the indexed folders;
/// `S` collapses or expands the active burst; `P`
/// picks or clears the selection; `D` switches to the existing Develop workspace, and
/// `Cmd+Return` the picks in view, through Develop N's confirmation, which Escape cancels and
/// Return confirms; the loupe's keys are the loupe's.
fn select_keys(keyboard: &Keys, status: Status, context: &KeyContext) -> Option<Message> {
    // ⌥ held turns a merge action into a merge at once with the last settings, and the menu's
    // merge items drop their ellipsis, so the modifier is followed whatever has focus.
    if let Keys::ModifiersChanged(modifiers) = keyboard {
        return Some(Message::Select(SelectMessage::Merge(MergeMessage::Option(
            modifiers.alt(),
        ))));
    }
    if context.merge_sheet_open {
        return match keyboard {
            Keys::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::Select(SelectMessage::Merge(MergeMessage::Act(
                MergeAction::SheetClose,
            )))),
            _ => None,
        };
    }
    let Keys::KeyPressed {
        key,
        modifiers,
        repeat,
        ..
    } = keyboard
    else {
        return None;
    };
    if context.select_menu_open && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Select(SelectMessage::Menu(None)));
    }
    // Develop N's confirmation takes Escape whatever has focus; its name field takes Return itself.
    if context.develop_confirm && matches!(key, Key::Named(Named::Escape)) {
        return Some(Message::Develop(DevelopMessage::Cancel));
    }
    if context.loupe_open && matches!(key, Key::Named(Named::Escape)) && status == Status::Ignored {
        return Some(Message::Select(SelectMessage::Loupe(LoupeMessage::Close)));
    }
    if status != Status::Ignored {
        return None;
    }
    // The loupe's own keys, ahead of the grid's (`app/loupe.rs`).
    if context.loupe_open
        && let Some(message) = crate::app::loupe::loupe_keys(key, modifiers, *repeat)
    {
        return Some(message);
    }
    // Settings is the application's, so its shortcut opens it from Select as from Develop.
    if modifiers.command() && !modifiers.alt() && character(key, ",") {
        return Some(Message::Settings(SettingsMessage::Toggle));
    }
    if modifiers.command() {
        if modifiers.alt() {
            if character(key, "[") {
                return Some(Message::Select(SelectMessage::TogglePanel(
                    SelectPanel::Sources,
                )));
            }
            if character(key, "]") {
                return Some(Message::Select(SelectMessage::TogglePanel(
                    SelectPanel::Info,
                )));
            }
            return None;
        }
        if *repeat {
            return None;
        }
        // Develop N: `Cmd+Return` develops the picks in view.
        if matches!(key, Key::Named(Named::Enter)) && !modifiers.shift() {
            return Some(Message::Develop(DevelopMessage::Open));
        }
        // Library undo and redo: in Select, `Cmd+Z` and `Shift+Cmd+Z` are the journal's, never
        // the photograph's history (the design's P10).
        if character(key, "z") {
            return Some(Message::Select(if modifiers.shift() {
                SelectMessage::Redo
            } else {
                SelectMessage::Undo
            }));
        }
        if modifiers.shift() {
            return None;
        }
        if character(key, "a") {
            return Some(Message::Select(SelectMessage::SelectAll));
        }
        if character(key, "d") {
            return Some(Message::Select(SelectMessage::SelectNone));
        }
        // Add a folder…; in Develop `Cmd+O` opens a single file.
        if character(key, "o") {
            return Some(Message::Select(SelectMessage::AddFolder));
        }
        if character(key, "f") {
            return Some(Message::Select(SelectMessage::Catalog(
                CatalogMessage::Act(CatalogAction::FocusSearch),
            )));
        }
        return None;
    }
    let step = match key {
        Key::Named(Named::ArrowLeft) => Some(Step::Left),
        Key::Named(Named::ArrowRight) => Some(Step::Right),
        Key::Named(Named::ArrowUp) => Some(Step::Up),
        Key::Named(Named::ArrowDown) => Some(Step::Down),
        _ => None,
    };
    if let Some(step) = step {
        if modifiers.alt() || modifiers.control() || modifiers.logo() {
            return None;
        }
        return Some(Message::Select(SelectMessage::Move {
            step,
            extend: modifiers.shift(),
        }));
    }
    if *repeat || !plain(modifiers) {
        return None;
    }
    // `G` returns the loupe to Select's grid, as the strip's Grid action does.
    if context.loupe_open && character(key, "g") {
        return Some(Message::Select(SelectMessage::Loupe(LoupeMessage::Close)));
    }
    // Return develops once the confirmation is open.
    if context.develop_confirm && matches!(key, Key::Named(Named::Enter)) {
        return Some(Message::Develop(DevelopMessage::Confirm));
    }
    // `D` is the title-bar workspace switch, whatever is selected in the grid or loupe.
    if character(key, "d") {
        return Some(Message::Select(SelectMessage::Switch(Shown::Develop)));
    }
    if matches!(key, Key::Named(Named::Tab)) {
        return Some(Message::Select(SelectMessage::TogglePanels));
    }
    if character(key, "s") {
        return Some(Message::Select(SelectMessage::Collapse));
    }
    // `P` picks or clears the selection over the grid; the loupe's `P` is the loupe's own.
    if !context.loupe_open && character(key, "p") {
        return Some(Message::Select(SelectMessage::Pick));
    }
    // `C` compares the selected frames, or the moment, in the loupe; over it `C` is its own.
    if !context.loupe_open && character(key, "c") {
        return Some(Message::Select(SelectMessage::Loupe(
            LoupeMessage::ToggleCompare,
        )));
    }
    // `Delete` asks to remove the selection from the catalog; over files it does nothing.
    if !context.loupe_open && matches!(key, Key::Named(Named::Backspace | Named::Delete)) {
        return Some(Message::Select(SelectMessage::Catalog(
            CatalogMessage::Act(CatalogAction::Remove),
        )));
    }
    // `Space` or `E` toggles between the active frame's loupe and the grid.
    if matches!(key, Key::Named(Named::Space)) || character(key, "e") {
        return Some(Message::Select(SelectMessage::Loupe(
            if context.loupe_open {
                LoupeMessage::Close
            } else {
                LoupeMessage::Open
            },
        )));
    }
    None
}

/// The events the keyboard table can act on. Everything else never wakes the update function, so a
/// pointer move costs nothing here.
pub(super) fn raw_event(
    event: iced::Event,
    status: iced::event::Status,
    _: iced::window::Id,
) -> Option<Message> {
    // A key press, a button press, a scroll or a touch is a deliberate interaction for usage
    // statistics' idleness: one cheap call, and no message of its own. A pointer move is not.
    if matches!(
        event,
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { .. })
            | iced::Event::Mouse(
                iced::mouse::Event::ButtonPressed(_) | iced::mouse::Event::WheelScrolled { .. }
            )
            | iced::Event::Touch(iced::touch::Event::FingerPressed { .. })
    ) {
        super::usage_supervisor::interacted();
    }
    match &event {
        iced::Event::Keyboard(_)
        | iced::Event::Window(
            iced::window::Event::CloseRequested | iced::window::Event::Unfocused,
        ) => Some(Message::Key(event, status)),
        // A file or folder dropped on the window: Select adds a folder to the indexed folders,
        // Develop opens a file.
        iced::Event::Window(iced::window::Event::FileDropped(path)) => {
            Some(Message::Select(SelectMessage::Dropped(path.clone())))
        }
        // The window gaining focus is when the person may have switched Omarchy's theme meanwhile:
        // Omarchy's current theme is read again then, so nothing watches or polls it.
        iced::Event::Window(iced::window::Event::Focused) => {
            Some(Message::Theme(ThemeMessage::Focused))
        }
        // A resize changes how large a fitted photograph is drawn, and so how fine a clipping
        // overlay's cells may be. It rides the subscription that is already listening; nothing new
        // polls for it, and a resize with no overlay on starts no work.
        iced::Event::Window(iced::window::Event::Resized(size)) => {
            Some(Message::View(ViewMessage::Resized(size.width, size.height)))
        }
        _ => None,
    }
}

/// The left button coming up anywhere in the window: the end of a reorder by drag, which the
/// subscription listens for only while one is in progress.
pub(super) fn drag_release(
    event: iced::Event,
    _: iced::event::Status,
    _: iced::window::Id,
) -> Option<Message> {
    matches!(
        event,
        iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left
        ))
    )
    .then_some(Message::Mask(MaskMessage::Drag(
        crate::app::message::mask::DragEdit::End,
    )))
}

/// Every raw window and keyboard event reaches the keyboard table, always.
pub(super) fn subscription(editor: &Editor) -> Subscription<Message> {
    let deadline = editor.compare_key.pending().map(|sequence| {
        iced::time::every(COMPARE_HOLD_DELAY)
            .with(sequence)
            .map(|(sequence, _)| Message::History(HistoryMessage::CompareHoldElapsed(sequence)))
    });
    // One wake-up once a waiting comparison's loading delay has passed, only while it waits and
    // its bar is not yet shown.
    let loading = editor
        .activity
        .compare_loading
        .due(Instant::now())
        .then(|| {
            iced::time::every(crate::state::canvas::COMPARE_LOADING_DELAY)
                .map(|_| Message::History(HistoryMessage::CompareLoadingDue))
        });
    Subscription::batch([
        iced::event::listen_with(raw_event),
        deadline.unwrap_or_else(Subscription::none),
        loading.unwrap_or_else(Subscription::none),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::keyboard::Modifiers;

    #[test]
    fn copy_settings_shortcuts_yield_to_fields_and_keep_select_separate() {
        use crate::app::message::copy_settings::CopySettingsMessage as C;
        let context = KeyContext {
            filmstrip: true,
            ..KeyContext::default()
        };
        for key in ["c", "v", "a"] {
            assert!(
                keymap(
                    &pressed(Key::Character(key.into()), Modifiers::COMMAND),
                    Status::Captured,
                    &context
                )
                .is_none()
            );
        }
        assert!(matches!(
            keymap(
                &pressed(Key::Character("c".into()), Modifiers::COMMAND),
                Status::Ignored,
                &context
            ),
            Some(Message::CopySettings(C::Copy { choose: false, .. }))
        ));
        assert!(matches!(
            keymap(
                &pressed(
                    Key::Character("c".into()),
                    Modifiers::COMMAND | Modifiers::SHIFT
                ),
                Status::Ignored,
                &context
            ),
            Some(Message::CopySettings(C::Copy { choose: true, .. }))
        ));
        assert!(matches!(
            keymap(
                &pressed(
                    Key::Character("v".into()),
                    Modifiers::COMMAND | Modifiers::ALT
                ),
                Status::Ignored,
                &context
            ),
            Some(Message::CopySettings(C::Previous))
        ));
        let select = KeyContext {
            select: true,
            ..context
        };
        assert!(!matches!(
            keymap(
                &pressed(
                    Key::Character("v".into()),
                    Modifiers::COMMAND | Modifiers::ALT
                ),
                Status::Ignored,
                &select
            ),
            Some(Message::CopySettings(C::Previous))
        ));
        let modal = KeyContext {
            copy_settings_modal: Some(CopySettingsModal::Confirm),
            ..select
        };
        assert!(matches!(
            keymap(
                &pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &modal
            ),
            Some(Message::CopySettings(C::Cancel))
        ));
    }

    /// Every chord the keyboard table answers on its own, in every workspace and with no module
    /// chord bound, is one the host keeps from modules (`luxforge_core::HOST_CHORDS`), so a chord a
    /// module may register never collides with one the host already answers.
    #[test]
    fn every_chord_the_host_answers_is_kept_from_modules() {
        let contexts = [
            KeyContext::default(),
            KeyContext {
                filmstrip: true,
                ..KeyContext::default()
            },
            KeyContext {
                select: true,
                ..KeyContext::default()
            },
            KeyContext {
                select: true,
                loupe_open: true,
                ..KeyContext::default()
            },
            KeyContext {
                mask_brush: true,
                mask_keys: true,
                ..KeyContext::default()
            },
        ];
        let keys = ('A'..='Z')
            .chain('0'..='9')
            .chain(Chord::PUNCTUATION.chars());
        let mut answered = Vec::new();
        for key in keys {
            for (option, shift) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut modifiers = Modifiers::COMMAND;
                if option {
                    modifiers |= Modifiers::ALT;
                }
                if shift {
                    modifiers |= Modifiers::SHIFT;
                }
                let event = pressed(Key::Character(key.to_string().into()), modifiers);
                if contexts
                    .iter()
                    .any(|context| keymap(&event, Status::Ignored, context).is_some())
                {
                    answered.push(Chord {
                        command: true,
                        option,
                        shift,
                        key,
                    });
                }
            }
        }
        let unkept: Vec<String> = answered
            .iter()
            .filter(|chord| luxforge_core::host_chord(**chord).is_none())
            .map(ToString::to_string)
            .collect();
        assert!(unkept.is_empty(), "the host answers {unkept:?}");
        let unanswered: Vec<String> = luxforge_core::HOST_CHORDS
            .iter()
            .filter(|(chord, _)| !answered.contains(chord))
            .map(|(chord, _)| chord.to_string())
            .collect();
        assert!(unanswered.is_empty(), "the host keeps {unanswered:?}");
    }

    fn pressed(key: Key, modifiers: Modifiers) -> Event {
        held(key, modifiers, false)
    }

    /// The same press with the toolkit's auto-repeat flag, so a held key is distinguishable.
    fn held(key: Key, modifiers: Modifiers, repeat: bool) -> Event {
        Event::Keyboard(Keys::KeyPressed {
            key: key.clone(),
            modified_key: key.clone(),
            physical_key: iced::keyboard::key::Physical::Unidentified(
                iced::keyboard::key::NativeCode::Unidentified,
            ),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat,
        })
    }

    fn released(key: Key) -> Event {
        Event::Keyboard(Keys::KeyReleased {
            key: key.clone(),
            modified_key: key.clone(),
            physical_key: iced::keyboard::key::Physical::Unidentified(
                iced::keyboard::key::NativeCode::Unidentified,
            ),
            location: iced::keyboard::Location::Standard,
            modifiers: Modifiers::empty(),
        })
    }

    /// Command with plus or minus steps the zoom a stop at a time, whatever has the focus, held
    /// or not; the bare keys and Option are not zoom keys.
    #[test]
    fn auto_tone_shortcut_respects_text_focus_workspace_modifiers_and_repeat() {
        // The chord is Basic's declaration, so a registry without it binds nothing.
        let event = pressed(Key::Character("u".into()), Modifiers::COMMAND);
        assert!(keymap(&event, Status::Ignored, &KeyContext::default()).is_none());
        let context = KeyContext {
            actions: crate::state::host_commands::action_shortcuts(
                &crate::state::testing::descriptors(),
                &Default::default(),
            ),
            ..KeyContext::default()
        };
        assert!(
            matches!(keymap(&event, Status::Ignored, &context), Some(Message::Action(crate::app::message::action::ActionMessage::Run { action, .. })) if action == "auto-tone")
        );
        assert!(keymap(&event, Status::Captured, &context).is_none());
        assert!(
            keymap(
                &event,
                Status::Ignored,
                &KeyContext {
                    select: true,
                    ..context.clone()
                }
            )
            .is_none()
        );
        for modifiers in [
            Modifiers::COMMAND | Modifiers::SHIFT,
            Modifiers::COMMAND | Modifiers::ALT,
        ] {
            assert!(
                keymap(
                    &pressed(Key::Character("u".into()), modifiers),
                    Status::Ignored,
                    &context
                )
                .is_none()
            );
        }
        assert!(
            keymap(
                &held(Key::Character("u".into()), Modifiers::COMMAND, true),
                Status::Ignored,
                &context
            )
            .is_none()
        );
    }

    #[test]
    fn command_plus_and_minus_step_the_zoom() {
        let context = KeyContext::default();
        let step = |key: &str, modifiers, repeat, status| match keymap(
            &held(letter(key), modifiers, repeat),
            status,
            &context,
        ) {
            Some(Message::View(ViewMessage::ZoomStep(step))) => Some(step),
            _ => None,
        };
        for status in [Status::Ignored, Status::Captured] {
            for repeat in [false, true] {
                assert_eq!(step("=", Modifiers::COMMAND, repeat, status), Some(1));
                assert_eq!(step("+", Modifiers::COMMAND, repeat, status), Some(1));
                assert_eq!(
                    step("+", Modifiers::COMMAND | Modifiers::SHIFT, repeat, status),
                    Some(1)
                );
                assert_eq!(step("-", Modifiers::COMMAND, repeat, status), Some(-1));
            }
        }
        assert_eq!(step("=", Modifiers::empty(), false, Status::Ignored), None);
        assert_eq!(step("-", Modifiers::empty(), false, Status::Ignored), None);
        assert_eq!(step("-", Modifiers::ALT, false, Status::Ignored), None);
    }

    #[test]
    fn command_zero_fits() {
        let context = KeyContext::default();
        let fits = |modifiers, status| {
            matches!(
                keymap(&pressed(letter("0"), modifiers), status, &context),
                Some(Message::View(ViewMessage::Fit))
            )
        };
        for status in [Status::Ignored, Status::Captured] {
            assert!(fits(Modifiers::COMMAND, status));
            assert!(fits(Modifiers::COMMAND | Modifiers::SHIFT, status));
            assert!(fits(Modifiers::COMMAND | Modifiers::ALT, status));
        }
        assert!(!fits(Modifiers::empty(), Status::Ignored));
        assert!(!fits(Modifiers::ALT, Status::Ignored));
    }

    #[test]
    fn compare_slider_keys_respect_focus_repeat_and_escape() {
        let context = KeyContext::default();
        let backslash = pressed(letter("\\"), Modifiers::empty());
        assert!(matches!(
            keymap(&backslash, Status::Ignored, &context),
            Some(Message::History(HistoryMessage::CompareKeyPressed {
                uncropped: false
            }))
        ));
        assert!(keymap(&backslash, Status::Captured, &context).is_none());
        assert!(
            keymap(
                &pressed(letter(","), Modifiers::empty()),
                Status::Ignored,
                &context
            )
            .is_none()
        );
        assert!(
            keymap(
                &held(letter("\\"), Modifiers::empty(), true),
                Status::Ignored,
                &context
            )
            .is_none()
        );
        let comparing = KeyContext {
            comparing: true,
            mode_active: true,
            ..context
        };
        assert!(matches!(
            keymap(
                &pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Captured,
                &comparing
            ),
            Some(Message::History(HistoryMessage::CompareExit))
        ));
        let focus_lost = Event::Window(iced::window::Event::Unfocused);
        assert!(matches!(
            keymap(&focus_lost, Status::Captured, &comparing),
            Some(Message::History(HistoryMessage::CompareKeyCancelled))
        ));
        assert!(raw_event(focus_lost, Status::Ignored, iced::window::Id::unique()).is_some());
    }

    #[test]
    fn compare_key_distinguishes_taps_holds_and_cancelled_deadlines() {
        let now = Instant::now();
        let mut key = CompareKey::default();
        assert!(key.press(now, false));
        let first = key.pending().unwrap();
        assert!(!key.press(now, false), "duplicate key-down is ignored");
        assert_eq!(
            key.release(now + COMPARE_HOLD_DELAY / 2),
            Some(CompareRelease::Tap)
        );
        assert!(!key.elapsed(first), "released press cannot become a hold");
        assert!(key.pending().is_none() && !key.is_down());

        assert!(key.press(now, false));
        let second = key.pending().unwrap();
        assert!(
            !key.elapsed(first),
            "older deadline cannot consume the new press"
        );
        assert!(key.elapsed(second));
        assert!(key.pending().is_none(), "deadline timer ends once held");
        assert!(!key.elapsed(second), "hold begins once");
        assert_eq!(
            key.release(now + COMPARE_HOLD_DELAY),
            Some(CompareRelease::Hold)
        );
        assert_eq!(key.release(now + COMPARE_HOLD_DELAY), None);

        assert!(key.press(now, false));
        let cancelled = key.pending().unwrap();
        key.cancel();
        assert!(!key.elapsed(cancelled));
        assert_eq!(
            key.release(now),
            None,
            "focus loss/Escape never counts as a tap"
        );

        assert!(key.press(now, false));
        assert_eq!(
            key.release(now + COMPARE_HOLD_DELAY),
            Some(CompareRelease::Hold),
            "a delayed deadline cannot turn a long press into a tap"
        );
        assert!(key.press(now, true));
        assert!(
            key.pending().is_none(),
            "Shift keeps the immediate uncropped hold"
        );
        assert_eq!(key.release(now), Some(CompareRelease::Hold));
    }

    fn letter(value: &str) -> Key {
        Key::Character(value.into())
    }

    fn context() -> KeyContext {
        KeyContext {
            usage_notice: false,
            introduction: false,
            comparing: false,
            gallery_open: false,
            drafting: false,
            crop: false,
            slider_drafting: false,
            mask_brush: false,
            pan_held: false,
            palette_open: false,
            settings_open: false,
            settings_modules: None,
            setup_sheet: None,
            export_menu_open: false,
            export_sheet_open: false,
            help_sheet_open: false,
            mode_active: false,
            leave_to: None,
            modes: vec![('R', "luxforge.crop".into())],
            band_menu: None,
            mask_typing: false,
            preset_typing: false,
            correction_typing: false,
            mask_menu_open: false,
            kind_menu: None,
            mask_keys: false,
            select: false,
            select_menu_open: false,
            loupe_open: false,
            range_picking: false,
            object_picking: false,
            merge_sheet_open: false,
            develop_confirm: false,
            filmstrip: false,
            copy_settings_modal: None,
            actions: vec![(Chord::command('U'), "auto-tone".into())],
            corrections: None,
        }
    }

    /// The Corrections keys act only in its mode: `⌫`, `/`, the arrows and `⌥` with them, the
    /// brackets (with `⇧` for feather), `H`, the mode's own letter to leave, and Escape once no
    /// draft is open — which an open draft's Escape cancels first.
    #[test]
    fn the_corrections_keys_act_only_in_its_mode() {
        use crate::app::message::corrections::CorrectionMessage as C;
        let module = "luxforge.corrections";
        let mode = KeyContext {
            corrections: Some(module.into()),
            mode_active: true,
            modes: vec![('Q', module.into())],
            ..context()
        };
        let press = |key: Key, modifiers: Modifiers, context: &KeyContext| {
            keymap(&pressed(key, modifiers), Status::Ignored, context)
        };
        let none = Modifiers::empty();
        assert!(matches!(
            press(Key::Named(Named::Backspace), none, &mode),
            Some(Message::Corrections(C::Delete(None)))
        ));
        assert!(matches!(
            press(letter("/"), none, &mode),
            Some(Message::Corrections(C::NewSource(None)))
        ));
        assert!(matches!(
            press(Key::Named(Named::ArrowUp), none, &mode),
            Some(Message::Corrections(C::Step(-1)))
        ));
        assert!(matches!(
            press(Key::Named(Named::ArrowDown), Modifiers::ALT, &mode),
            Some(Message::Corrections(C::Shift(1)))
        ));
        assert!(matches!(
            press(letter("]"), none, &mode),
            Some(Message::Corrections(C::Nudge {
                feather: false,
                up: true
            }))
        ));
        assert!(matches!(
            press(letter("{"), Modifiers::SHIFT, &mode),
            Some(Message::Corrections(C::Nudge {
                feather: true,
                up: false
            }))
        ));
        assert!(matches!(
            press(letter("h"), none, &mode),
            Some(Message::Corrections(C::ToggleHidden))
        ));
        assert!(matches!(
            press(letter("q"), none, &mode),
            Some(Message::View(ViewMessage::SetMode(target))) if target == POINTER_MODE
        ));
        assert!(matches!(
            press(Key::Named(Named::Escape), none, &mode),
            Some(Message::Corrections(C::Escape))
        ));
        let drafting = KeyContext {
            drafting: true,
            ..mode.clone()
        };
        assert!(matches!(
            press(Key::Named(Named::Escape), none, &drafting),
            Some(Message::Draft(DraftMessage::Cancel))
        ));
        // Outside the mode its letter enters it and its keys are not its.
        let outside = KeyContext {
            modes: vec![('Q', module.into())],
            ..context()
        };
        assert!(matches!(
            press(letter("q"), none, &outside),
            Some(Message::View(ViewMessage::SetMode(target))) if target == module
        ));
        assert!(!matches!(
            press(letter("/"), none, &outside),
            Some(Message::Corrections(_))
        ));
        // A field that took the key keeps it.
        assert!(
            keymap(
                &pressed(Key::Named(Named::Backspace), none),
                Status::Captured,
                &mode
            )
            .is_none()
        );
    }

    /// The Select introduction is modal: Return and Escape close it ahead of anything else that
    /// takes them, and no other key reaches the window behind it.
    #[test]
    fn select_introduction_takes_return_and_escape_and_holds_every_other_key() {
        use crate::{
            app::message::select_introduction::IntroductionMessage,
            state::select_introduction::Closing,
        };
        let open = KeyContext {
            introduction: true,
            select: true,
            loupe_open: true,
            select_menu_open: true,
            usage_notice: true,
            ..context()
        };
        let escape = pressed(Key::Named(Named::Escape), Modifiers::empty());
        assert!(matches!(
            keymap(&escape, Status::Ignored, &open),
            Some(Message::Introduction(IntroductionMessage::Close(
                Closing::Escape
            )))
        ));
        let enter = pressed(Key::Named(Named::Enter), Modifiers::empty());
        assert!(matches!(
            keymap(&enter, Status::Ignored, &open),
            Some(Message::Introduction(IntroductionMessage::Close(
                Closing::Return
            )))
        ));
        for event in [
            pressed(letter("p"), Modifiers::empty()),
            pressed(letter("d"), Modifiers::empty()),
            pressed(Key::Named(Named::ArrowDown), Modifiers::empty()),
            pressed(Key::Named(Named::Space), Modifiers::empty()),
            pressed(Key::Named(Named::Enter), Modifiers::COMMAND),
            pressed(letter("z"), Modifiers::COMMAND),
            pressed(letter(","), Modifiers::COMMAND),
        ] {
            assert!(
                keymap(&event, Status::Ignored, &open).is_none(),
                "{event:?}"
            );
        }
    }

    /// The keys the Select introduction names do what it says: Space looks, and in the loupe `Z`
    /// shows 100%, `P` picks and `↓` goes to the next moment; Develop N's chord develops.
    #[test]
    fn select_introduction_the_keys_it_names_do_what_it_says() {
        use crate::{
            app::message::loupe::LoupeMessage, state::loupe::Travel,
            state::select_introduction::STEPS,
        };
        let named: Vec<&str> = STEPS
            .iter()
            .flat_map(|step| step.keys.iter().map(|(key, _)| *key))
            .collect();
        assert_eq!(
            named,
            [
                "Space",
                "Z",
                "P",
                "\u{2193}",
                crate::state::select_introduction::DEVELOP_KEY
            ]
        );
        let grid = KeyContext {
            select: true,
            ..context()
        };
        let loupe = KeyContext {
            loupe_open: true,
            ..grid.clone()
        };
        let key = |key: Key, context: &KeyContext| {
            keymap(&pressed(key, Modifiers::empty()), Status::Ignored, context)
        };
        assert!(matches!(
            key(Key::Named(Named::Space), &grid),
            Some(Message::Select(SelectMessage::Loupe(LoupeMessage::Open)))
        ));
        assert!(matches!(
            key(letter("z"), &loupe),
            Some(Message::Select(SelectMessage::Loupe(
                LoupeMessage::ToggleFocus
            )))
        ));
        assert!(matches!(
            key(letter("p"), &loupe),
            Some(Message::Select(SelectMessage::Loupe(LoupeMessage::Pick)))
        ));
        assert!(matches!(
            key(Key::Named(Named::ArrowDown), &loupe),
            Some(Message::Select(SelectMessage::Loupe(LoupeMessage::Moment(
                Travel::Forward
            ))))
        ));
        assert!(matches!(
            keymap(
                &pressed(Key::Named(Named::Enter), Modifiers::COMMAND),
                Status::Ignored,
                &grid
            ),
            Some(Message::Develop(DevelopMessage::Open))
        ));
    }

    #[test]
    fn usage_escape_answers_the_notice_only_when_nothing_else_takes_it() {
        use crate::app::message::usage::UsageMessage;
        let escape = pressed(Key::Named(Named::Escape), Modifiers::empty());
        let notice = KeyContext {
            usage_notice: true,
            ..context()
        };
        assert!(matches!(
            keymap(&escape, Status::Ignored, &notice),
            Some(Message::Usage(UsageMessage::Decline))
        ));
        assert!(matches!(
            keymap(
                &escape,
                Status::Ignored,
                &KeyContext {
                    select: true,
                    ..notice.clone()
                }
            ),
            Some(Message::Usage(UsageMessage::Decline))
        ));
        // A draft, the sheet or a field takes Escape first.
        assert!(matches!(
            keymap(
                &escape,
                Status::Ignored,
                &KeyContext {
                    crop: true,
                    drafting: true,
                    ..notice.clone()
                }
            ),
            Some(Message::Draft(DraftMessage::Cancel))
        ));
        assert!(matches!(
            keymap(
                &escape,
                Status::Ignored,
                &KeyContext {
                    settings_open: true,
                    ..notice.clone()
                }
            ),
            Some(Message::Settings(SettingsMessage::Close))
        ));
        assert!(keymap(&escape, Status::Captured, &notice).is_none());
        assert!(keymap(&escape, Status::Ignored, &context()).is_none());
        // Every other key goes where it always went.
        assert!(
            keymap(
                &pressed(letter("q"), Modifiers::empty()),
                Status::Ignored,
                &notice
            )
            .is_none()
        );
    }

    #[test]
    fn x_swaps_only_the_crop_ratio_and_respects_focus_modifiers_and_repeat() {
        let crop = KeyContext {
            crop: true,
            drafting: true,
            ..context()
        };
        let x = pressed(letter("x"), Modifiers::empty());
        assert!(matches!(
            keymap(&x, Status::Ignored, &crop),
            Some(Message::Crop(CropMessage::Swap))
        ));
        assert!(keymap(&x, Status::Captured, &crop).is_none());
        assert!(keymap(&x, Status::Ignored, &context()).is_none());
        for modifiers in [Modifiers::ALT, Modifiers::SHIFT, Modifiers::COMMAND] {
            assert!(keymap(&pressed(letter("x"), modifiers), Status::Ignored, &crop).is_none());
        }
        let mut repeated = x;
        if let Event::Keyboard(Keys::KeyPressed { repeat, .. }) = &mut repeated {
            *repeat = true;
        }
        assert!(keymap(&repeated, Status::Ignored, &crop).is_none());
    }

    #[test]
    fn h_toggles_mask_handles_only_and_respects_focus_modifiers_and_repeat() {
        let mask = KeyContext {
            mask_brush: true,
            ..context()
        };
        let h = pressed(letter("h"), Modifiers::empty());
        assert!(matches!(
            keymap(&h, Status::Ignored, &mask),
            Some(Message::Mask(MaskMessage::ToggleHandles))
        ));
        assert!(keymap(&h, Status::Ignored, &context()).is_none());
        assert!(keymap(&h, Status::Captured, &mask).is_none());
        assert!(
            keymap(
                &held(letter("h"), Modifiers::empty(), true),
                Status::Ignored,
                &mask
            )
            .is_none()
        );
        for modifiers in [
            Modifiers::SHIFT,
            Modifiers::ALT,
            Modifiers::CTRL,
            Modifiers::LOGO,
        ] {
            assert!(keymap(&pressed(letter("h"), modifiers), Status::Ignored, &mask).is_none());
        }
    }

    #[test]
    fn o_is_the_mask_visibility_key_and_respects_field_focus_and_repeat() {
        let o = pressed(letter("o"), Modifiers::empty());
        let mask = KeyContext {
            mask_brush: true,
            ..context()
        };
        assert!(matches!(
            keymap(&o, Status::Ignored, &mask),
            Some(Message::Mask(MaskMessage::ToggleOverlay))
        ));
        assert!(matches!(
            keymap(&o, Status::Ignored, &context()),
            Some(Message::View(ViewMessage::ToggleThirds))
        ));
        assert!(keymap(&o, Status::Captured, &mask).is_none());
        assert!(
            keymap(
                &held(letter("o"), Modifiers::empty(), true),
                Status::Ignored,
                &mask
            )
            .is_none()
        );
        for modifier in [Modifiers::SHIFT, Modifiers::ALT] {
            assert!(keymap(&pressed(letter("o"), modifier), Status::Ignored, &mask).is_none());
        }
        assert!(matches!(
            keymap(
                &pressed(letter("o"), Modifiers::COMMAND),
                Status::Ignored,
                &mask
            ),
            Some(Message::Sync(SyncMessage::Open))
        ));
        assert!(
            keymap(
                &pressed(letter("m"), Modifiers::SHIFT),
                Status::Ignored,
                &mask
            )
            .is_none()
        );
    }

    /// The Masks panel's keys act only in their context: a kind menu's letters only while it is
    /// open, and then ahead of a canvas-mode letter; the selection keys only in Mask mode and never
    /// once a field has taken the key; Escape closes the panel's field or menu first.
    #[test]
    fn the_masks_panel_keys_act_only_in_their_context() {
        let r = pressed(letter("r"), Modifiers::empty());
        let x = pressed(letter("x"), Modifiers::empty());
        let escape = pressed(Key::Named(Named::Escape), Modifiers::empty());
        let delete = pressed(Key::Named(Named::Backspace), Modifiers::empty());
        let up = pressed(Key::Named(Named::ArrowUp), Modifiers::ALT);
        let plain = context();
        assert!(matches!(
            keymap(&r, Status::Ignored, &plain),
            Some(Message::View(ViewMessage::SetMode(mode))) if mode == "luxforge.crop"
        ));
        assert!(keymap(&x, Status::Ignored, &plain).is_none());
        assert!(keymap(&delete, Status::Ignored, &plain).is_none());
        let menu = KeyContext {
            kind_menu: Some((KindMenu::Add, vec![('R', "radial".into())])),
            mask_menu_open: true,
            mask_keys: true,
            ..context()
        };
        assert!(matches!(
            keymap(&r, Status::Ignored, &menu),
            Some(Message::Mask(MaskMessage::Choose { menu: KindMenu::Add, kind })) if kind == "radial"
        ));
        assert!(matches!(
            keymap(&escape, Status::Ignored, &menu),
            Some(Message::View(ViewMessage::CloseMenu))
        ));
        let keys = KeyContext {
            mask_keys: true,
            ..context()
        };
        assert!(matches!(
            keymap(&x, Status::Ignored, &keys),
            Some(Message::Mask(MaskMessage::Key(MaskKey::Invert)))
        ));
        assert!(matches!(
            keymap(&delete, Status::Ignored, &keys),
            Some(Message::Mask(MaskMessage::Key(MaskKey::Delete)))
        ));
        assert!(matches!(
            keymap(&up, Status::Ignored, &keys),
            Some(Message::Mask(MaskMessage::Key(MaskKey::Move(-1))))
        ));
        assert!(keymap(&delete, Status::Captured, &keys).is_none());
        let typing = KeyContext {
            mask_typing: true,
            ..keys
        };
        assert!(matches!(
            keymap(&escape, Status::Captured, &typing),
            Some(Message::Mask(MaskMessage::Typing(TypingEdit::Cancel)))
        ));
    }

    #[test]
    fn preset_amount_typing_escape_precedes_draft_cancel() {
        let typing = KeyContext {
            preset_typing: true,
            slider_drafting: true,
            ..context()
        };
        assert!(matches!(
            keymap(
                &pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Captured,
                &typing
            ),
            Some(Message::Preset(PresetMessage::AmountCancel))
        ));
    }

    #[test]
    fn information_key_respects_fields_modifiers_modal_surfaces_and_repeats() {
        let plain = context();
        assert!(matches!(
            keymap(
                &pressed(letter("i"), Modifiers::empty()),
                Status::Ignored,
                &plain
            ),
            Some(Message::View(ViewMessage::ToggleInformation))
        ));
        for modifiers in [
            Modifiers::SHIFT,
            Modifiers::ALT,
            Modifiers::COMMAND,
            Modifiers::CTRL,
        ] {
            assert!(keymap(&pressed(letter("i"), modifiers), Status::Ignored, &plain).is_none());
        }
        assert!(
            keymap(
                &pressed(letter("i"), Modifiers::empty()),
                Status::Captured,
                &plain
            )
            .is_none()
        );
        assert!(
            keymap(
                &held(letter("i"), Modifiers::empty(), true),
                Status::Ignored,
                &plain
            )
            .is_none()
        );
        for modal in [
            KeyContext {
                palette_open: true,
                ..context()
            },
            KeyContext {
                settings_open: true,
                ..context()
            },
            KeyContext {
                gallery_open: true,
                ..context()
            },
        ] {
            assert!(
                keymap(
                    &pressed(letter("i"), Modifiers::empty()),
                    Status::Ignored,
                    &modal
                )
                .is_none()
            );
        }
    }

    #[test]
    fn gallery_escape_returns_without_forwarding_photo_shortcuts() {
        let context = KeyContext {
            gallery_open: true,
            ..context()
        };
        assert!(matches!(
            keymap(
                &pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Captured,
                &context
            ),
            Some(Message::View(ViewMessage::Gallery(None)))
        ));
        for (key, modifiers) in [
            (letter("z"), Modifiers::LOGO),
            (letter("o"), Modifiers::LOGO),
            (letter("r"), Modifiers::empty()),
            (letter("j"), Modifiers::empty()),
            (Key::Named(Named::Enter), Modifiers::empty()),
        ] {
            assert!(keymap(&pressed(key, modifiers), Status::Ignored, &context).is_none());
        }
    }

    #[test]
    fn the_key_table_maps_exactly_the_declared_shortcuts() {
        let plain = context();
        let drafting = KeyContext {
            drafting: true,
            crop: true,
            ..context()
        };
        let mask_drafting = KeyContext {
            drafting: true,
            ..context()
        };
        let masking = KeyContext {
            mask_brush: true,
            ..context()
        };
        let correcting = KeyContext {
            corrections: Some("luxforge.corrections".into()),
            ..context()
        };
        let palette = KeyContext {
            palette_open: true,
            ..context()
        };
        let drafting_palette = KeyContext {
            drafting: true,
            crop: true,
            palette_open: true,
            ..context()
        };
        let export_menu = KeyContext {
            export_menu_open: true,
            ..context()
        };
        let drafting_export_menu = KeyContext {
            drafting: true,
            crop: true,
            export_menu_open: true,
            ..context()
        };
        let export_sheet = KeyContext {
            export_sheet_open: true,
            ..context()
        };
        let setup_sheet = KeyContext {
            setup_sheet: Some(true),
            ..context()
        };
        let unmet_setup_sheet = KeyContext {
            setup_sheet: Some(false),
            ..context()
        };
        let command = Modifiers::COMMAND;
        let shift_command = Modifiers::COMMAND | Modifiers::SHIFT;
        let option_command = Modifiers::COMMAND | Modifiers::ALT;
        let cases: Vec<(&str, Event, Status, &KeyContext, Option<&str>)> = vec![
            (
                "close",
                Event::Window(iced::window::Event::CloseRequested),
                Status::Ignored,
                &plain,
                Some("Close"),
            ),
            (
                "open",
                pressed(letter("o"), command),
                Status::Ignored,
                &plain,
                Some("Sync(Open)"),
            ),
            (
                "undo",
                pressed(letter("z"), command),
                Status::Ignored,
                &plain,
                Some("History(Undo)"),
            ),
            (
                "redo",
                pressed(letter("Z"), shift_command),
                Status::Ignored,
                &plain,
                Some("History(Redo)"),
            ),
            (
                "unbound command key",
                pressed(letter("q"), command),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "command palette",
                pressed(letter("k"), command),
                Status::Ignored,
                &plain,
                Some("Palette(Open)"),
            ),
            (
                "export opens the sheet",
                pressed(letter("e"), command),
                Status::Ignored,
                &plain,
                Some("Export(OpenSheet { reference: false })"),
            ),
            (
                "export again",
                pressed(letter("E"), shift_command),
                Status::Ignored,
                &plain,
                Some("Export(Again)"),
            ),
            (
                "Escape closes the Export sheet",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &export_sheet,
                Some("Export(Sheet(Close))"),
            ),
            (
                "the Export sheet keeps the workspace's keys",
                pressed(letter("z"), command),
                Status::Ignored,
                &export_sheet,
                None,
            ),
            (
                "Return downloads from the setup sheet",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Ignored,
                &setup_sheet,
                Some("Capability(Consent(true))"),
            ),
            (
                "Escape answers the setup sheet's Not now",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &setup_sheet,
                Some("Capability(Consent(false))"),
            ),
            (
                "Return closes a setup sheet this machine cannot allow",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Ignored,
                &unmet_setup_sheet,
                Some("Capability(Consent(false))"),
            ),
            (
                "a held Return does not download",
                held(Key::Named(Named::Enter), Modifiers::empty(), true),
                Status::Ignored,
                &setup_sheet,
                None,
            ),
            (
                "a Return a widget took does not download",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Captured,
                &setup_sheet,
                None,
            ),
            (
                "Develop N's chord does not download",
                pressed(Key::Named(Named::Enter), command),
                Status::Ignored,
                &setup_sheet,
                None,
            ),
            (
                "the setup sheet keeps the workspace's keys",
                pressed(letter("z"), command),
                Status::Ignored,
                &setup_sheet,
                None,
            ),
            (
                "a plain e is no shortcut",
                pressed(letter("e"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "Escape closes the Export menu",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &export_menu,
                Some("View(CloseMenu)"),
            ),
            (
                "the Export menu's Escape beats a draft's",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &drafting_export_menu,
                Some("View(CloseMenu)"),
            ),
            (
                "close the palette",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Captured,
                &palette,
                Some("Palette(Close)"),
            ),
            (
                "the palette's Escape beats a draft's",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &drafting_palette,
                Some("Palette(Close)"),
            ),
            (
                "the palette's down arrow moves the selection, even though its own field has focus",
                pressed(Key::Named(Named::ArrowDown), Modifiers::empty()),
                Status::Captured,
                &palette,
                Some("Palette(Move(1))"),
            ),
            (
                "the palette's up arrow moves the selection the other way",
                pressed(Key::Named(Named::ArrowUp), Modifiers::empty()),
                Status::Captured,
                &palette,
                Some("Palette(Move(-1))"),
            ),
            (
                "an arrow key does nothing while the palette is closed",
                pressed(Key::Named(Named::ArrowDown), Modifiers::empty()),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "toggle the state panel",
                pressed(letter("["), option_command),
                Status::Ignored,
                &plain,
                Some("View(TogglePanel"),
            ),
            (
                "toggle the tools panel",
                pressed(letter("]"), option_command),
                Status::Ignored,
                &plain,
                Some("View(TogglePanel"),
            ),
            (
                "a bracket without Option",
                pressed(letter("["), command),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "fit",
                pressed(letter("f"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("View(Fit)"),
            ),
            (
                "one hundred percent",
                pressed(letter("1"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("View(HundredPercent)"),
            ),
            (
                "thirds",
                pressed(letter("o"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("View(ToggleThirds)"),
            ),
            (
                "the reference photo",
                pressed(letter("r"), Modifiers::SHIFT),
                Status::Ignored,
                &plain,
                Some("View(ToggleReference)"),
            ),
            (
                "pointer mode",
                pressed(letter("v"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("View(SetMode"),
            ),
            (
                "backslash starts the tap/hold decision",
                pressed(letter("\\"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("History(CompareKeyPressed { uncropped: false }"),
            ),
            (
                "shift and backslash hold the whole original",
                pressed(letter("\\"), Modifiers::SHIFT),
                Status::Ignored,
                &plain,
                Some("History(CompareKeyPressed { uncropped: true }"),
            ),
            (
                "the shifted backslash as a US layout reports it",
                pressed(letter("|"), Modifiers::SHIFT),
                Status::Ignored,
                &plain,
                Some("History(CompareKeyPressed { uncropped: true }"),
            ),
            (
                "a repeated shifted backslash press",
                held(letter("|"), Modifiers::SHIFT, true),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "a repeated backslash press",
                held(letter("\\"), Modifiers::empty(), true),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "a repeated letter press",
                held(letter("f"), Modifiers::empty(), true),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "a letter typed into a focused field",
                pressed(letter("f"), Modifiers::empty()),
                Status::Captured,
                &plain,
                None,
            ),
            (
                "a thirds letter typed into a focused field",
                pressed(letter("o"), Modifiers::empty()),
                Status::Captured,
                &plain,
                None,
            ),
            (
                "focus next",
                pressed(Key::Named(Named::Tab), Modifiers::empty()),
                Status::Captured,
                &plain,
                Some("View(FocusNext)"),
            ),
            (
                "focus previous",
                pressed(Key::Named(Named::Tab), Modifiers::SHIFT),
                Status::Captured,
                &plain,
                Some("View(FocusPrevious)"),
            ),
            (
                "mode letter",
                pressed(letter("r"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                Some("View(SetMode"),
            ),
            (
                "a mode letter a field consumed",
                pressed(letter("r"), Modifiers::empty()),
                Status::Captured,
                &plain,
                None,
            ),
            (
                "an undeclared letter",
                pressed(letter("k"), Modifiers::empty()),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "apply the draft",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Ignored,
                &drafting,
                Some("Draft(Commit)"),
            ),
            (
                "cancel the draft",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &drafting,
                Some("Draft(Cancel)"),
            ),
            (
                "apply a mask gesture the same way",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Ignored,
                &mask_drafting,
                Some("Draft(Commit)"),
            ),
            (
                "cancel a mask gesture the same way",
                pressed(Key::Named(Named::Escape), Modifiers::empty()),
                Status::Ignored,
                &mask_drafting,
                Some("Draft(Cancel)"),
            ),
            (
                "a mask draft alone does not take space",
                pressed(Key::Named(Named::Space), Modifiers::empty()),
                Status::Ignored,
                &mask_drafting,
                None,
            ),
            (
                "space pans in Mask mode",
                pressed(Key::Named(Named::Space), Modifiers::empty()),
                Status::Ignored,
                &masking,
                Some("View(PanHold(true))"),
            ),
            (
                "space pans in Corrections",
                pressed(Key::Named(Named::Space), Modifiers::empty()),
                Status::Ignored,
                &correcting,
                Some("View(PanHold(true))"),
            ),
            (
                "a focused toggle keeps its space",
                pressed(Key::Named(Named::Space), Modifiers::empty()),
                Status::Captured,
                &masking,
                None,
            ),
            (
                "space pans the draft",
                pressed(Key::Named(Named::Space), Modifiers::empty()),
                Status::Ignored,
                &drafting,
                Some("Crop"),
            ),
            (
                "a draft key a field consumed",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Captured,
                &drafting,
                None,
            ),
            (
                "Enter without a draft",
                pressed(Key::Named(Named::Enter), Modifiers::empty()),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "option while drafting",
                Event::Keyboard(Keys::ModifiersChanged(Modifiers::ALT)),
                Status::Ignored,
                &drafting,
                Some("Crop"),
            ),
            (
                "option without a draft",
                Event::Keyboard(Keys::ModifiersChanged(Modifiers::ALT)),
                Status::Ignored,
                &plain,
                None,
            ),
            (
                "option scales only a crop draft's handles",
                Event::Keyboard(Keys::ModifiersChanged(Modifiers::ALT)),
                Status::Ignored,
                &mask_drafting,
                None,
            ),
        ];
        for (case, event, status, context, expected) in cases {
            let mapped = keymap(&event, status, context);
            match expected {
                Some(name) => {
                    let mapped = mapped.unwrap_or_else(|| panic!("{case}: nothing was mapped"));
                    assert!(
                        format!("{mapped:?}").starts_with(name),
                        "{case}: {mapped:?}"
                    );
                }
                None => assert!(mapped.is_none(), "{case}: {mapped:?}"),
            }
        }
        // Space released ends a held pan whatever took the key, and a crop draft's own.
        let held = KeyContext {
            pan_held: true,
            ..KeyContext::default()
        };
        assert!(matches!(
            keymap(&released(Key::Named(Named::Space)), Status::Captured, &held),
            Some(Message::View(ViewMessage::PanHold(false)))
        ));
        let release = released(Key::Named(Named::Space));
        assert!(keymap(&release, Status::Ignored, &drafting).is_some());
        assert!(keymap(&release, Status::Ignored, &plain).is_none());
        assert!(keymap(&release, Status::Ignored, &mask_drafting).is_none());
        // Compare's release arrives whatever took the press, and whatever else is open.
        for (case, status, context) in [
            ("plain", Status::Ignored, &plain),
            ("a field has focus", Status::Captured, &plain),
            ("a draft is open", Status::Ignored, &drafting),
        ] {
            // Either key of either hold ends it: `\`, or `|` when Shift is still down.
            for key in ["\\", "|"] {
                let mapped = keymap(&released(letter(key)), status, context);
                assert!(
                    mapped
                        .as_ref()
                        .is_some_and(|message| format!("{message:?}")
                            .starts_with("History(CompareKeyReleased)")),
                    "{case}, {key}: {mapped:?}"
                );
            }
        }
        assert!(
            keymap(&released(letter("f")), Status::Ignored, &plain).is_none(),
            "no other release is bound"
        );
        // A registry without canvas modes binds no letters at all.
        let bare = KeyContext::default();
        assert!(
            keymap(
                &pressed(letter("r"), Modifiers::empty()),
                Status::Ignored,
                &bare
            )
            .is_none()
        );
    }

    /// Compare is a hold, so the keyboard subscription has to forward releases as well as presses;
    /// a filter that admitted only presses would leave the original preview stuck on screen.
    #[test]
    fn the_event_filter_forwards_key_releases_as_well_as_presses() {
        let window = iced::window::Id::unique();
        let key = iced::keyboard::Key::Character("\\".into());
        let release = iced::Event::Keyboard(iced::keyboard::Event::KeyReleased {
            key: key.clone(),
            modified_key: key,
            physical_key: iced::keyboard::key::Physical::Unidentified(
                iced::keyboard::key::NativeCode::Unidentified,
            ),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::empty(),
        });
        assert!(matches!(
            raw_event(release, iced::event::Status::Ignored, window),
            Some(Message::Key(..))
        ));
        assert!(
            raw_event(
                iced::Event::Mouse(iced::mouse::Event::CursorLeft),
                iced::event::Status::Ignored,
                window
            )
            .is_none(),
            "a pointer event still never wakes the update function"
        );
        // A file or folder dropped on the window reaches Select, which adds a folder in Select and
        // opens a file in Develop.
        let dropped = raw_event(
            iced::Event::Window(iced::window::Event::FileDropped(
                "/Users/w/Card dumps".into(),
            )),
            iced::event::Status::Ignored,
            window,
        );
        assert!(matches!(
            dropped,
            Some(Message::Select(SelectMessage::Dropped(path))) if path == std::path::Path::new("/Users/w/Card dumps")
        ));
    }
}

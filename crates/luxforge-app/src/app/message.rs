//! Semantic desktop messages: what happened, never how it was drawn. A gesture, a key or an owner
//! response becomes exactly one of these; pixel deltas, pointer positions and key codes stay in the
//! view and the keymap.
//!
//! This file holds [`Message`] only. Each seam declares its own message enum, with the payload
//! enums only it carries, in `message/<variant>.rs`, named for the [`Message`] variant that
//! carries it: `message/crop.rs` declares [`CropMessage`](crop::CropMessage), carried by
//! [`Message::Crop`].
pub(crate) mod action;
pub(crate) mod capability;
pub(crate) mod control;
pub(crate) mod copy_settings;
pub(crate) mod corrections;
pub(crate) mod crop;
pub(crate) mod develop;
pub(crate) mod draft;
pub(crate) mod evidence;
pub(crate) mod export;
pub(crate) mod history;
pub(crate) mod long_work;
pub(crate) mod loupe;
pub(crate) mod mask;
pub(crate) mod modules;
pub(crate) mod move_to_applications;
pub(crate) mod object_pick;
pub(crate) mod overlay;
pub(crate) mod palette;
pub(crate) mod performance;
pub(crate) mod pointer;
pub(crate) mod preferences;
pub(crate) mod preset;
pub(crate) mod preview;
pub(crate) mod remove;
pub(crate) mod renderer;
pub(crate) mod residency;
pub(crate) mod select;
pub(crate) mod select_catalog;
pub(crate) mod select_introduction;
pub(crate) mod select_merge;
pub(crate) mod select_missing;
pub(crate) mod settings;
pub(crate) mod sync;
pub(crate) mod theme;
pub(crate) mod unsupported_catalog;
pub(crate) mod update;
pub(crate) mod usage;
pub(crate) mod view;
pub(crate) mod visibility;

/// The semantic messages the desktop understands: one variant per seam, each carrying that seam's
/// own message, which the seam's update function handles. [`Editor::update`](super::Editor::update)
/// only routes.
#[derive(Clone, Debug)]
pub(crate) enum Message {
    /// One raw window or keyboard event, handed to the keyboard table with the live context.
    Key(iced::Event, iced::event::Status),
    Sync(sync::SyncMessage),
    Preview(preview::PreviewMessage),
    Overlay(overlay::OverlayMessage),
    History(history::HistoryMessage),
    View(view::ViewMessage),
    Visibility(visibility::VisibilityMessage),
    Palette(palette::PaletteMessage),
    Control(control::ControlMessage),
    Action(action::ActionMessage),
    Pointer(pointer::PointerMessage),
    /// One crop draft change.
    Crop(crop::CropMessage),
    /// One Masks-panel change.
    Mask(mask::MaskMessage),
    Corrections(corrections::CorrectionMessage),
    /// One change of the Corrections band's Remove mode.
    Remove(remove::RemoveMessage),
    /// One object-picking gesture or answer, whichever tool is picking.
    ObjectPick(object_pick::ObjectPickMessage),
    /// One decision about, or owner answer for, the open slider or mask gesture's core draft.
    Draft(draft::DraftMessage),
    /// One Presets-section change.
    Preset(preset::PresetMessage),
    CopySettings(copy_settings::CopySettingsMessage),
    /// A module capability gesture or answer.
    Capability(capability::CapabilityMessage),
    Performance(performance::PerformanceMessage),
    /// The open photograph's pixels let go while nobody looks at them, and taken back.
    Residency(residency::ResidencyMessage),
    /// One Settings sheet gesture or answer.
    Settings(settings::SettingsMessage),
    /// Usage statistics: the startup notice and the Privacy tab.
    Usage(usage::UsageMessage),
    /// Automatic updates: the offer, the Updates group and Check for Updates.
    Update(update::UpdateMessage),
    /// An owner answer to the desktop's preference writer or to a read of the preferences.
    Preferences(preferences::PreferenceMessage),
    /// One Appearance-tab gesture or theme library answer.
    Theme(theme::ThemeMessage),
    /// One export gesture or answer.
    Export(export::ExportMessage),
    Evidence(evidence::EvidenceMessage),
    /// The owner's answer to the desktop's report of which renderer draws its picture.
    Renderer(renderer::RendererMessage),
    /// One Select workspace gesture or owner answer.
    Select(select::SelectMessage),
    /// The Select introduction: the title bar's ? and the sheet's ways of closing.
    Introduction(select_introduction::IntroductionMessage),
    /// Long-running work: the status bar's busiest job, a job's Cancel, the progress sheet.
    LongWork(long_work::LongWorkMessage),
    /// Developing picks and the Develop folder: Develop N's confirmation, the filmstrip and moving
    /// through it.
    Develop(develop::DevelopMessage),
    /// The unsupported-catalog sheet, shown before any catalog is open; the editor never sees one.
    UnsupportedCatalog(unsupported_catalog::UnsupportedCatalogMessage),
    /// The question a macOS release build asks when it runs outside Applications.
    MoveToApplications(move_to_applications::MoveMessage),
    /// The person's module layout: a band's or the strip's menu, the palette's entries, and the
    /// owner's answers to the layout's reads and writes.
    Modules(modules::ModulesMessage),
    Close,
}

impl Message {
    /// Whether this is a person's step outside a held mask tool: refused, with the tool's reason,
    /// while a mask creation or a held gradient owns the controls
    /// ([`crate::state::masks::interaction_refusal`]). Owner answers, window facts, passive
    /// hovering, focus, native scrolling and the tool's own controls never are. A starting gesture
    /// answers the same rule through `Editor::gesture_refusal`.
    pub(crate) fn yields_to_mask_tool(&self) -> bool {
        use control::ControlMessage as C;
        use history::HistoryMessage as H;
        use mask::{MaskMessage as M, TypingEdit as T};
        use preset::PresetMessage as P;
        use view::ViewMessage as V;
        match self {
            Self::Sync(message) => matches!(message, sync::SyncMessage::Open),
            Self::History(message) => matches!(
                message,
                H::Select(_)
                    | H::ReturnCurrent
                    | H::LoadOlder
                    | H::VersionName(_)
                    | H::ToggleVersionForm
                    | H::SaveVersion
                    | H::DeleteVersion(_)
            ),
            Self::View(message) => matches!(
                message,
                V::TogglePanel(_)
                    | V::ToggleThirds
                    | V::ToggleInformation
                    | V::Reference(_)
                    | V::ToggleReference
                    | V::CropGuides { .. }
                    | V::SetMode(_)
                    | V::Gallery(_)
                    | V::OpenMenu(_)
                    | V::OpenControlMenu { .. }
                    | V::Zoom(_)
                    | V::Fit
                    | V::HundredPercent
                    | V::ApplyZoom
                    | V::ZoomToggle(_)
                    | V::EditZoom
            ),
            Self::Palette(message) => matches!(message, palette::PaletteMessage::Open),
            Self::Control(message) => !matches!(
                message,
                C::CurveSampled { .. }
                    | C::QueryChoiceAnswered { .. }
                    | C::QueryChoiceReportOpened { .. }
            ),
            Self::Overlay(message) => {
                matches!(message, overlay::OverlayMessage::ToggleClipping(_))
            }
            Self::Performance(message) => {
                matches!(
                    message,
                    performance::PerformanceMessage::Toggle
                        | performance::PerformanceMessage::Cancel(_)
                )
            }
            Self::Preset(message) => matches!(
                message,
                P::ToggleForm
                    | P::Name(_)
                    | P::Group(_)
                    | P::Check { .. }
                    | P::Create
                    | P::Import
                    | P::Delete(_)
                    | P::CopyReport(_)
                    | P::Export(_)
            ),
            Self::CopySettings(message) => matches!(
                message,
                copy_settings::CopySettingsMessage::Copy { .. }
                    | copy_settings::CopySettingsMessage::Chosen
                    | copy_settings::CopySettingsMessage::Paste
                    | copy_settings::CopySettingsMessage::PasteTo(_)
                    | copy_settings::CopySettingsMessage::Previous
                    | copy_settings::CopySettingsMessage::Confirm
            ),
            Self::Mask(message) => !matches!(
                message,
                M::Handle(_)
                    | M::Transform(..)
                    | M::Field { .. }
                    | M::Brush(_)
                    | M::Overlay(_)
                    | M::OverlayColour(_)
                    | M::ToggleOverlay
                    | M::ToggleHandles
                    | M::ToggleStrokes(_)
                    | M::Hover(_)
                    | M::Typing(
                        T::Text(_)
                            | T::Submit
                            | T::Cancel
                            | T::Begin(
                                crate::state::masks::TypingTarget::DraftField(_)
                                    | crate::state::masks::TypingTarget::Brush(_)
                            )
                    )
            ),
            _ => false,
        }
    }
}

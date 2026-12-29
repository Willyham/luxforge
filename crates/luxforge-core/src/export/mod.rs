//! JPEG export: one saved entry's exact render written to a new file, never touching the original
//! or any existing file. The design is `docs/design/export.md`.
//!
//! - [`colour`] is the colour space an export writes: its last colour unit and its profile.
//! - [`metadata`] reads the original's supported EXIF fields once, when the source is prepared, and
//!   writes the export's own EXIF segment when Keep metadata is on.
//! - [`encode`] turns a rendered frame into a JPEG with its colour space's profile embedded, at a quality,
//!   chroma sampling and Optimise, streaming into any writer.
//! - [`limit`] finds the highest quality whose file fits a byte limit, for any format's encode.
//! - [`publish`] checks a destination, stages a temporary file beside it and publishes it without
//!   replacing anything.
//!
//! The job that freezes a target, renders it off the catalog owner and drives these three steps
//! lives with the owner's other jobs.

pub(crate) mod colour;
pub(crate) mod encode;
pub(crate) mod limit;
pub(crate) mod metadata;
pub(crate) mod presets;
pub(crate) mod publish;
pub(crate) mod settings;
pub(crate) mod tiff;
pub(crate) mod webp;

pub use metadata::{CaptureInfo, CaptureMetadata};

/// The accepted export quality (`docs/decisions.md`, export).
pub(crate) const QUALITY: u8 = 90;

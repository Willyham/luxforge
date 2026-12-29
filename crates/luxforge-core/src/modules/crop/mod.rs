//! Crop, exact transforms and fine straightening over one input stage.
//!
//! The geometry is separated from the module so the host, the module and the desktop share exactly
//! one implementation of the rotated box, coverage and fitting math.
pub(super) mod geometry;
pub(super) mod level;
mod module;
mod transform;

pub use module::{CROP_EFFECT, CropAspect};
pub(crate) use module::{CropModule, payload as crop_payload, transferred};
pub use transform::ORIENTATION_EFFECT;
pub(crate) use transform::stored_orientation;

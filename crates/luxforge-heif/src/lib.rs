//! Luxforge's one HEIC decoder: the system's. Luxforge ships no HEVC decoder of its own
//! (`docs/design/heic.md`), so [`decode`] calls ImageIO on macOS and the installed libheif on
//! Linux, and says which is missing. No other crate names either.
//!
//! Contract: the primary image's pixels as stored, before the turn, flip or crop the container
//! declares, as 8-bit RGBA codes in the image's own colour. No colour conversion is made. The
//! caller reads the container first and passes the size it declares, which bounds what is
//! allocated.
use std::fmt;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod system {
    pub(super) fn decode(_: &[u8], _: (u32, u32)) -> Result<super::Frame, super::Error> {
        Err(super::Error::NoDecoder(
            "Luxforge does not open HEIC photos on this system yet",
        ))
    }
}

/// A decoded image.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width × height × 4` bytes, row by row with no padding.
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The system has no HEIC decoder: what to install.
    NoDecoder(&'static str),
    /// The decoder refused the file or answered something this crate does not read.
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDecoder(reason) => out.write_str(reason),
            Self::Failed(reason) => out.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

/// Decode the primary image of the HEIC `bytes`, whose container declares `size` before any turn
/// or crop. The frame is no larger than that on either side; it is smaller only when the system
/// applied the container's crop itself.
pub fn decode(bytes: &[u8], size: (u32, u32)) -> Result<Frame, Error> {
    let frame = system::decode(bytes, size)?;
    if frame.width > size.0 || frame.height > size.1 {
        return Err(unexpected((frame.width, frame.height), size));
    }
    Ok(frame)
}

fn unexpected(decoded: (u32, u32), declared: (u32, u32)) -> Error {
    Error::Failed(format!(
        "the HEIC decoded to {}×{} pixels but declares {}×{}",
        decoded.0, decoded.1, declared.0, declared.1
    ))
}

//! A device file as `Read + Seek`, over ranged reads.
#![forbid(unsafe_code)]
use crate::{Device, DeviceFile, MAX_READ};
use std::io::{self, Read, Seek, SeekFrom};

/// A file on a device, read through [`Device::read`], for the header and preview readers that
/// take a `Read + Seek`. It keeps one window of the file: a read outside it asks the device for
/// the range wanted, or for [`DeviceReader::with_window`] bytes if that is more, so a reader
/// that takes a header a few bytes at a time asks the device once. Each read waits for the
/// device's thread, so a reader is used on a worker, never on a thread that must not wait.
///
/// A failed read is an [`io::Error`] carrying the [`crate::DeviceError`]
/// ([`crate::DeviceError::of`]). A device without part reads fails every read.
#[derive(Debug)]
pub struct DeviceReader {
    device: Device,
    path: String,
    length: u64,
    position: u64,
    window: usize,
    /// The bytes held, and where in the file they start.
    held: Vec<u8>,
    held_at: u64,
}

impl DeviceReader {
    /// How many bytes a read asks the device for at least, unless [`DeviceReader::with_window`]
    /// says otherwise.
    pub const WINDOW: usize = 128 * 1024;

    /// A reader at the start of `file`, whose length is the listing's.
    pub fn new(device: &Device, file: &DeviceFile) -> Self {
        Self {
            device: device.clone(),
            path: file.path.clone(),
            length: file.length,
            position: 0,
            window: Self::WINDOW,
            held: Vec::new(),
            held_at: 0,
        }
    }

    /// Ask the device for at least `bytes` a read, between 1 and [`MAX_READ`].
    pub fn with_window(mut self, bytes: usize) -> Self {
        self.window = bytes.clamp(1, MAX_READ);
        self
    }

    /// The file's length.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// The held bytes from the current position on, if it is inside the window.
    fn held_here(&self) -> Option<&[u8]> {
        let skip = usize::try_from(self.position.checked_sub(self.held_at)?).ok()?;
        self.held.get(skip..).filter(|rest| !rest.is_empty())
    }
}

impl Read for DeviceReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.length {
            return Ok(0);
        }
        if self.held_here().is_none() {
            let length = buffer.len().max(self.window).min(MAX_READ);
            self.held = self.device.read(&self.path, self.position, length).wait()?;
            self.held_at = self.position;
        }
        let Some(rest) = self.held_here() else {
            // The device has fewer bytes than the listing said.
            return Ok(0);
        };
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for DeviceReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a seek before the start of the file",
            )
        })?;
        Ok(self.position)
    }
}

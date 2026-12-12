//! A device file's bytes for the readers that take a file: positional reads answered from a few
//! ranges of the file kept in memory, each asked of the device through its queue.
//!
//! The header reader and the RAW crate's preview listing read a file a few bytes or a block at a
//! time, and each request of a device costs a round trip, so a read outside what is held asks for
//! the whole [`BLOCK`] it falls in, or for as much as the caller wants up to one range
//! ([`MAX_READ`]). What is held is bounded ([`HELD_BYTES`]), the least recently asked for going
//! first.
use super::queue::{DeviceQueue, ReadClass, Stop};
use crate::{Error, source::MAX_JPEG_BYTES};
use luxforge_devices::{DeviceError, MAX_READ};
use luxforge_raw::RandomAccess;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex, PoisonError},
};

/// The least a read outside what is held asks the device for: reads begin on its multiples.
const BLOCK: u64 = 256 * 1024;

/// The most bytes of one file held at once: two ranges.
const HELD_BYTES: usize = 2 * MAX_READ;

/// A range of the file as the device answered it.
struct Span {
    at: u64,
    bytes: Vec<u8>,
}

impl Span {
    /// The bytes from `offset` on, when the span holds that byte.
    fn from(&self, offset: u64) -> Option<&[u8]> {
        let skip = usize::try_from(offset.checked_sub(self.at)?).ok()?;
        self.bytes.get(skip..).filter(|rest| !rest.is_empty())
    }
}

#[derive(Default)]
struct Held {
    /// The ranges held, the most recently asked for last.
    spans: Vec<Span>,
    /// The first failure a read met, which the readers above report in their own words.
    failure: Option<DeviceError>,
}

/// Why a file's bytes could not be read.
#[derive(Debug)]
pub(crate) enum ReadFailure {
    /// The file on disk's own error, or a limit either kind of file passed.
    File(Error),
    /// The device's.
    Device(DeviceError),
}

/// One device file, read through its device's queue in `class`'s order for work `stop` cancels.
pub(crate) struct DeviceSource {
    queue: Arc<DeviceQueue>,
    path: String,
    length: u64,
    class: ReadClass,
    stop: Stop,
    held: Mutex<Held>,
}

impl DeviceSource {
    /// The file at `path` on `queue`'s device, whose length is the listing's.
    pub(crate) fn new(
        queue: Arc<DeviceQueue>,
        path: &str,
        length: u64,
        class: ReadClass,
        stop: Stop,
    ) -> Self {
        Self {
            queue,
            path: path.to_owned(),
            length,
            class,
            stop,
            held: Mutex::new(Held::default()),
        }
    }

    /// Ask the device for the file's first block, which every reader starts with: what tells a
    /// device that reads parts of files from one that does not.
    pub(crate) fn prime(&self) -> Result<(), DeviceError> {
        self.read(0, &mut [0]).map(drop)
    }

    /// The first failure a read of this file met, if any.
    pub(crate) fn failure(&self) -> Option<DeviceError> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failure
            .clone()
    }

    /// Up to `buf.len()` bytes at `offset`; 0 only at the file's end.
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, DeviceError> {
        if buf.is_empty() || offset >= self.length {
            return Ok(0);
        }
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let found = held
            .spans
            .iter()
            .position(|span| span.from(offset).is_some());
        let at = match found {
            Some(at) => at,
            None => {
                let start = offset - offset % BLOCK;
                let end = (offset + buf.len() as u64)
                    .max(start + BLOCK)
                    .min(self.length);
                let length = usize::try_from(end - start).map_or(MAX_READ, |n| n.min(MAX_READ));
                let bytes = match self
                    .queue
                    .read(&self.path, start, length, self.class, &self.stop)
                {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        held.failure.get_or_insert_with(|| error.clone());
                        return Err(error);
                    }
                };
                let mut total: usize = held.spans.iter().map(|span| span.bytes.len()).sum();
                while total + bytes.len() > HELD_BYTES && !held.spans.is_empty() {
                    total -= held.spans.remove(0).bytes.len();
                }
                held.spans.push(Span { at: start, bytes });
                held.spans.len() - 1
            }
        };
        // The span asked for now is the last to go.
        let span = held.spans.remove(at);
        let count = span.from(offset).map_or(0, |rest| {
            let count = rest.len().min(buf.len());
            buf[..count].copy_from_slice(&rest[..count]);
            count
        });
        held.spans.push(span);
        Ok(count)
    }

    /// The whole file, within the limit an original of its kind has on disk: one buffer of the file's length, filled a range at a time.
    pub(crate) fn read_all(&self) -> Result<Vec<u8>, ReadFailure> {
        let mut magic = [0_u8; 2];
        let _ = self.read(0, &mut magic).map_err(ReadFailure::Device)?;
        let limit = if magic == [0xff, 0xd8] {
            MAX_JPEG_BYTES
        } else {
            luxforge_raw::MAX_SOURCE_BYTES
        };
        let length = usize::try_from(self.length)
            .ok()
            .filter(|length| *length <= limit)
            .ok_or_else(|| ReadFailure::File(Error::resource_limit("encoded bytes")))?;
        let mut bytes = vec![0; length];
        let mut filled = 0;
        while filled < length {
            match self
                .read(filled as u64, &mut bytes[filled..])
                .map_err(ReadFailure::Device)?
            {
                0 => break,
                count => filled += count,
            }
        }
        bytes.truncate(filled);
        Ok(bytes)
    }
}

impl RandomAccess for DeviceSource {
    fn size(&self) -> io::Result<u64> {
        Ok(self.length)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read(offset, buf).map_err(io::Error::from)
    }
}

/// A file's bytes for the header and preview readers: an open file on disk, or a file on a
/// connected device. Neither `luxforge-raw`'s listing nor `luxforge-jpeg`'s decodes know which.
pub(crate) enum FileBytes {
    Disk(File),
    Device(DeviceSource),
}

impl RandomAccess for FileBytes {
    fn size(&self) -> io::Result<u64> {
        match self {
            Self::Disk(file) => RandomAccess::size(file),
            Self::Device(source) => source.size(),
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Disk(file) => RandomAccess::read_at(file, offset, buf),
            Self::Device(source) => source.read_at(offset, buf),
        }
    }
}

/// A [`RandomAccess`] source as `Read + Seek`, for the header reader.
pub(crate) struct Positioned<'a, R: RandomAccess> {
    source: &'a R,
    length: u64,
    position: u64,
}

impl<'a, R: RandomAccess> Positioned<'a, R> {
    /// A reader at the start of `source`, which is `length` bytes.
    pub(crate) fn new(source: &'a R, length: u64) -> Self {
        Self {
            source,
            length,
            position: 0,
        }
    }
}

impl<R: RandomAccess> Read for Positioned<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read_at(self.position, buffer)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: RandomAccess> Seek for Positioned<'_, R> {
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

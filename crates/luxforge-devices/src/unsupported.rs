//! Platforms with no backend for connected devices (Linux and Windows, for now): there are never
//! any devices, and every request fails [`DeviceError::Unsupported`].
#![forbid(unsafe_code)]
use crate::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, Listing,
    service::{Backend, FileFacts, Session},
};
use std::{path::Path, sync::mpsc::SyncSender};

pub(crate) struct Unsupported;

impl Backend for Unsupported {
    fn supported(&self) -> bool {
        false
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        Vec::new()
    }

    fn subscribe(&self, _events: SyncSender<DeviceEvent>) {}

    fn session(&self, _device: &DeviceId) -> Box<dyn Session> {
        Box::new(NoSession)
    }
}

struct NoSession;

impl Session for NoSession {
    fn list(&mut self) -> Result<Listing, DeviceError> {
        Err(DeviceError::Unsupported)
    }

    fn facts(&mut self, _path: &str) -> Result<FileFacts, DeviceError> {
        Err(DeviceError::Unsupported)
    }

    fn read(&mut self, _path: &str, _offset: u64, _length: usize) -> Result<Vec<u8>, DeviceError> {
        Err(DeviceError::Unsupported)
    }

    fn thumbnail(&mut self, _path: &str) -> Result<Vec<u8>, DeviceError> {
        Err(DeviceError::Unsupported)
    }

    fn download(
        &mut self,
        _path: &str,
        _to: &Path,
        _progress: &mut dyn FnMut(u64, u64),
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(), DeviceError> {
        Err(DeviceError::Unsupported)
    }
}

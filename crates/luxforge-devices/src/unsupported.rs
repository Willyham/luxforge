//! Platforms without a device backend yet (Linux, Windows): no device is ever reported.
#![forbid(unsafe_code)]

use crate::registry::Registry;
use std::sync::Arc;

pub(crate) const SUPPORTED: bool = false;

pub(crate) struct Backend;

impl Backend {
    pub(crate) fn start(_registry: &Arc<Registry>) -> Self {
        Backend
    }
}

pub(crate) fn serve_main_thread<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    work()
}

pub(crate) fn main_thread_delay(_limit: std::time::Duration) -> Option<std::time::Duration> {
    None
}

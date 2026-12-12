//! What a device's thread and the main thread share about one device: whether its catalog is
//! complete, whether it is locked or gone, and the answers the thread is waiting for. Plain Rust,
//! no platform calls.
#![forbid(unsafe_code)]

use crate::DeviceError;
use std::{
    any::Any,
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

type Answer = Result<Box<dyn Any + Send>, DeviceError>;

/// Where the device's content catalog stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Catalog {
    /// The session is opening or the catalog is still arriving.
    Opening,
    /// The catalog is complete.
    Complete,
    /// The session could not be opened, or closed.
    Failed(DeviceError),
}

struct State {
    catalog: Catalog,
    gone: bool,
    next: u64,
    waiting: HashMap<u64, SyncSender<Answer>>,
}

pub(crate) struct Link {
    state: Mutex<State>,
    changed: Condvar,
    pub(crate) part_reads: AtomicBool,
    pub(crate) locked: AtomicBool,
}

impl Link {
    pub(crate) fn new(locked: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                catalog: Catalog::Opening,
                gone: false,
                next: 0,
                waiting: HashMap::new(),
            }),
            changed: Condvar::new(),
            // ImageCaptureCore does not report the capability: a device is taken to answer part
            // reads until one is refused as unsupported.
            part_reads: AtomicBool::new(true),
            locked: AtomicBool::new(locked),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_catalog(&self, catalog: Catalog) {
        self.lock().catalog = catalog;
        self.changed.notify_all();
    }

    pub(crate) fn locked(&self) -> bool {
        self.locked.load(Ordering::SeqCst)
    }

    /// Wait until the catalog is complete, at most `timeout`.
    pub(crate) fn wait_for_catalog(&self, timeout: Duration) -> Result<(), DeviceError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if state.gone {
                return Err(DeviceError::Unavailable);
            }
            if self.locked() {
                return Err(DeviceError::Locked);
            }
            match &state.catalog {
                Catalog::Complete => return Ok(()),
                Catalog::Failed(error) => return Err(error.clone()),
                Catalog::Opening => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(DeviceError::Platform(
                    "the device's listing did not complete".into(),
                ));
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Mark the device gone: every answer waited for, and every later request, is
    /// [`DeviceError::Unavailable`].
    pub(crate) fn sever(&self) {
        let waiting: Vec<SyncSender<Answer>> = {
            let mut state = self.lock();
            state.gone = true;
            state.waiting.drain().map(|(_, sender)| sender).collect()
        };
        for sender in waiting {
            let _ = sender.try_send(Err(DeviceError::Unavailable));
        }
        self.changed.notify_all();
    }

    /// Register an answer to wait for, and the responder that gives it.
    pub(crate) fn expect(self: &Arc<Self>) -> Result<(Responder, Waiter), DeviceError> {
        let (sender, receiver) = sync_channel(1);
        let mut state = self.lock();
        if state.gone {
            return Err(DeviceError::Unavailable);
        }
        let key = state.next;
        state.next += 1;
        state.waiting.insert(key, sender);
        Ok((
            Responder {
                link: self.clone(),
                key,
                sent: false,
            },
            Waiter {
                link: self.clone(),
                key,
                receiver,
            },
        ))
    }

    fn answer(&self, key: u64, answer: Answer) {
        let sender = self.lock().waiting.remove(&key);
        if let Some(sender) = sender {
            let _ = sender.try_send(answer);
        }
    }
}

/// Gives one answer, from any thread. Dropped without answering, it answers
/// [`DeviceError::Unavailable`], so no waiter is left waiting.
pub(crate) struct Responder {
    link: Arc<Link>,
    key: u64,
    sent: bool,
}

impl Responder {
    pub(crate) fn send<T: Send + 'static>(mut self, answer: Result<T, DeviceError>) {
        self.sent = true;
        self.link.answer(
            self.key,
            answer.map(|value| Box::new(value) as Box<dyn Any + Send>),
        );
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if !self.sent {
            self.link.answer(self.key, Err(DeviceError::Unavailable));
        }
    }
}

/// The device thread's half: waits for one answer.
pub(crate) struct Waiter {
    link: Arc<Link>,
    key: u64,
    receiver: Receiver<Answer>,
}

impl Waiter {
    /// The answer, or `None` if none came within `timeout`.
    pub(crate) fn wait<T: 'static>(&self, timeout: Duration) -> Option<Result<T, DeviceError>> {
        match self.receiver.recv_timeout(timeout) {
            Ok(answer) => Some(answer.and_then(|value| {
                value
                    .downcast::<T>()
                    .map(|value| *value)
                    .map_err(|_| DeviceError::Platform("an answer of the wrong type".into()))
            })),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Err(DeviceError::Unavailable)),
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.link.lock().waiting.remove(&self.key);
    }
}

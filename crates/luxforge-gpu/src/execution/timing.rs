//! When the GPU finished a GPU frame, as far as the interface can learn it without waiting.
//!
//! Iced's compositor creates its device with no optional features, so the device the surface
//! receives has no timestamp queries on any adapter. wgpu 27 runs a
//! `Queue::on_submitted_work_done` callback from the maintenance of the first `queue.submit`,
//! `device.poll` or `instance.poll_all` that finds the work complete: wgpu-core's `Queue::submit`
//! ends with a non-blocking `Device::maintain` that fires every completed submission's callbacks,
//! and on Metal the fence's completed value is set by each command buffer's completion handler.
//! Iced submits every frame it draws, and every update draws a frame, so a pass's callback runs on
//! the interface thread at the first frame submitted after the GPU finished it — usually the same
//! frame's own submit, after the rest of the window is encoded — or on the retirement worker's
//! nonblocking poll while something retires. Nothing waits for it.
//!
//! A pass's figure is therefore the time from when the stage began preparing it to when the
//! interface learned it was complete: the preparation, the GPU's execution and any wait for the
//! next submit, which while frames keep coming is at most one frame. The slot keeps the newest one
//! reported. It is evidence, an upper bound on when the GPU finished, and not the status bar's
//! figure: measured on the M4, the wait for the next submit is most of it (the design's "Labels and
//! overlays during motion").
//!
//! A gesture's passes are looked at sooner: the retirement worker is handed an empty retirement
//! behind each, so it polls every 2 ms until the GPU has done it, and nothing polls between
//! gestures. From those the clock keeps what a pass took on its own ([`PassClock::own`]): since the
//! pass before it was done, when that is later than its own start, so a pass that waited behind a
//! slow one is not charged with it. That is what a drag's pace is read from.
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

/// The newest completed pass a slot has heard of, shared with the callbacks of its passes.
#[derive(Default)]
pub struct PassClock {
    /// The pass and its figure in microseconds.
    done: Mutex<Option<(u64, u64)>>,
    /// The newest pass complete, when, and what it took on its own, in microseconds.
    own: Mutex<Option<(u64, Instant, u64)>>,
}

impl PassClock {
    /// Ask the queue to report pass `pass`, prepared since `started`, once the GPU has finished
    /// every submission so far. Call it right after the pass's own submit.
    pub fn follow(self: &Arc<Self>, queue: &wgpu::Queue, pass: u64, started: Instant) {
        let clock = Arc::clone(self);
        queue.on_submitted_work_done(move || {
            clock.resolve(pass, started.elapsed().as_micros() as u64);
            clock.finished(pass, started, Instant::now());
        });
    }

    /// Record pass `pass` complete after `us`, unless a newer pass was reported already.
    fn resolve(&self, pass: u64, us: u64) {
        let mut done = self.done.lock().expect("pass clock lock");
        if done.is_none_or(|(newest, _)| pass > newest) {
            *done = Some((pass, us));
        }
    }

    /// Record that pass `pass`, prepared since `started`, was complete at `now`, unless a newer one
    /// was already.
    fn finished(&self, pass: u64, started: Instant, now: Instant) {
        let mut own = self.own.lock().expect("pass clock lock");
        let since = match *own {
            Some((newest, _, _)) if newest >= pass => return,
            Some((_, before, _)) => started.max(before),
            None => started,
        };
        let took = now.saturating_duration_since(since).as_micros() as u64;
        *own = Some((pass, now, took));
    }

    /// The newest completed pass and what it took on its own, in microseconds: since it was
    /// prepared, or since the pass before it was complete if that is later. `None` before any.
    pub fn own(&self) -> Option<(u64, u64)> {
        let own = self.own.lock().expect("pass clock lock");
        own.map(|(pass, _, took)| (pass, took))
    }

    /// The newest completed pass's figure in microseconds, `None` before any is reported.
    pub fn figure(&self) -> Option<u64> {
        self.done.lock().expect("pass clock lock").map(|(_, us)| us)
    }

    /// The newest completed pass, `None` before any is reported.
    #[cfg(any(test, feature = "qualification"))]
    pub fn newest(&self) -> Option<u64> {
        self.done
            .lock()
            .expect("pass clock lock")
            .map(|(pass, _)| pass)
    }
}

#[cfg(test)]
mod tests {
    use super::PassClock;
    use std::time::{Duration, Instant};

    /// A pass takes its own time from when the one before it was done, not the wait behind it, and
    /// an older pass reported late changes nothing.
    #[test]
    fn a_pass_is_not_charged_with_the_one_before_it() {
        let clock = PassClock::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert_eq!(clock.own(), None);
        clock.finished(1, at(0), at(300));
        assert_eq!(clock.own(), Some((1, 300_000)));
        // Prepared while the first ran.
        clock.finished(2, at(20), at(310));
        assert_eq!(clock.own(), Some((2, 10_000)));
        // Prepared after the queue was empty.
        clock.finished(3, at(500), at(504));
        assert_eq!(clock.own(), Some((3, 4_000)));
        clock.finished(2, at(20), at(900));
        assert_eq!(clock.own(), Some((3, 4_000)));
    }
}

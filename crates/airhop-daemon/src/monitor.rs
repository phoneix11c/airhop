//! Link monitor: turns changes of an "is the source adapter up?" probe into state-machine events.
//! Polling keeps it identical on every platform.

use airhop_core::state::Event;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    thread,
    time::Duration,
};

pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Emits `SourceDown` / `SourceUp` on every transition of `probe`.
/// Returns when `stop` is set or the receiver is dropped.
pub fn watch_with(probe: impl Fn() -> bool, tx: Sender<Event>, stop: &AtomicBool, interval: Duration) {
    let mut was_up = probe();
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(interval);
        let up = probe();
        if up != was_up {
            let ev = if up { Event::SourceUp } else { Event::SourceDown };
            if tx.send(ev).is_err() {
                return;
            }
            was_up = up;
        }
    }
}

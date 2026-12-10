//! Link monitor for the selected source adapter. Polls sysfs; a netlink
//! listener can replace this later without changing the interface.

use super::adapters::link_up;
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

/// An adapter that disappears entirely (e.g. VPN torn down) reads as down.
pub fn watch_link(adapter: String, tx: Sender<Event>, stop: &AtomicBool) {
    watch_with(|| link_up(&adapter), tx, stop, POLL_INTERVAL);
}

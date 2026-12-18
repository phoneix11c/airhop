//! Link monitor for the selected source adapter. Polls sysfs; a netlink
//! listener can replace this later without changing the interface.

use super::adapters::link_up;
use airhop_core::state::Event;
use std::sync::{atomic::AtomicBool, mpsc::Sender};

pub use crate::monitor::{watch_with, POLL_INTERVAL};

/// An adapter that disappears entirely (e.g. VPN torn down) reads as down.
pub fn watch_link(adapter: String, tx: Sender<Event>, stop: &AtomicBool) {
    watch_with(|| link_up(&adapter), tx, stop, POLL_INTERVAL);
}

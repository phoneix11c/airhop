//! The Windows side of the service: adapters, the hotspot (Mobile Hotspot + firewall kill switch),
//! the named-pipe server and the Windows-service wrapper.

pub mod adapters;
pub mod backend;
pub mod pipe;
pub mod statedir;
pub mod svc;
pub mod wfp;

pub use statedir::prepare_state_dir;

use std::cell::Cell;
use windows::Win32::System::{
    Com::CoIncrementMTAUsage,
    WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
};

thread_local! {
    static READY: Cell<bool> = const { Cell::new(false) };
}

/// WinRT and COM must be set up on every thread that uses them. Safe to call repeatedly.
///
/// The process also holds the multi-threaded apartment open for its whole life. Without that, Windows
/// tears the apartment down when the last thread using it ends (every hotspot start runs on a new thread),
/// and the WinRT objects the `windows` crate caches then dangle: the next start crashes.
pub fn init_thread() {
    static KEEP_ALIVE: std::sync::Once = std::sync::Once::new();
    KEEP_ALIVE.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() }; // never released on purpose
    });
    READY.with(|r| {
        if !r.get() {
            // fails harmlessly if the thread was already set up another way
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            r.set(true);
        }
    });
}

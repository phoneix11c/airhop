//! The Windows side of the service: adapters, the hotspot (Mobile Hotspot + Internet Connection Sharing),
//! the named-pipe server and the Windows-service wrapper.

pub mod adapters;
pub mod backend;
pub mod pipe;
pub mod svc;
pub mod wfp;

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

/// `%ProgramData%\Airhop`: device history and the remembered start-at-boot hotspot (with its password).
pub fn state_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into())).join("Airhop")
}

/// Creates the state directory and restricts it to SYSTEM and Administrators (the password is stored there).
pub fn prepare_state_dir() -> Option<std::path::PathBuf> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let ok = std::process::Command::new("icacls")
        .arg(&dir)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    // never keep a password in a directory we could not lock down
    ok.then_some(dir)
}

//! Shared logic for Airhop: adapter model, hotspot config, state machine, IPC protocol.
//! No OS-specific code lives here; platform backends implement [`backend::Backend`].

pub mod adapter;
pub mod args;
pub mod backend;
#[cfg(unix)]
pub mod client;
pub mod config;
pub mod device;
pub mod ipc;
pub mod state;

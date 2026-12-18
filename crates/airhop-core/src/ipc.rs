use crate::{adapter::Adapter, config::HotspotConfig, device::Device, state::HotspotState};
use serde::{Deserialize, Serialize};

/// Wire protocol: one JSON object per line over a local socket.
/// GUI/CLI -> daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// Read-only; open to every local user.
    ListAdapters,
    /// Read-only; open to every local user.
    GetStatus,
    /// Requires authorisation (polkit / root).
    Start(HotspotConfig),
    /// Requires authorisation (polkit / root). Idempotent.
    Stop,
    /// Every device the hotspot knows: connected now, and seen before (history). Requires
    /// authorisation (device names and addresses are not for every local user).
    ListDevices,
    /// Switch internet access on or off for one device (by MAC). Requires authorisation.
    /// Remembered across sessions, and works while the hotspot is stopped.
    SetDeviceBlocked { mac: String, blocked: bool },
    /// Give a device a name of your own, or `None` to go back to the automatic name.
    RenameDevice { mac: String, name: Option<String> },
    /// Remove a device that is not connected from the history.
    ForgetDevice { mac: String },
    /// Stop starting the hotspot at boot (does not stop a running hotspot). Requires authorisation.
    /// Starting at boot is switched on by starting a hotspot whose config has `autostart` set.
    DisableAutostart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub state: HotspotState,
    pub ssid: Option<String>,
    pub source_adapter: Option<String>,
    /// Latest human-readable event or failure reason.
    pub message: Option<String>,
    /// Stable information about the running session, e.g. which channel is used and why.
    pub notice: Option<String>,
}

impl StatusInfo {
    pub fn stopped() -> Self {
        Self { state: HotspotState::Stopped, ssid: None, source_adapter: None, message: None, notice: None }
    }
}

/// daemon -> GUI/CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Adapters(Vec<Adapter>),
    Status(StatusInfo),
    Devices(Vec<Device>),
    Ok,
    Error(String),
}

/// Default local socket path on Linux (the daemon is the only privileged component).
pub const LINUX_SOCKET_PATH: &str = "/run/airhop/airhop.sock";

/// Default local named pipe on Windows (the service is the only privileged component).
pub const WINDOWS_PIPE_PATH: &str = r"\\.\pipe\airhop";

/// Largest accepted request line; protects the root daemon from unbounded input.
pub const MAX_LINE: u64 = 64 * 1024;

pub const POLKIT_ACTION: &str = "org.airhop.control";

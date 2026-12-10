use crate::{adapter::Adapter, config::HotspotConfig, state::HotspotState};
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub state: HotspotState,
    pub ssid: Option<String>,
    pub source_adapter: Option<String>,
    /// Latest human-readable event or failure reason.
    pub message: Option<String>,
}

impl StatusInfo {
    pub fn stopped() -> Self {
        Self { state: HotspotState::Stopped, ssid: None, source_adapter: None, message: None }
    }
}

/// daemon -> GUI/CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Adapters(Vec<Adapter>),
    Status(StatusInfo),
    Ok,
    Error(String),
}

/// Default local socket path on Linux (the daemon is the only privileged component).
pub const LINUX_SOCKET_PATH: &str = "/run/airhop/airhop.sock";

/// Largest accepted request line; protects the root daemon from unbounded input.
pub const MAX_LINE: u64 = 64 * 1024;

pub const POLKIT_ACTION: &str = "org.airhop.control";

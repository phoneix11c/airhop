use crate::{adapter::Adapter, config::HotspotConfig};

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("not supported on this platform: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

/// Implemented once per OS (Linux, Windows, macOS).
pub trait Backend {
    fn list_adapters(&self) -> Result<Vec<Adapter>, BackendError>;
    fn start_ap(&mut self, cfg: &HotspotConfig) -> Result<(), BackendError>;
    fn stop_ap(&mut self) -> Result<(), BackendError>;
    /// Forward client traffic only through `adapter`; never fall back to another.
    fn route_via(&mut self, adapter: &str) -> Result<(), BackendError>;
    /// Kill switch: drop all client traffic while keeping the AP up.
    fn block_traffic(&mut self) -> Result<(), BackendError>;
    fn unblock_traffic(&mut self) -> Result<(), BackendError>;
}

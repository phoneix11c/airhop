use crate::{adapter::Adapter, config::HotspotConfig, device::LiveDevice};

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
    /// False while the hotspot should still wait before starting (e.g. the Wi-Fi card is not connected
    /// yet and one card can only use one channel). Used when starting at boot.
    fn ready_to_start(&self, _cfg: &HotspotConfig) -> bool {
        true
    }
    /// Short description of how the running hotspot was set up (e.g. the channel in use).
    fn notice(&self) -> Option<String> {
        None
    }
    /// Devices connected right now.
    fn list_devices(&mut self) -> Result<Vec<LiveDevice>, BackendError> {
        Ok(vec![])
    }
    /// Cut (or restore) one device's internet access without disconnecting it.
    fn set_device_blocked(&mut self, _mac: &str, _blocked: bool) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("per-device control".into()))
    }
}

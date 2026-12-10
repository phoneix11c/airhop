use serde::{Deserialize, Serialize};

/// A device connected to the hotspot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Lower-case `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    pub ip: Option<String>,
    /// Name the device announced over DHCP, if any.
    pub hostname: Option<String>,
    pub signal_dbm: Option<i32>,
    /// Bytes the device sent through the hotspot (its uploads).
    pub rx_bytes: u64,
    /// Bytes sent to the device (its downloads).
    pub tx_bytes: u64,
    pub connected_secs: u64,
    /// Internet access switched off for this device.
    pub blocked: bool,
}

/// Strict `aa:bb:cc:dd:ee:ff` check. MACs end up in firewall rules of a root process.
pub fn valid_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_validation() {
        assert!(valid_mac("aa:bb:cc:dd:ee:0f"));
        assert!(valid_mac("AA:BB:CC:DD:EE:0F"));
        assert!(!valid_mac("aa:bb:cc:dd:ee"));
        assert!(!valid_mac("aa:bb:cc:dd:ee:gg"));
        assert!(!valid_mac("aa:bb:cc:dd:ee:0f; drop"));
        assert!(!valid_mac(""));
    }
}

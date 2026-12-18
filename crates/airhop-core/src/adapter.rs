use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterKind {
    Wifi,
    Ethernet,
    Vpn,
    Cellular,
    Virtual,
    Other,
}

/// A network interface that can be chosen as the internet source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    /// OS interface name, e.g. `wlp0s20f3`, `tun0`.
    pub name: String,
    pub kind: AdapterKind,
    pub link_up: bool,
    pub has_ipv4: bool,
    /// Whether this adapter can host an access point (Wi-Fi only).
    pub supports_ap: bool,
    /// A clearer name to show people when the system name says little (Windows calls many VPN adapters
    /// "Local Area Connection 2"). `name` stays the identifier.
    #[serde(default)]
    pub label: Option<String>,
}

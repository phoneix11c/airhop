use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Band {
    Ghz2_4,
    Ghz5,
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Security {
    #[default]
    Wpa2,
    Wpa3,
    Wpa2Wpa3,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HotspotConfig {
    pub ssid: String,
    pub password: String,
    /// Interface whose traffic (and only its traffic) is shared.
    pub source_adapter: String,
    /// Wi-Fi interface used to host the access point.
    pub ap_adapter: String,
    pub band: Band,
    /// `None` = automatic (forced to the source channel when sharing over the same card).
    pub channel: Option<u32>,
    pub security: Security,
    pub hidden: bool,
    pub max_clients: Option<u32>,
    /// Two-letter regulatory country code; `None` = read it from the system.
    pub country_code: Option<String>,
    /// DNS servers handed to clients. Empty = defaults (Cloudflare, Quad9).
    pub dns_servers: Vec<String>,
    /// Start this hotspot again after the computer boots (the service remembers these settings).
    #[serde(default)]
    pub autostart: bool,
}

impl std::fmt::Debug for HotspotConfig {
    // Never print the password (logs, panics, test output).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotspotConfig")
            .field("ssid", &self.ssid)
            .field("password", &"<redacted>")
            .field("source_adapter", &self.source_adapter)
            .field("ap_adapter", &self.ap_adapter)
            .finish_non_exhaustive()
    }
}

#[cfg(not(windows))]
pub fn valid_iface(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 15
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Windows adapter names are free text ("Wi-Fi", "Local Area Connection 2", "Ethernet (VPN)"). They only
/// ever go to Windows APIs, never to a command line, but keep them tame anyway.
#[cfg(windows)]
pub fn valid_iface(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 64
        && s.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '(' | ')' | '#' | '*'))
}

impl HotspotConfig {
    /// Everything here ends up in config files or command lines of a root process,
    /// so reject anything unexpected up front.
    pub fn validate(&self) -> Result<(), String> {
        if self.ssid.is_empty() || self.ssid.len() > 32 {
            return Err("SSID must be 1-32 bytes".into());
        }
        if self.ssid.chars().any(|c| c.is_control()) {
            return Err("SSID must not contain control characters".into());
        }
        let n = self.password.len();
        if !(8..=63).contains(&n) || !self.password.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err("password must be 8-63 printable ASCII characters".into());
        }
        if !valid_iface(&self.source_adapter) || !valid_iface(&self.ap_adapter) {
            return Err("invalid interface name".into());
        }
        if let Some(c) = &self.country_code {
            if c.len() != 2 || !c.chars().all(|c| c.is_ascii_uppercase()) {
                return Err("country code must be two uppercase letters".into());
            }
        }
        if let Some(ch) = self.channel {
            if !(1..=196).contains(&ch) {
                return Err("invalid channel".into());
            }
            match self.band {
                Band::Ghz2_4 if ch > 14 => return Err("channel is not a 2.4 GHz channel (use 1-14)".into()),
                Band::Ghz5 if ch <= 14 => return Err("channel is not a 5 GHz channel (use 32 or higher)".into()),
                _ => {}
            }
        }
        if self.max_clients == Some(0) {
            return Err("max clients must be at least 1".into());
        }
        for d in &self.dns_servers {
            if d.parse::<std::net::Ipv4Addr>().is_err() {
                return Err(format!("invalid DNS server: {d}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> HotspotConfig {
        HotspotConfig {
            ssid: "Airhop".into(),
            password: "supersecret".into(),
            source_adapter: "tun0".into(),
            ap_adapter: "wlp0s20f3".into(),
            band: Band::Auto,
            channel: None,
            security: Security::Wpa2,
            hidden: false,
            max_clients: None,
            country_code: None,
            dns_servers: vec![],
            autostart: false,
        }
    }

    #[test]
    fn config_without_autostart_still_loads() {
        // settings written by an older version have no `autostart` field
        let mut v = serde_json::to_value(ok()).unwrap();
        v.as_object_mut().unwrap().remove("autostart");
        let c: HotspotConfig = serde_json::from_value(v).unwrap();
        assert!(!c.autostart);
    }

    #[test]
    fn accepts_valid() {
        assert!(ok().validate().is_ok());
    }

    #[test]
    fn channel_must_match_band() {
        let mut c = ok();
        c.band = Band::Ghz5;
        c.channel = Some(6);
        assert!(c.validate().is_err());
        c.channel = Some(36);
        assert!(c.validate().is_ok());
        c.band = Band::Ghz2_4;
        assert!(c.validate().is_err());
        c.channel = Some(11);
        assert!(c.validate().is_ok());
        c.band = Band::Auto;
        c.channel = Some(149);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn rejects_bad_input() {
        let mut c = ok();
        c.password = "short".into();
        assert!(c.validate().is_err());
        let mut c = ok();
        c.password = "line\nbreak-password".into();
        assert!(c.validate().is_err());
        let mut c = ok();
        c.source_adapter = "tun0; rm -rf /".into();
        assert!(c.validate().is_err());
        let mut c = ok();
        c.ssid = "a".repeat(33);
        assert!(c.validate().is_err());
        let mut c = ok();
        c.dns_servers = vec!["1.1.1.1\nport=53".into()];
        assert!(c.validate().is_err());
    }
}


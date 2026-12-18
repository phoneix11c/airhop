use serde::{Deserialize, Serialize};

/// What the access point reports about a device that is connected right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LiveDevice {
    /// Lower-case `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    pub ip: Option<String>,
    /// Name the device announced over DHCP, if any.
    pub hostname: Option<String>,
    /// DHCP vendor class (e.g. `android-dhcp-14`, `MSFT 5.0`), if the device sent one.
    pub vendor_class: Option<String>,
    pub signal_dbm: Option<i32>,
    /// Bytes the device sent through the hotspot during this connection (its uploads).
    pub rx_bytes: u64,
    /// Bytes sent to the device during this connection (its downloads).
    pub tx_bytes: u64,
    pub connected_secs: u64,
}

/// A device the hotspot knows, connected now or seen before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Device {
    pub mac: String,
    pub online: bool,
    pub ip: Option<String>,
    pub hostname: Option<String>,
    /// Name chosen by the user.
    pub custom_name: Option<String>,
    /// Maker looked up from the MAC address (not available for private addresses).
    pub vendor: Option<String>,
    /// Operating system guessed from the DHCP vendor class, e.g. "Android".
    pub os_hint: Option<String>,
    /// The address is randomised (a "private" Wi-Fi address), so it says nothing about the maker.
    pub private_mac: bool,
    pub signal_dbm: Option<i32>,
    /// This connection (0 when offline).
    pub session_rx: u64,
    pub session_tx: u64,
    /// All connections, ever.
    pub total_rx: u64,
    pub total_tx: u64,
    pub connected_secs: u64,
    /// Unix seconds.
    pub first_seen: u64,
    pub last_seen: u64,
    /// Internet access switched off for this device (remembered across sessions).
    pub blocked: bool,
}

impl Device {
    /// The best name we have: your name, then the device's own, then the maker/OS, then a fallback.
    pub fn display_name(&self) -> String {
        if let Some(n) = self.custom_name.as_deref().filter(|n| !n.trim().is_empty()) {
            return n.to_string();
        }
        if let Some(n) = self.hostname.as_deref().filter(|n| is_real_name(n)) {
            return n.to_string();
        }
        match (self.vendor.as_deref().map(short_vendor), self.os_hint.as_deref()) {
            (Some(v), Some(os)) => format!("{v} {os} device"),
            (Some(v), None) => format!("{v} device"),
            (None, Some(os)) => format!("{os} device"),
            (None, None) if self.private_mac => "Device with private address".into(),
            (None, None) => "Unknown device".into(),
        }
    }
}

/// False for an empty name and for the placeholder "Unknown" that some systems (Windows) report when they
/// could not find out a device's name.
pub fn is_real_name(n: &str) -> bool {
    let n = n.trim();
    !n.is_empty() && !n.eq_ignore_ascii_case("unknown")
}

/// Strict `aa:bb:cc:dd:ee:ff` check. MACs end up in firewall rules of a root process.
pub fn valid_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Phones and laptops often use a random ("locally administered") address per network.
pub fn is_private_mac(mac: &str) -> bool {
    u8::from_str_radix(mac.get(0..2).unwrap_or("00"), 16).map(|b| b & 0x02 != 0).unwrap_or(false)
}

/// "Apple, Inc." -> "Apple", "Samsung Electronics Co.,Ltd" -> "Samsung Electronics".
pub fn short_vendor(name: &str) -> String {
    let first = name.split(',').next().unwrap_or(name).trim();
    let mut words: Vec<&str> = first.split_whitespace().collect();
    const SUFFIX: [&str; 12] = ["inc", "inc.", "co", "co.", "ltd", "ltd.", "corp", "corp.", "corporation", "gmbh", "llc", "limited"];
    while words.len() > 1 && words.last().is_some_and(|w| SUFFIX.contains(&w.to_lowercase().as_str())) {
        words.pop();
    }
    words.join(" ")
}

/// A rough operating-system guess from the DHCP vendor class.
pub fn os_from_vendor_class(vc: &str) -> Option<&'static str> {
    let l = vc.to_lowercase();
    if l.starts_with("android-dhcp") {
        Some("Android")
    } else if l.starts_with("msft") {
        Some("Windows")
    } else if l.starts_with("dhcpcd") || l.starts_with("udhcp") || l.starts_with("linux") {
        Some("Linux")
    } else {
        None
    }
}

/// A name typed by the user: trimmed, 1-40 characters, no control characters.
pub fn clean_name(s: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("The name cannot be empty.".into());
    }
    if t.chars().count() > 40 {
        return Err("The name can be at most 40 characters.".into());
    }
    if t.chars().any(|c| c.is_control()) {
        return Err("The name cannot contain control characters.".into());
    }
    Ok(t.to_string())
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

    #[test]
    fn placeholder_names_are_not_names() {
        let mut d = Device { mac: "8e:3d:82:95:86:e3".into(), private_mac: true, hostname: Some("Unknown".into()), ..Default::default() };
        assert_eq!(d.display_name(), "Device with private address");
        d.hostname = Some("OG-iPhone".into());
        assert_eq!(d.display_name(), "OG-iPhone");
        assert!(!is_real_name("  "));
    }

    #[test]
    fn private_mac_detection() {
        assert!(is_private_mac("02:00:00:00:00:00"));
        assert!(is_private_mac("da:a1:19:00:00:00")); // 0xda has the locally-administered bit
        assert!(!is_private_mac("44:9b:c1:49:06:bc")); // 0x44: universal
        assert!(!is_private_mac(""));
    }

    #[test]
    fn vendor_shortening_and_os() {
        assert_eq!(short_vendor("Apple, Inc."), "Apple");
        assert_eq!(short_vendor("Samsung Electronics Co.,Ltd"), "Samsung Electronics");
        assert_eq!(short_vendor("Cisco Systems, Inc"), "Cisco Systems");
        assert_eq!(short_vendor("Intel Corporate"), "Intel Corporate");
        assert_eq!(os_from_vendor_class("android-dhcp-14"), Some("Android"));
        assert_eq!(os_from_vendor_class("MSFT 5.0"), Some("Windows"));
        assert_eq!(os_from_vendor_class("something"), None);
    }

    #[test]
    fn display_name_priority() {
        let mut d = Device { mac: "02:00:00:00:00:01".into(), private_mac: true, ..Default::default() };
        assert_eq!(d.display_name(), "Device with private address");
        d.private_mac = false;
        assert_eq!(d.display_name(), "Unknown device");
        d.os_hint = Some("Android".into());
        assert_eq!(d.display_name(), "Android device");
        d.vendor = Some("Samsung Electronics Co.,Ltd".into());
        assert_eq!(d.display_name(), "Samsung Electronics Android device");
        d.hostname = Some("Pixel-8".into());
        assert_eq!(d.display_name(), "Pixel-8");
        d.custom_name = Some("Dad's phone".into());
        assert_eq!(d.display_name(), "Dad's phone");
        d.custom_name = Some("   ".into()); // blank custom name is ignored
        assert_eq!(d.display_name(), "Pixel-8");
    }

    #[test]
    fn name_cleaning() {
        assert_eq!(clean_name("  Dad's phone ").unwrap(), "Dad's phone");
        assert!(clean_name("   ").is_err());
        assert!(clean_name(&"x".repeat(41)).is_err());
        assert!(clean_name("a\nb").is_err());
    }
}

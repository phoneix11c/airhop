//! Turns what the user typed into a hotspot config, and formats data for display.
//! Pure functions, so they are unit-tested without a window.

use airhop_core::{
    config::{Band, HotspotConfig, Security},
    device::Device,
};
use std::net::Ipv4Addr;

/// Raw values of the form fields (indexes refer to the option lists in `main.slint`).
#[derive(Debug, Clone, Default)]
pub struct Form {
    pub ssid: String,
    pub password: String,
    pub security_index: i32,
    pub band_index: i32,
    pub channel: String,
    pub hidden: bool,
    pub max_clients: String,
    pub dns_index: i32,
    pub custom_dns: String,
}

/// DNS presets, in the order shown in the dropdown (index 3 is "Custom").
const DNS_ADGUARD: [&str; 2] = ["94.140.14.14", "94.140.15.15"];
const DNS_CLOUDFLARE_MALWARE: [&str; 2] = ["1.1.1.2", "1.0.0.2"];

pub fn dns_servers(index: i32, custom: &str) -> Result<Vec<String>, String> {
    match index {
        1 => Ok(DNS_ADGUARD.map(String::from).to_vec()),
        2 => Ok(DNS_CLOUDFLARE_MALWARE.map(String::from).to_vec()),
        3 => {
            let list: Vec<&str> = custom.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
            if list.is_empty() {
                return Err("Enter at least one DNS server, or choose another DNS option.".into());
            }
            if list.len() > 4 {
                return Err("Use at most 4 DNS servers.".into());
            }
            for d in &list {
                if d.parse::<Ipv4Addr>().is_err() {
                    return Err(format!("“{d}” is not a valid IPv4 DNS server address."));
                }
            }
            Ok(list.into_iter().map(String::from).collect())
        }
        _ => Ok(vec![]), // empty = the service's defaults (Cloudflare + Quad9)
    }
}

fn optional_number(text: &str, what: &str) -> Result<Option<u32>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u32>().map(Some).map_err(|_| format!("{what} must be a whole number."))
}

pub fn build_config(f: &Form, source: &str) -> Result<HotspotConfig, String> {
    Ok(HotspotConfig {
        ssid: f.ssid.clone(),
        password: f.password.clone(),
        source_adapter: source.to_string(),
        ap_adapter: String::new(), // the service picks the Wi-Fi adapter that can host an AP
        band: match f.band_index {
            1 => Band::Ghz2_4,
            2 => Band::Ghz5,
            _ => Band::Auto,
        },
        channel: optional_number(&f.channel, "Channel")?,
        security: match f.security_index {
            1 => Security::Wpa3,
            2 => Security::Wpa2Wpa3,
            _ => Security::Wpa2,
        },
        hidden: f.hidden,
        max_clients: optional_number(&f.max_clients, "Maximum devices")?,
        country_code: None,
        dns_servers: dns_servers(f.dns_index, &f.custom_dns)?,
    })
}

pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1000.0;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", UNITS[u]) } else { format!("{v:.1} {}", UNITS[u]) }
}

/// `(name, detail)` shown for a connected device.
pub fn device_label(d: &Device) -> (String, String) {
    let name = d.hostname.clone().filter(|h| !h.is_empty()).unwrap_or_else(|| "Unknown device".into());
    let mut parts = vec![d.ip.clone().unwrap_or_else(|| d.mac.clone())];
    // From the device's point of view: it downloads what the hotspot sent to it.
    parts.push(format!("↓ {}  ↑ {}", fmt_bytes(d.tx_bytes), fmt_bytes(d.rx_bytes)));
    (name, parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form { ssid: "airhop".into(), password: "supersecret".into(), ..Default::default() }
    }

    #[test]
    fn defaults_build_a_plain_config() {
        let c = build_config(&form(), "tun0").unwrap();
        assert_eq!(c.source_adapter, "tun0");
        assert_eq!(c.band, Band::Auto);
        assert_eq!((c.channel, c.max_clients, c.hidden), (None, None, false));
        assert!(c.dns_servers.is_empty());
        assert_eq!(c.security, Security::Wpa2);
    }

    #[test]
    fn advanced_options_are_mapped() {
        let f = Form { security_index: 2, band_index: 2, channel: " 36 ".into(), hidden: true, max_clients: "8".into(), dns_index: 1, ..form() };
        let c = build_config(&f, "tun0").unwrap();
        assert_eq!((c.security, c.band, c.channel, c.hidden, c.max_clients), (Security::Wpa2Wpa3, Band::Ghz5, Some(36), true, Some(8)));
        assert_eq!(c.dns_servers, ["94.140.14.14", "94.140.15.15"]);
    }

    #[test]
    fn rejects_non_numbers_with_a_readable_message() {
        let e = build_config(&Form { channel: "six".into(), ..form() }, "tun0").unwrap_err();
        assert!(e.contains("Channel must be a whole number"));
        let e = build_config(&Form { max_clients: "-1".into(), ..form() }, "tun0").unwrap_err();
        assert!(e.contains("Maximum devices"));
    }

    #[test]
    fn custom_dns_parsing() {
        assert_eq!(dns_servers(3, "1.1.1.1, 9.9.9.9  8.8.8.8").unwrap(), ["1.1.1.1", "9.9.9.9", "8.8.8.8"]);
        assert!(dns_servers(3, "").is_err());
        assert!(dns_servers(3, "dns.google").unwrap_err().contains("dns.google"));
        assert!(dns_servers(3, "1.1.1.1\nport=53 x").is_err(), "no config-injection through DNS text");
        assert!(dns_servers(3, "1.1.1.1 2.2.2.2 3.3.3.3 4.4.4.4 5.5.5.5").is_err());
        assert_eq!(dns_servers(2, "").unwrap(), ["1.1.1.2", "1.0.0.2"]);
        assert!(dns_servers(0, "ignored").unwrap().is_empty());
    }

    #[test]
    fn byte_formatting() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(999), "999 B");
        assert_eq!(fmt_bytes(1_500), "1.5 KB");
        assert_eq!(fmt_bytes(12_345_678), "12.3 MB");
        assert_eq!(fmt_bytes(250_000_000_000), "250 GB");
    }

    #[test]
    fn device_labels() {
        let d = Device {
            mac: "aa:bb:cc:dd:ee:01".into(), ip: Some("10.77.0.20".into()), hostname: Some("pixel".into()),
            signal_dbm: None, rx_bytes: 2_000, tx_bytes: 5_000_000, connected_secs: 1, blocked: false,
        };
        let (n, detail) = device_label(&d);
        assert_eq!(n, "pixel");
        assert_eq!(detail, "10.77.0.20 · ↓ 5.0 MB  ↑ 2.0 KB");
        let d2 = Device { hostname: None, ip: None, blocked: true, ..d };
        let (n, detail) = device_label(&d2);
        assert_eq!(n, "Unknown device");
        assert!(detail.starts_with("aa:bb:cc:dd:ee:01"), "falls back to the MAC when there is no IP");
    }
}

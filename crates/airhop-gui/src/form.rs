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
    /// Name of the Wi-Fi adapter that creates the hotspot; empty = automatic.
    pub ap_adapter: String,
    pub autostart: bool,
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
        ap_adapter: f.ap_adapter.clone(), // empty: the service picks a Wi-Fi adapter that can host an AP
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
        autostart: f.autostart,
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

/// "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn fmt_ago(now: u64, then: u64) -> String {
    let d = now.saturating_sub(then);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

/// Everything the device list and the device dialog show for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceText {
    /// Name shown in the list (your name if you gave one).
    pub name: String,
    /// The automatic name, shown as the placeholder when renaming.
    pub auto_name: String,
    /// Your own name, or empty.
    pub custom_name: String,
    /// Second line of the list row.
    pub detail: String,
    /// Several lines for the device dialog.
    pub details: String,
}

pub fn device_text(d: &Device, now: u64) -> DeviceText {
    let auto = Device { custom_name: None, ..d.clone() }.display_name();
    let traffic = |rx: u64, tx: u64| format!("↓ {}  ↑ {}", fmt_bytes(tx), fmt_bytes(rx));
    // Connected: this connection's data and address. Offline: when it was last here, and its lifetime data.
    let detail = if d.online {
        format!("{} · {}", d.ip.clone().unwrap_or_else(|| d.mac.clone()), traffic(d.session_rx, d.session_tx))
    } else {
        format!("Seen {} · {}", fmt_ago(now, d.last_seen), traffic(d.total_rx, d.total_tx))
    };
    let maker = match (&d.vendor, d.private_mac) {
        (Some(v), _) => airhop_core::device::short_vendor(v),
        (None, true) => "unknown (the device uses a private address)".into(),
        (None, false) => "unknown".into(),
    };
    let mut lines = vec![
        format!("Status: {}", if d.online { "connected now" } else { "not connected" }),
        format!("Address: {}", d.ip.clone().unwrap_or_else(|| "–".into())),
        format!("MAC: {}", d.mac),
        format!("Maker: {maker}"),
    ];
    if let Some(os) = &d.os_hint {
        lines.push(format!("System: {os}"));
    }
    lines.push(format!("First seen: {}", fmt_ago(now, d.first_seen)));
    lines.push(format!("Last seen: {}", if d.online { "now".to_string() } else { fmt_ago(now, d.last_seen) }));
    lines.push(format!("Data, all time: {}", traffic(d.total_rx, d.total_tx)));
    DeviceText {
        name: d.display_name(),
        auto_name: auto,
        custom_name: d.custom_name.clone().unwrap_or_default(),
        detail,
        details: lines.join("\n"),
    }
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
    fn adapter_and_autostart_are_passed_on() {
        let c = build_config(&Form { ap_adapter: "wlx1234".into(), autostart: true, ..form() }, "tun0").unwrap();
        assert_eq!((c.ap_adapter.as_str(), c.autostart), ("wlx1234", true));
        let c = build_config(&form(), "tun0").unwrap();
        assert_eq!((c.ap_adapter.as_str(), c.autostart), ("", false), "empty = automatic");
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

    fn device(online: bool) -> Device {
        Device {
            mac: "aa:bb:cc:dd:ee:01".into(), online, ip: Some("10.77.0.20".into()), hostname: Some("pixel".into()),
            session_rx: 2_000, session_tx: 5_000_000, total_rx: 3_000, total_tx: 9_000_000,
            first_seen: 1_000, last_seen: 8_200, ..Default::default()
        }
    }

    #[test]
    fn ago_formatting() {
        assert_eq!(fmt_ago(100, 100), "just now");
        assert_eq!(fmt_ago(100, 200), "just now", "clock skew never goes negative");
        assert_eq!(fmt_ago(1000, 700), "5 min ago");
        assert_eq!(fmt_ago(20_000, 8_000), "3 h ago");
        assert_eq!(fmt_ago(300_000, 100), "3 days ago");
    }

    #[test]
    fn connected_device_text() {
        let t = device_text(&device(true), 8_200);
        assert_eq!(t.name, "pixel");
        assert_eq!(t.detail, "10.77.0.20 · ↓ 5.0 MB  ↑ 2.0 KB");
        assert!(t.details.contains("Status: connected now") && t.details.contains("MAC: aa:bb:cc:dd:ee:01"));
        assert!(t.details.contains("Data, all time: ↓ 9.0 MB  ↑ 3.0 KB"));
    }

    #[test]
    fn history_device_text_uses_lifetime_data_and_last_seen() {
        let t = device_text(&device(false), 8_200 + 7_200);
        assert_eq!(t.detail, "Seen 2 h ago · ↓ 9.0 MB  ↑ 3.0 KB");
        assert!(t.details.contains("Status: not connected"));
    }

    #[test]
    fn custom_name_wins_but_the_automatic_name_is_kept_for_the_placeholder() {
        let d = Device { custom_name: Some("Dad's phone".into()), ..device(true) };
        let t = device_text(&d, 0);
        assert_eq!((t.name.as_str(), t.auto_name.as_str(), t.custom_name.as_str()), ("Dad's phone", "pixel", "Dad's phone"));
        let unknown = Device { hostname: None, ip: None, private_mac: true, ..device(true) };
        assert_eq!(device_text(&unknown, 0).name, "Device with private address");
        assert!(device_text(&unknown, 0).details.contains("private address"));
    }
}

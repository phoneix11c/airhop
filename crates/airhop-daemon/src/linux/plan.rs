//! Pure config generators: no I/O, fully unit-tested. Inputs must already be
//! validated with `HotspotConfig::validate`.

use airhop_core::config::{Band, HotspotConfig, Security};

pub const GATEWAY: &str = "10.77.0.1";
pub const PREFIX_LEN: u8 = 24;
pub const SUBNET: &str = "10.77.0.0/24";
pub const DEFAULT_DNS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];

/// Parses `channel 149 (5745 MHz)` out of `iw dev <if> info`.
pub fn parse_channel(iw_info: &str) -> Option<u32> {
    iw_info.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("channel ")?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

/// Returns `(channel, forced_by_source)`. Sharing over the same Wi-Fi card
/// forces the AP onto the source channel (`#channels <= 1`).
pub fn pick_channel(cfg: &HotspotConfig, same_card_source_channel: Option<u32>) -> (u32, bool) {
    if let Some(ch) = same_card_source_channel {
        return (ch, true);
    }
    let ch = cfg.channel.unwrap_or(match cfg.band {
        Band::Ghz5 => 36,
        Band::Ghz2_4 | Band::Auto => 6,
    });
    (ch, false)
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

pub fn hostapd_conf(cfg: &HotspotConfig, ap_if: &str, channel: u32, country: &str, ctrl_dir: &str) -> String {
    let (mode, ht) = if channel <= 14 { ("g", "[HT20]") } else { ("a", "[HT20]") };
    let (key_mgmt, pmf) = match cfg.security {
        Security::Wpa2 => ("WPA-PSK", 0),
        Security::Wpa3 => ("SAE", 2),
        Security::Wpa2Wpa3 => ("WPA-PSK SAE", 1),
    };
    let mut c = format!(
        "interface={ap_if}\ndriver=nl80211\nctrl_interface={ctrl_dir}\n\
         country_code={country}\nieee80211d=1\nssid2={}\nhw_mode={mode}\nchannel={channel}\n\
         ieee80211n=1\nwmm_enabled=1\nht_capab={ht}\nignore_broadcast_ssid={}\n\
         wpa=2\nwpa_key_mgmt={key_mgmt}\nrsn_pairwise=CCMP\nieee80211w={pmf}\nwpa_passphrase={}\n",
        hex(&cfg.ssid),
        u8::from(cfg.hidden),
        cfg.password,
    );
    if cfg.security != Security::Wpa2 {
        c.push_str("sae_pwe=2\n");
    }
    if let Some(n) = cfg.max_clients {
        c.push_str(&format!("max_num_sta={n}\n"));
    }
    c
}

/// DHCP only (`port=0`): clients get public DNS servers directly, so their DNS
/// traffic is forwarded through the chosen adapter instead of being resolved by a
/// local process that would use the system's default route.
pub fn dnsmasq_conf(ap_if: &str, dns: &[String], run_dir: &str) -> String {
    let dns_list = if dns.is_empty() {
        DEFAULT_DNS.join(",")
    } else {
        dns.join(",")
    };
    format!(
        "port=0\ninterface={ap_if}\nbind-interfaces\n\
         dhcp-range=10.77.0.10,10.77.0.250,255.255.255.0,12h\n\
         dhcp-option=option:router,{GATEWAY}\ndhcp-option=option:dns-server,{dns_list}\n\
         dhcp-leasefile={run_dir}/dnsmasq.leases\npid-file={run_dir}/dnsmasq.pid\n\
         log-dhcp\nlog-facility={run_dir}/dnsmasq-dhcp.log\n"
    )
}

/// Kill switch ruleset. `blocked` removes every accept and the NAT rule, so
/// nothing from the hotspot can leave anywhere (AP stays up). When running,
/// the only permitted path is `ap_if -> src_if`; there is no fallback route.
pub fn nft_ruleset(ap_if: &str, src_if: &str, blocked: bool, blocked_macs: &[String]) -> String {
    let (fwd_accept, nat) = if blocked {
        (String::new(), String::new())
    } else {
        (
            format!(
                "    iifname \"{src_if}\" oifname \"{ap_if}\" ct state established,related accept\n\
                 \x20   iifname \"{ap_if}\" oifname \"{src_if}\" ip saddr {SUBNET} accept\n"
            ),
            format!(
                "table ip airhop_nat {{\n  chain postrouting {{\n    type nat hook postrouting priority srcnat; policy accept;\n    \
                 oifname \"{src_if}\" ip saddr {SUBNET} masquerade\n  }}\n}}\n"
            ),
        )
    };
    // Per-device switch: these devices stay associated but nothing they send is forwarded.
    let mac_drop = if blocked_macs.is_empty() {
        String::new()
    } else {
        format!("    iifname \"{ap_if}\" ether saddr {{ {} }} drop\n", blocked_macs.join(", "))
    };
    format!(
        "table inet airhop\ndelete table inet airhop\ntable ip airhop_nat\ndelete table ip airhop_nat\n\
         table inet airhop {{\n  chain input {{\n    type filter hook input priority -10; policy accept;\n    \
         iifname \"{ap_if}\" udp dport 67 accept\n    iifname \"{ap_if}\" drop\n  }}\n  \
         chain forward {{\n    type filter hook forward priority -10; policy accept;\n{mac_drop}{fwd_accept}    \
         iifname \"{ap_if}\" drop\n    oifname \"{ap_if}\" drop\n  }}\n}}\n{nat}"
    )
}

/// One associated station as reported by `iw dev <ap> station dump`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Station {
    pub mac: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub signal_dbm: Option<i32>,
    pub connected_secs: u64,
}

pub fn parse_station_dump(out: &str) -> Vec<Station> {
    let mut v: Vec<Station> = Vec::new();
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Station ") {
            let mac = rest.split_whitespace().next().unwrap_or("").to_lowercase();
            v.push(Station { mac, ..Default::default() });
        } else if let Some(cur) = v.last_mut() {
            let num = |k: &str| t.strip_prefix(k).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse::<u64>().ok());
            if let Some(n) = num("rx bytes:") {
                cur.rx_bytes = n;
            } else if let Some(n) = num("tx bytes:") {
                cur.tx_bytes = n;
            } else if let Some(n) = num("connected time:") {
                cur.connected_secs = n;
            } else if let Some(r) = t.strip_prefix("signal:") {
                cur.signal_dbm = r.split_whitespace().next().and_then(|n| n.parse().ok());
            }
        }
    }
    v
}

/// dnsmasq lease file: `expiry mac ip hostname clientid` per line. Returns `(mac, ip, hostname)`.
pub fn parse_leases(text: &str) -> Vec<(String, String, Option<String>)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 4 {
                return None;
            }
            let host = (f[3] != "*").then(|| f[3].to_string());
            Some((f[1].to_lowercase(), f[2].to_string(), host))
        })
        .collect()
}

/// What dnsmasq's `--log-dhcp` output says about each device, keyed by MAC:
/// `(vendor class, name the client provided)`. Lines belonging to one exchange share a transaction
/// id, e.g. `... 2150124524 DHCPDISCOVER(ah0) aa:bb:..`, `... 2150124524 vendor class: android-dhcp-14`.
/// Unknown or missing lines are simply skipped, so a different dnsmasq version degrades to "no hint".
pub fn parse_dhcp_log(text: &str) -> std::collections::HashMap<String, (Option<String>, Option<String>)> {
    use std::collections::HashMap;
    enum Ev {
        Mac,
        Vendor(String),
        Name(String),
    }
    fn clean(s: &str) -> Option<String> {
        let t: String = s.chars().filter(|c| !c.is_control()).take(64).collect();
        let t = t.trim().to_string();
        (!t.is_empty()).then_some(t)
    }
    // pass 1: what each transaction id said, in log order
    let mut events: Vec<(&str, Ev)> = Vec::new();
    let mut mac_of: HashMap<&str, String> = HashMap::new();
    for line in text.lines() {
        let body = line.split_once("]: ").map(|(_, b)| b).unwrap_or(line).trim();
        let Some((xid, rest)) = body.split_once(' ') else { continue };
        if xid.is_empty() || !xid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let rest = rest.trim();
        if rest.starts_with("DHCP") {
            let mac = rest.split_whitespace().last().map(str::to_lowercase);
            if let Some(mac) = mac.filter(|m| airhop_core::device::valid_mac(m)) {
                mac_of.insert(xid, mac.clone());
                events.push((xid, Ev::Mac));
            }
        } else if let Some(v) = rest.strip_prefix("vendor class:").and_then(clean) {
            events.push((xid, Ev::Vendor(v)));
        } else if let Some(n) = rest.strip_prefix("client provides name:").and_then(clean) {
            events.push((xid, Ev::Name(n)));
        }
    }
    // pass 2: attach vendor/name to the device of the same exchange; later exchanges win
    let mut out: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for (xid, ev) in events {
        let Some(mac) = mac_of.get(xid) else { continue };
        let e = out.entry(mac.clone()).or_default();
        match ev {
            Ev::Vendor(v) => e.0 = Some(v),
            Ev::Name(n) => e.1 = Some(n),
            Ev::Mac => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> HotspotConfig {
        HotspotConfig {
            ssid: "My Net".into(),
            password: "supersecret".into(),
            source_adapter: "tun0".into(),
            ap_adapter: "wlan0".into(),
            band: Band::Auto,
            channel: None,
            security: Security::Wpa2,
            hidden: false,
            max_clients: Some(5),
            country_code: None,
            dns_servers: vec![],
            autostart: false,
        }
    }

    #[test]
    fn channel_parsing_and_forcing() {
        let info = "Interface wlan0\n\tssid X\n\tchannel 149 (5745 MHz), width: 40 MHz\n";
        assert_eq!(parse_channel(info), Some(149));
        assert_eq!(parse_channel("no channel here"), None);
        assert_eq!(pick_channel(&cfg(), Some(149)), (149, true));
        assert_eq!(pick_channel(&cfg(), None), (6, false));
        let mut c = cfg();
        c.band = Band::Ghz5;
        assert_eq!(pick_channel(&c, None), (36, false));
    }

    #[test]
    fn hostapd_wpa2_and_ssid_hex() {
        let s = hostapd_conf(&cfg(), "ah0", 6, "PK", "/run/airhop/hostapd");
        assert!(s.contains("ssid2=4d79204e6574\n"));
        assert!(s.contains("hw_mode=g\n") && s.contains("wpa_key_mgmt=WPA-PSK\n"));
        assert!(s.contains("ieee80211w=0\n") && s.contains("max_num_sta=5\n"));
        assert!(!s.contains("sae_pwe"));
        assert!(hostapd_conf(&cfg(), "ah0", 149, "PK", "x").contains("hw_mode=a\n"));
    }

    #[test]
    fn hostapd_wpa3_and_hidden() {
        let mut c = cfg();
        c.security = Security::Wpa3;
        c.hidden = true;
        let s = hostapd_conf(&c, "ah0", 36, "PK", "x");
        assert!(s.contains("wpa_key_mgmt=SAE\n") && s.contains("ieee80211w=2\n"));
        assert!(s.contains("ignore_broadcast_ssid=1\n"));
    }

    #[test]
    fn dnsmasq_dhcp_only_with_dns() {
        let s = dnsmasq_conf("ah0", &[], "/run/airhop");
        assert!(s.contains("port=0\n") && s.contains("1.1.1.1,9.9.9.9"));
        let s = dnsmasq_conf("ah0", &["1.1.1.3".into()], "/run/airhop");
        assert!(s.contains("dns-server,1.1.1.3\n"));
    }

    #[test]
    fn nft_running_allows_only_source() {
        let s = nft_ruleset("ah0", "tun0", false, &[]);
        assert!(s.contains("iifname \"ah0\" oifname \"tun0\" ip saddr 10.77.0.0/24 accept"));
        assert!(s.contains("masquerade"));
        // final catch-alls must come after the accept
        let a = s.find("oifname \"tun0\" ip saddr").unwrap();
        let d = s.find("iifname \"ah0\" drop\n    oifname").unwrap();
        assert!(a < d);
    }

    #[test]
    fn nft_blocked_has_no_accept_or_nat() {
        let s = nft_ruleset("ah0", "tun0", true, &[]);
        assert!(!s.contains("masquerade") && !s.contains("ip saddr"));
        assert!(s.contains("iifname \"ah0\" drop") && s.contains("oifname \"ah0\" drop"));
    }

    #[test]
    fn nft_blocks_listed_devices_before_any_accept() {
        let macs = vec!["aa:bb:cc:dd:ee:01".to_string(), "aa:bb:cc:dd:ee:02".to_string()];
        let s = nft_ruleset("ah0", "tun0", false, &macs);
        let drop = s.find("ether saddr { aa:bb:cc:dd:ee:01, aa:bb:cc:dd:ee:02 } drop").expect("mac drop rule");
        let accept = s.find("ip saddr 10.77.0.0/24 accept").unwrap();
        assert!(drop < accept, "device block must precede the accept rule");
        // still applies while paused
        assert!(nft_ruleset("ah0", "tun0", true, &macs).contains("ether saddr"));
        assert!(!nft_ruleset("ah0", "tun0", false, &[]).contains("ether saddr"));
    }

    #[test]
    fn parses_station_dump() {
        let out = "Station 44:9b:C1:49:06:bc (on ah0)\n\tinactive time:\t40 ms\n\trx bytes:\t12345\n\trx packets:\t10\n\ttx bytes:\t67890\n\tsignal:  \t-52 [-52, -54] dBm\n\tconnected time:\t120 seconds\nStation 11:22:33:44:55:66 (on ah0)\n\trx bytes:\t1\n\ttx bytes:\t2\n";
        let v = parse_station_dump(out);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Station { mac: "44:9b:c1:49:06:bc".into(), rx_bytes: 12345, tx_bytes: 67890, signal_dbm: Some(-52), connected_secs: 120 });
        assert_eq!(v[1].mac, "11:22:33:44:55:66");
        assert_eq!(v[1].signal_dbm, None);
        assert!(parse_station_dump("").is_empty());
    }

    #[test]
    fn parses_dhcp_leases() {
        let t = "1700000000 AA:BB:CC:DD:EE:01 10.77.0.23 pixel-8 01:aa:bb\n1700000001 aa:bb:cc:dd:ee:02 10.77.0.24 * *\nbroken line\n";
        let l = parse_leases(t);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], ("aa:bb:cc:dd:ee:01".into(), "10.77.0.23".into(), Some("pixel-8".into())));
        assert_eq!(l[1].2, None);
    }

    #[test]
    fn parses_dhcp_log_by_exchange() {
        let log = "\
Dec 11 03:33:14 dnsmasq-dhcp[7]: 11 available DHCP range: 10.77.0.10 -- 10.77.0.250\n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 DHCPDISCOVER(ah0) AA:BB:CC:11:22:01 \n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 tags: ah0\n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 DHCPOFFER(ah0) 10.77.0.23 aa:bb:cc:11:22:01 \n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 requested options: 1:netmask, 3:router\n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 vendor class: android-dhcp-14\n\
Dec 11 03:33:20 dnsmasq-dhcp[7]: 2150124524 client provides name: Pixel-8\n\
Dec 11 03:34:00 dnsmasq-dhcp[7]: 99 vendor class: MSFT 5.0\n\
Dec 11 03:34:00 dnsmasq-dhcp[7]: 99 DHCPREQUEST(ah0) 10.77.0.24 02:bb:cc:11:22:02 \n\
Dec 11 03:34:05 dnsmasq-dhcp[7]: 5 DHCPDISCOVER(ah0) aa:bb:cc:11:22:03 \n\
garbage line without an id\n\
Dec 11 03:34:06 dnsmasq-dhcp[7]: notanumber vendor class: x\n";
        let m = parse_dhcp_log(log);
        assert_eq!(m["aa:bb:cc:11:22:01"], (Some("android-dhcp-14".into()), Some("Pixel-8".into())));
        assert_eq!(m["02:bb:cc:11:22:02"], (Some("MSFT 5.0".into()), None)); // vendor line came before the DHCP line
        assert_eq!(m["aa:bb:cc:11:22:03"], (None, None));
        assert_eq!(m.len(), 3);
        assert!(parse_dhcp_log("").is_empty());
    }

    #[test]
    fn dnsmasq_logs_dhcp_for_naming() {
        let s = dnsmasq_conf("ah0", &[], "/run/airhop/ap");
        assert!(s.contains("log-dhcp\n") && s.contains("log-facility=/run/airhop/ap/dnsmasq-dhcp.log\n"));
    }
}

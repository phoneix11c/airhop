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
         dhcp-leasefile={run_dir}/dnsmasq.leases\npid-file={run_dir}/dnsmasq.pid\n"
    )
}

/// Kill switch ruleset. `blocked` removes every accept and the NAT rule, so
/// nothing from the hotspot can leave anywhere (AP stays up). When running,
/// the only permitted path is `ap_if -> src_if`; there is no fallback route.
pub fn nft_ruleset(ap_if: &str, src_if: &str, blocked: bool) -> String {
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
    format!(
        "table inet airhop\ndelete table inet airhop\ntable ip airhop_nat\ndelete table ip airhop_nat\n\
         table inet airhop {{\n  chain input {{\n    type filter hook input priority -10; policy accept;\n    \
         iifname \"{ap_if}\" udp dport 67 accept\n    iifname \"{ap_if}\" drop\n  }}\n  \
         chain forward {{\n    type filter hook forward priority -10; policy accept;\n{fwd_accept}    \
         iifname \"{ap_if}\" drop\n    oifname \"{ap_if}\" drop\n  }}\n}}\n{nat}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use airhop_core::config::*;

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
        let s = nft_ruleset("ah0", "tun0", false);
        assert!(s.contains("iifname \"ah0\" oifname \"tun0\" ip saddr 10.77.0.0/24 accept"));
        assert!(s.contains("masquerade"));
        // final catch-alls must come after the accept
        let a = s.find("oifname \"tun0\" ip saddr").unwrap();
        let d = s.find("iifname \"ah0\" drop\n    oifname").unwrap();
        assert!(a < d);
    }

    #[test]
    fn nft_blocked_has_no_accept_or_nat() {
        let s = nft_ruleset("ah0", "tun0", true);
        assert!(!s.contains("masquerade") && !s.contains("ip saddr"));
        assert!(s.contains("iifname \"ah0\" drop") && s.contains("oifname \"ah0\" drop"));
    }
}

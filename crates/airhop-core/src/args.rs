//! Command-line parsing for hotspot settings, shared by the CLI and the daemon dev mode.

use crate::config::{Band, HotspotConfig, Security};

pub const HOTSPOT_OPTIONS: &str = "--ssid NAME --password PASS --source IFACE [--ap IFACE]
        [--security wpa2|wpa3|mixed] [--band 2.4|5|auto] [--channel N] [--hidden]
        [--max-clients N] [--country XX] [--dns IP,IP] [--autostart]";

/// Parses hotspot options. Does not validate; call [`HotspotConfig::validate`].
pub fn parse_hotspot_args(args: &[String]) -> Result<HotspotConfig, String> {
    let mut cfg = HotspotConfig {
        ssid: String::new(),
        password: String::new(),
        source_adapter: String::new(),
        ap_adapter: String::new(),
        band: Band::Auto,
        channel: None,
        security: Security::Wpa2,
        hidden: false,
        max_clients: None,
        country_code: None,
        dns_servers: vec![],
        autostart: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--ssid" => cfg.ssid = val()?,
            "--password" => cfg.password = val()?,
            "--source" => cfg.source_adapter = val()?,
            "--ap" => cfg.ap_adapter = val()?,
            "--security" => {
                cfg.security = match val()?.as_str() {
                    "wpa2" => Security::Wpa2,
                    "wpa3" => Security::Wpa3,
                    "mixed" => Security::Wpa2Wpa3,
                    o => return Err(format!("unknown security: {o}")),
                }
            }
            "--band" => {
                cfg.band = match val()?.as_str() {
                    "2.4" => Band::Ghz2_4,
                    "5" => Band::Ghz5,
                    "auto" => Band::Auto,
                    o => return Err(format!("unknown band: {o}")),
                }
            }
            "--channel" => cfg.channel = Some(val()?.parse().map_err(|_| "bad channel")?),
            "--hidden" => cfg.hidden = true,
            "--autostart" => cfg.autostart = true,
            "--max-clients" => cfg.max_clients = Some(val()?.parse().map_err(|_| "bad max-clients")?),
            "--country" => cfg.country_code = Some(val()?),
            "--dns" => cfg.dns_servers = val()?.split(',').map(String::from).collect(),
            o => return Err(format!("unknown option: {o}")),
        }
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_options() {
        let c = parse_hotspot_args(&v(&["--ssid", "x", "--password", "password1", "--source", "tun0",
            "--security", "mixed", "--band", "5", "--hidden", "--autostart", "--max-clients", "4", "--dns", "1.1.1.3,9.9.9.9"])).unwrap();
        assert_eq!(c.security, Security::Wpa2Wpa3);
        assert!(c.hidden && c.autostart && c.band == Band::Ghz5 && c.max_clients == Some(4));
        assert_eq!(c.dns_servers.len(), 2);
    }

    #[test]
    fn rejects_unknown_and_missing() {
        assert!(parse_hotspot_args(&v(&["--bogus"])).is_err());
        assert!(parse_hotspot_args(&v(&["--ssid"])).is_err());
    }
}

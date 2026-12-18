//! Adapter enumeration from sysfs (no root needed).

use airhop_core::adapter::{Adapter, AdapterKind};
use std::{fs, path::Path, process::Command};

const SYS_NET: &str = "/sys/class/net";
const IFF_UP: u32 = 0x1;

pub fn list_adapters() -> std::io::Result<Vec<Adapter>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(SYS_NET)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        // Never offer loopback or our own virtual AP interface as a source/AP.
        if name == "lo" || name == super::apply::AP_IF {
            continue;
        }
        out.push(describe(&name));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn read(name: &str, file: &str) -> Option<String> {
    fs::read_to_string(Path::new(SYS_NET).join(name).join(file))
        .ok()
        .map(|s| s.trim().to_string())
}

pub fn classify(name: &str) -> AdapterKind {
    let base = Path::new(SYS_NET).join(name);
    let devtype = read(name, "uevent")
        .and_then(|u| u.lines().find_map(|l| l.strip_prefix("DEVTYPE=").map(String::from)))
        .unwrap_or_default();
    if base.join("wireless").exists() || base.join("phy80211").exists() {
        AdapterKind::Wifi
    } else if base.join("tun_flags").exists()
        || devtype == "wireguard"
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("wg")
        || name.starts_with("ppp")
    {
        AdapterKind::Vpn
    } else if devtype == "wwan" || name.starts_with("ww") {
        AdapterKind::Cellular
    } else if !base.join("device").exists() {
        AdapterKind::Virtual // veth, bridges, dummy, docker, ...
    } else if read(name, "type").as_deref() == Some("1") {
        AdapterKind::Ethernet
    } else {
        AdapterKind::Other
    }
}

/// Link is "up" when the interface is administratively up AND has carrier.
/// `carrier` can't be read on a downed interface, which also counts as down.
/// Works for tun/wireguard too, whose `operstate` is just "unknown" when up.
pub fn link_up(name: &str) -> bool {
    let flags_up = read(name, "flags")
        .and_then(|f| u32::from_str_radix(f.trim_start_matches("0x"), 16).ok())
        .is_some_and(|f| f & IFF_UP != 0);
    flags_up && read(name, "carrier").as_deref() == Some("1")
}

fn has_ipv4(name: &str) -> bool {
    Command::new("ip")
        .args(["-4", "-o", "addr", "show", "dev", name])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

fn wifi_supports_ap(name: &str) -> bool {
    let Some(phy) = read(name, "phy80211/name") else { return false };
    Command::new("iw")
        .args(["phy", &phy, "info"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("* AP\n"))
        .unwrap_or(false)
}

fn describe(name: &str) -> Adapter {
    let kind = classify(name);
    Adapter {
        name: name.to_string(),
        kind,
        link_up: link_up(name),
        has_ipv4: has_ipv4(name),
        supports_ap: kind == AdapterKind::Wifi && wifi_supports_ap(name),
        label: None,
    }
}

pub fn phy_of(name: &str) -> Option<String> {
    read(name, "phy80211/name")
}

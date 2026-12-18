//! Turns raw failures (hostapd/dnsmasq/nft output, OS errors) into a short explanation of the
//! likely cause and what to do about it. The raw text is kept underneath as "Details".

/// Keep the raw details readable in a small window.
const MAX_DETAILS: usize = 600;

fn truncate(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= MAX_DETAILS {
        return t.to_string();
    }
    let cut: String = t.chars().take(MAX_DETAILS).collect();
    format!("{cut}…")
}

/// Which of our helper programs could not be run, from errors like `hostapd: No such file or directory`.
fn missing_program(l: &str) -> Option<(&'static str, &'static str)> {
    // (program, package on Fedora / Debian-family)
    const PROGS: [(&str, &str); 5] = [
        ("hostapd", "hostapd"),
        ("dnsmasq", "dnsmasq (Debian/Ubuntu: dnsmasq-base)"),
        ("nft", "nftables"),
        ("iw", "iw"),
        ("ip", "iproute (Debian/Ubuntu: iproute2)"),
    ];
    if !l.contains("no such file or directory") {
        return None;
    }
    PROGS.iter().find(|(p, _)| l.contains(&format!("{p}: no such file")) || l.contains(&format!("`{p} "))).copied()
}

fn hint(raw: &str) -> Option<String> {
    let l = raw.to_lowercase();

    // Windows (Mobile Hotspot / Internet Connection Sharing)
    if l.contains("networklimitedconnectivity") || l.contains("has no internet connection to") {
        return Some("The internet connection you chose has no internet access right now. Check that it works (open a web page), then try again.".into());
    }
    if l.contains("has no connection right now") {
        return Some("The internet source you chose isn't connected. Connect it first (for a VPN, connect the VPN), pick the adapter that shows as connected, and try again.".into());
    }
    if l.contains("wifideviceoff") {
        return Some("Wi-Fi is turned off in Windows. Turn Wi-Fi on (and airplane mode off), then try again.".into());
    }
    if l.contains("radiorestriction") {
        return Some("Windows is not allowing the Wi-Fi radio to be used for a hotspot right now (airplane mode or a policy). Turn airplane mode off and try again.".into());
    }
    if l.contains("bandinterference") {
        return Some("The chosen Wi-Fi band can't be used right now. Choose Auto for the band and try again.".into());
    }
    if l.contains("operationinprogress") {
        return Some("Windows is still busy changing the hotspot. Wait a few seconds and try again.".into());
    }
    if l.contains("internet connection sharing is not available") {
        return Some(
            "Windows' Internet Connection Sharing is switched off. Open Services (services.msc), set \"Internet Connection Sharing (ICS)\"              to Manual or Automatic and start it, then try again."
                .into(),
        );
    }
    if l.contains("access is denied") || l.contains("0x80070005") {
        return Some("Windows refused the change. The Airhop service needs to run as administrator (it does when installed with the installer).".into());
    }
    if l.contains("internet connection sharing does not list") {
        return Some("Windows can't see the adapter you chose right now. Check that it is connected (a VPN must be connected first), then try again.".into());
    }

    if l.contains("no regulatory country") {
        return Some(
            "Your Wi-Fi region isn't set, and the card won't start a hotspot without it. Set it once with \
             `sudo iw reg set XX` (your two-letter country code, such as US or PK), then try again."
                .into(),
        );
    }
    if l.contains("must run as root") {
        return Some("The Airhop service needs administrator rights. Start it through systemd: `sudo systemctl start airhop`.".into());
    }
    if let Some((prog, pkg)) = missing_program(&l) {
        return Some(format!(
            "A program Airhop needs is missing: {prog}. Install it (`sudo dnf install {pkg}` or `sudo apt install {pkg}`) and try again."
        ));
    }
    // creating the virtual hotspot interface on the Wi-Fi adapter
    if l.contains("interface add") {
        if l.contains("operation not supported") {
            return Some(
                "This Wi-Fi adapter can't create a hotspot right now: access-point mode isn't supported, or isn't \
                 available together with its current connection. Try another Wi-Fi adapter, or a USB Wi-Fi dongle."
                    .into(),
            );
        }
        if l.contains("busy") {
            return Some("The Wi-Fi adapter is busy. Disconnect it from its network, or choose another adapter, then try again.".into());
        }
        if l.contains("no such device") {
            return Some("The Wi-Fi adapter wasn't found. If it's a USB adapter, check that it's plugged in.".into());
        }
    }
    if l.contains("hostapd exited") {
        if l.contains("address already in use") || l.contains("already in use") {
            return Some("Another program is already using the Wi-Fi adapter for a hotspot. Stop it and try again.".into());
        }
        // the usual failures: channel/region rules, or one card that can only use one channel
        return Some(
            "The Wi-Fi card refused to start the hotspot. This is usually because the channel isn't allowed in your \
             region, or because the card is connected to a network on a different channel (one card can only use one \
             channel). Try the other band (2.4 or 5 GHz) or Automatic channel, or use a separate Wi-Fi adapter such as a \
             USB dongle."
                .into(),
        );
    }
    if l.contains("dnsmasq exited") {
        if l.contains("address already in use") || l.contains("failed to create listening socket") || l.contains("bind") {
            return Some(
                "Another program is already using the hotspot's DHCP port (67), often a separate dnsmasq service. \
                 Stop it (`sudo systemctl stop dnsmasq`) and try again."
                    .into(),
            );
        }
        return Some("The DHCP server for the hotspot (dnsmasq) stopped right after starting, so devices couldn't get an address.".into());
    }
    if l.starts_with("nft:") || l.contains("`nft ") || l.contains("nftables") {
        return Some("Airhop couldn't set up its firewall rules (nftables). Check that nftables is installed and that `sudo nft list ruleset` works.".into());
    }
    None
}

/// A friendly message for a failed start: the explanation, then the raw details underneath.
pub fn explain(raw: &str) -> String {
    let h = hint(raw).unwrap_or_else(|| "The hotspot couldn't be started.".into());
    format!("{h}\n\nDetails: {}", truncate(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(raw: &str, needle: &str) {
        let m = explain(raw);
        assert!(m.contains(needle), "expected {needle:?} in {m:?}");
        assert!(m.contains("Details:") && m.contains(raw.trim()), "raw text must be kept: {m:?}");
    }

    #[test]
    fn regulatory_country() {
        says("no regulatory country set; set one (e.g. `iw reg set PK`) or pass --country", "region isn't set");
    }

    #[test]
    fn missing_programs_name_the_package() {
        says("hostapd: No such file or directory (os error 2)", "missing: hostapd");
        says("nft: No such file or directory (os error 2)", "nftables");
        says("dnsmasq: No such file or directory (os error 2)", "dnsmasq-base");
        says("ip: No such file or directory (os error 2)", "iproute");
    }

    #[test]
    fn adapter_cannot_host_a_hotspot() {
        says("`iw dev wlan1 interface add ah0 type __ap` failed: command failed: Operation not supported (-95)", "can't create a hotspot");
        says("`iw dev wlan1 interface add ah0 type __ap` failed: command failed: Device or resource busy (-16)", "busy");
        says("`iw dev wlan1 interface add ah0 type __ap` failed: command failed: No such device (-19)", "wasn't found");
    }

    #[test]
    fn hostapd_channel_failure_is_the_common_case() {
        says("hostapd exited (exit status: 1), log:\n  Beacon set failed: -2\n  Unable to setup interface.", "one card can only use one");
        says("hostapd exited (exit status: 1), log:\n  bind: Address already in use", "Another program");
    }

    #[test]
    fn dnsmasq_port_in_use() {
        says("dnsmasq exited (exit status: 2), log:\n  dnsmasq: failed to create listening socket for port 67: Address already in use", "DHCP port (67)");
        says("dnsmasq exited (exit status: 1), log:\n  something else", "DHCP server");
    }

    #[test]
    fn firewall_and_fallback() {
        says("nft: Error: Could not process rule: Operation not permitted", "firewall rules");
        says("something nobody anticipated", "couldn't be started");
        says("must run as root", "administrator rights");
    }

    #[test]
    fn long_details_are_cut() {
        let raw = "x".repeat(5000);
        let m = explain(&raw);
        assert!(m.chars().count() < 800 && m.ends_with('…'));
    }
}

//! Windows backend. The access point is Windows' own Mobile Hotspot (`NetworkOperatorTetheringManager`).
//! Windows Filtering Platform rules (see `wfp`) are the kill switch: hotspot traffic is blocked unless it is
//! permitted to the chosen source adapter, and pausing removes that permit. Like the Linux backend it starts
//! with traffic blocked.

use super::{
    adapters::{self, Raw},
    wfp::Wfp,
    init_thread,
};
use airhop_core::{
    adapter::Adapter,
    backend::{Backend, BackendError},
    config::{Band, HotspotConfig, Security},
    device::LiveDevice,
};
use windows::{
    core::{GUID, HSTRING},
    Foundation::IAsyncOperation,
    Networking::{
        Connectivity::{ConnectionProfile, NetworkConnectivityLevel, NetworkInformation},
        HostNameType,
        NetworkOperators::{
            NetworkOperatorTetheringAccessPointConfiguration, NetworkOperatorTetheringManager,
            NetworkOperatorTetheringOperationResult, TetheringOperationStatus, TetheringOperationalState,
            TetheringWiFiAuthenticationKind, TetheringWiFiBand,
        },
    },
};

fn other(s: impl Into<String>) -> BackendError {
    BackendError::Other(s.into())
}

#[derive(Default)]
pub struct WindowsBackend {
    /// Windows name of the adapter being shared.
    source: String,
    /// Firewall rules that block the hotspot and permit it to the source only (see `wfp`).
    wfp: Option<Wfp>,
    /// Windows' numbers for the hotspot's virtual adapters.
    hotspot_ifs: Vec<u32>,
    /// Name of the Windows connection profile the hotspot was started from (to find the manager again).
    profile_name: Option<String>,
    notice: Option<String>,
    traffic: Traffic,
}

/// Per-device data amounts. Windows only counts the hotspot adapter as a whole, so the bytes that moved
/// since the last look are credited to the device when exactly one is connected (then the figure is
/// exact). With several devices connected they cannot be told apart, so none is credited.
#[derive(Default)]
struct Traffic {
    last_total: (u64, u64),
    per_device: std::collections::HashMap<String, (u64, u64)>,
}

impl Traffic {
    fn reset(&mut self, total: (u64, u64)) {
        self.last_total = total;
        self.per_device.clear();
    }

    /// `total`: counters now. Returns each connected device's (from device, to device) bytes so far.
    fn update(&mut self, total: (u64, u64), macs: &[String]) -> Vec<(u64, u64)> {
        let delta = (total.0.saturating_sub(self.last_total.0), total.1.saturating_sub(self.last_total.1));
        self.last_total = total;
        self.per_device.retain(|m, _| macs.contains(m)); // a device that left starts from zero next time
        if let [only] = macs {
            let e = self.per_device.entry(only.clone()).or_default();
            e.0 += delta.0;
            e.1 += delta.1;
        }
        macs.iter().map(|m| self.per_device.get(m).copied().unwrap_or_default()).collect()
    }
}

fn guid_braced(g: &GUID) -> String {
    let d = format!("{g:?}").to_lowercase();
    format!("{{{}}}", d.trim_matches(|c| c == '{' || c == '}'))
}

fn rank(l: NetworkConnectivityLevel) -> u8 {
    match l {
        NetworkConnectivityLevel::InternetAccess => 3,
        NetworkConnectivityLevel::ConstrainedInternetAccess => 2,
        NetworkConnectivityLevel::LocalAccess => 1,
        _ => 0,
    }
}

fn profile_name(p: &ConnectionProfile) -> String {
    p.ProfileName().map(|n| n.to_string_lossy()).unwrap_or_default()
}

/// The best connection profile Windows has for this adapter (a Wi-Fi card remembers many networks;
/// the one with internet is the one that matters). `None` when the adapter has no usable profile.
fn profile_for(src: &Raw) -> Option<ConnectionProfile> {
    let list = NetworkInformation::GetConnectionProfiles().ok()?;
    list.into_iter()
        .filter(|p| p.NetworkAdapter().and_then(|a| a.NetworkAdapterId()).map(|g| guid_braced(&g) == src.guid).unwrap_or(false))
        .max_by_key(|p| p.GetNetworkConnectivityLevel().map(rank).unwrap_or(0))
        .filter(|p| p.GetNetworkConnectivityLevel().map(rank).unwrap_or(0) > 0)
}

fn status_text(s: TetheringOperationStatus) -> String {
    match s {
        TetheringOperationStatus::WiFiDeviceOff => "WiFiDeviceOff: Wi-Fi is turned off in Windows".into(),
        TetheringOperationStatus::NetworkLimitedConnectivity => {
            "NetworkLimitedConnectivity: the chosen internet connection has no internet access".into()
        }
        TetheringOperationStatus::RadioRestriction => "RadioRestriction: the Wi-Fi radio can't be used for a hotspot right now".into(),
        TetheringOperationStatus::BandInterference => "BandInterference: the chosen band can't be used right now".into(),
        TetheringOperationStatus::OperationInProgress => "OperationInProgress: Windows is still changing the hotspot".into(),
        other => format!("{other:?}"),
    }
}

fn run_op(
    what: &str,
    op: windows::core::Result<IAsyncOperation<NetworkOperatorTetheringOperationResult>>,
) -> Result<(), BackendError> {
    let res = op.and_then(|o| o.join()).map_err(|e| other(format!("{what}: {e}")))?;
    let status = res.Status().unwrap_or(TetheringOperationStatus::Unknown);
    if status != TetheringOperationStatus::Success && status != TetheringOperationStatus::AlreadyOn {
        let extra = res.AdditionalErrorMessage().map(|m| m.to_string_lossy()).unwrap_or_default();
        let extra = if extra.is_empty() { String::new() } else { format!(" ({extra})") };
        return Err(other(format!("{what}: {}{extra}", status_text(status))));
    }
    Ok(())
}

fn access_point_config(
    cfg: &HotspotConfig,
    mgr: &NetworkOperatorTetheringManager,
) -> Result<NetworkOperatorTetheringAccessPointConfiguration, BackendError> {
    let ap = NetworkOperatorTetheringAccessPointConfiguration::new().map_err(|e| other(format!("access point settings: {e}")))?;
    let (kind, label) = match cfg.security {
        Security::Wpa2 => (TetheringWiFiAuthenticationKind::Wpa2, "WPA2"),
        Security::Wpa3 => (TetheringWiFiAuthenticationKind::Wpa3, "WPA3"),
        Security::Wpa2Wpa3 => (TetheringWiFiAuthenticationKind::Wpa3TransitionMode, "WPA2/WPA3"),
    };
    let band = match cfg.band {
        Band::Auto => TetheringWiFiBand::Auto,
        Band::Ghz2_4 => TetheringWiFiBand::TwoPointFourGigahertz,
        Band::Ghz5 => TetheringWiFiBand::FiveGigahertz,
    };
    // ask the current settings what this Wi-Fi card can do, so the message can be specific
    if let Ok(current) = mgr.GetCurrentAccessPointConfiguration() {
        if !current.IsAuthenticationKindSupported(kind).unwrap_or(true) {
            return Err(other(format!("This Wi-Fi adapter or Windows version doesn't support {label} for a hotspot. Choose WPA2.")));
        }
        if !current.IsBandSupported(band).unwrap_or(true) {
            return Err(other("This Wi-Fi adapter doesn't support the chosen band for a hotspot. Choose Automatic."));
        }
    }
    ap.SetSsid(&HSTRING::from(cfg.ssid.as_str())).map_err(|e| other(format!("hotspot name: {e}")))?;
    ap.SetPassphrase(&HSTRING::from(cfg.password.as_str())).map_err(|e| other(format!("hotspot password: {e}")))?;
    ap.SetBand(band).map_err(|e| other(format!("band: {e}")))?;
    ap.SetAuthenticationKind(kind).map_err(|e| other(format!("security: {e}")))?;
    Ok(ap)
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// The manager for the running hotspot: from the profile it was started with, else Windows' own pick.
    fn manager(&self) -> Result<NetworkOperatorTetheringManager, BackendError> {
        let by_name = self
            .profile_name
            .as_ref()
            .and_then(|n| NetworkInformation::GetConnectionProfiles().ok()?.into_iter().find(|p| &profile_name(p) == n));
        let profile = match by_name {
            Some(p) => p,
            None => NetworkInformation::GetInternetConnectionProfile()
                .map_err(|_| other("Windows has no internet connection to share from"))?,
        };
        NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile).map_err(|e| other(format!("hotspot manager: {e}")))
    }
}

impl Backend for WindowsBackend {
    fn list_adapters(&self) -> Result<Vec<Adapter>, BackendError> {
        init_thread();
        Ok(adapters::list_adapters())
    }

    fn ready_to_start(&self, cfg: &HotspotConfig) -> bool {
        adapters::link_up(&cfg.source_adapter)
    }

    fn start_ap(&mut self, cfg: &HotspotConfig) -> Result<(), BackendError> {
        init_thread();
        let src = adapters::find(&cfg.source_adapter)
            .ok_or_else(|| other(format!("The adapter \"{}\" wasn't found. Is it connected?", cfg.source_adapter)))?;
        if !src.link_up() {
            return Err(other(format!("The adapter \"{}\" has no connection right now (no network address).", src.name)));
        }
        self.source = src.name.clone();

        // Windows can only start a hotspot from a connection profile. Adapters that have one (Ethernet,
        // Wi-Fi, mobile) are used directly; otherwise (typically a VPN) start from Windows' own internet
        // connection; the firewall rules then let the hotspot's traffic leave through the chosen adapter only.
        let own = profile_for(&src);
        let internet = NetworkInformation::GetInternetConnectionProfile().ok();
        if own.is_none() && internet.is_none() {
            return Err(other("Windows has no internet connection to start a hotspot from (NetworkLimitedConnectivity)"));
        }
        let mut candidates: Vec<(ConnectionProfile, bool)> = Vec::new();
        if let Some(p) = own {
            candidates.push((p, false));
        }
        if let Some(p) = internet {
            candidates.push((p, true));
        }

        let mut last_err = other("could not start the hotspot");
        for (profile, uses_windows_connection) in candidates {
            let mgr = match NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile) {
                Ok(m) => m,
                Err(e) => {
                    last_err = other(format!("hotspot manager: {e}"));
                    continue;
                }
            };
            // a hotspot left on (by Windows or an earlier crashed run) would keep its old name and password
                if mgr.TetheringOperationalState().ok() == Some(TetheringOperationalState::On) {
                run_op("stopping the existing hotspot", mgr.StopTetheringAsync())?;
            }
                let ap = access_point_config(cfg, &mgr)?;
                if let Err(e) = mgr.ConfigureAccessPointAsync(&ap).and_then(|o| o.join()) {
                return Err(other(format!("could not apply the hotspot name and password: {e}")));
            }
                if let Err(e) = run_op("starting the hotspot", mgr.StartTetheringAsync()) {
                last_err = e;
                continue;
            }
                self.profile_name = Some(profile_name(&profile));
            // From here the hotspot is up and Windows is already sharing: block at once (fail closed).
            // If that fails the caller stops the hotspot.
            self.hotspot_ifs = adapters::hotspot_interfaces();
            if self.hotspot_ifs.is_empty() {
                return Err(other("could not find the hotspot's network adapter in Windows"));
            }
            self.traffic.reset(adapters::hotspot_octets(&self.hotspot_ifs));
            let wfp = Wfp::open().map_err(other)?;
            self.wfp = Some(wfp);
            self.wfp.as_ref().map(|w| w.block_hotspot(&self.hotspot_ifs)).transpose().map_err(other)?;
            self.notice = uses_windows_connection.then(|| {
                format!("Windows shares its own connection; Airhop only lets that traffic leave through {}.", self.source)
            });
            return Ok(());
        }
        Err(last_err)
    }

    fn stop_ap(&mut self) -> Result<(), BackendError> {
        init_thread();
        let was_running = self.profile_name.is_some();
        let result = match self.manager() {
            Ok(mgr) if mgr.TetheringOperationalState().ok() == Some(TetheringOperationalState::On) => {
                run_op("stopping the hotspot", mgr.StopTetheringAsync())
            }
            Ok(_) => Ok(()),
            Err(e) if was_running => Err(e),
            Err(_) => Ok(()),
        };
        // remove every rule we made, even if stopping the hotspot failed
        let cleared = match self.wfp.take() {
            Some(w) => w.clear_all().map_err(other),
            None => Ok(()),
        };
        self.profile_name = None;
        self.hotspot_ifs.clear();
        self.notice = None;
        result.and(cleared)
    }

    fn route_via(&mut self, _adapter: &str) -> Result<(), BackendError> {
        Ok(()) // the source is bound when sharing is switched on (see `unblock_traffic`)
    }

    /// Kill switch: the hotspot stays up, but its traffic is dropped.
    fn block_traffic(&mut self) -> Result<(), BackendError> {
        match &self.wfp {
            Some(w) => w.revoke().map_err(other),
            None => Err(other("the hotspot is not running")),
        }
    }

    /// Sharing on: hotspot traffic may go to and from the source adapter, and nowhere else.
    fn unblock_traffic(&mut self) -> Result<(), BackendError> {
        let src = adapters::find(&self.source).ok_or_else(|| other(format!("The adapter \"{}\" wasn't found. Is it connected?", self.source)))?;
        match &self.wfp {
            Some(w) => w.permit(&self.hotspot_ifs, src.if_index).map_err(other),
            None => Err(other("the hotspot is not running")),
        }
    }

    fn notice(&self) -> Option<String> {
        self.notice.clone()
    }

    fn list_devices(&mut self) -> Result<Vec<LiveDevice>, BackendError> {
        init_thread();
        let mgr = self.manager()?;
        let clients = mgr.GetTetheringClients().map_err(|e| other(format!("device list: {e}")))?;
        let mut out = Vec::new();
        for c in clients {
            let Some(mac) = normalise_mac(&c.MacAddress().map(|m| m.to_string_lossy()).unwrap_or_default()) else { continue };
            let (mut ip, mut hostname) = (None, None);
            if let Ok(names) = c.HostNames() {
                for n in names {
                    let raw = n.RawName().map(|r| r.to_string_lossy()).unwrap_or_default();
                    match n.Type() {
                        Ok(HostNameType::Ipv4) if ip.is_none() => ip = Some(raw),
                        Ok(HostNameType::DomainName) if hostname.is_none() && airhop_core::device::is_real_name(&raw) => hostname = Some(raw),
                        _ => {}
                    }
                }
            }
            out.push(LiveDevice { mac, ip, hostname, ..Default::default() });
        }
        let macs: Vec<String> = out.iter().map(|d| d.mac.clone()).collect();
        let usage = self.traffic.update(adapters::hotspot_octets(&self.hotspot_ifs), &macs);
        for (d, (rx, tx)) in out.iter_mut().zip(usage) {
            d.rx_bytes = rx;
            d.tx_bytes = tx;
        }
        Ok(out)
    }
}

/// Windows writes MAC addresses in several styles; the rest of Airhop uses `aa:bb:cc:dd:ee:ff`.
fn normalise_mac(raw: &str) -> Option<String> {
    let hex: String = raw.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_lowercase();
    if hex.len() != 12 {
        return None;
    }
    Some(hex.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).into_owned()).collect::<Vec<_>>().join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn macs(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn one_device_gets_all_the_traffic() {
        let mut t = Traffic::default();
        t.reset((100, 200));
        assert_eq!(t.update((100, 200), &macs(&["a"])), vec![(0, 0)]);
        assert_eq!(t.update((150, 500), &macs(&["a"])), vec![(50, 300)]);
        assert_eq!(t.update((160, 510), &macs(&["a"])), vec![(60, 310)]);
    }

    #[test]
    fn several_devices_are_not_guessed() {
        let mut t = Traffic::default();
        t.reset((0, 0));
        t.update((10, 10), &macs(&["a"]));
        // two connected: the new traffic is nobody's in particular
        assert_eq!(t.update((90, 90), &macs(&["a", "b"])), vec![(10, 10), (0, 0)]);
        // b leaves, a is alone again
        assert_eq!(t.update((95, 99), &macs(&["a"])), vec![(15, 19)]);
    }

    #[test]
    fn a_device_that_left_starts_from_zero() {
        let mut t = Traffic::default();
        t.reset((0, 0));
        t.update((10, 10), &macs(&["a"]));
        t.update((10, 10), &macs(&[]));
        assert_eq!(t.update((12, 15), &macs(&["a"])), vec![(2, 5)]);
    }

    #[test]
    fn mac_styles_are_normalised() {
        assert_eq!(normalise_mac("AA-BB-CC-DD-EE-01").as_deref(), Some("aa:bb:cc:dd:ee:01"));
        assert_eq!(normalise_mac("aabbccddee01").as_deref(), Some("aa:bb:cc:dd:ee:01"));
        assert_eq!(normalise_mac("AA:BB:CC:DD:EE:01").as_deref(), Some("aa:bb:cc:dd:ee:01"));
        assert_eq!(normalise_mac("nope"), None);
    }
}

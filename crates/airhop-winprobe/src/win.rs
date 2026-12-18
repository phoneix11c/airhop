//! Everything Windows-specific for the probe.

use std::{
    fmt::Write as _,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{HSTRING, GUID},
    Networking::{
        Connectivity::{ConnectionProfile, NetworkConnectivityLevel, NetworkInformation},
        NetworkOperators::{
            NetworkOperatorTetheringAccessPointConfiguration, NetworkOperatorTetheringManager,
            TetheringCapability, TetheringOperationalState, TetheringOperationStatus, TetheringWiFiAuthenticationKind,
            TetheringWiFiBand,
        },
    },
    Win32::{
        NetworkManagement::IpHelper::{
            GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
            GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
        },
        Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN},
        System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
        UI::Shell::IsUserAnAdmin,
    },
};

/// Collects output: printed as we go, and saved to the report file at the end.
struct Report(String);

impl Report {
    fn line(&mut self, s: impl AsRef<str>) {
        println!("{}", s.as_ref());
        let _ = writeln!(self.0, "{}", s.as_ref());
    }
    fn section(&mut self, title: &str) {
        self.line("");
        self.line(format!("=== {title} ==="));
    }
    fn save(&self) {
        let path = "airhop-probe-report.txt";
        match std::fs::write(path, &self.0) {
            Ok(()) => println!("\nReport saved to {path} (in the folder you ran this from). Please send that file."),
            Err(e) => println!("\n(could not save the report file: {e}; please copy the text above instead)"),
        }
    }
}

// ----------------------------------------------------------------------------------------------
// helpers

fn run_cmd(program: &str, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            let e = String::from_utf8_lossy(&o.stderr);
            if !e.trim().is_empty() {
                s.push_str(&e);
            }
            s.trim_end().to_string()
        }
        Err(e) => format!("(could not run {program}: {e})"),
    }
}

fn powershell(script: &str) -> String {
    run_cmd("powershell", &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
}

fn guid_string(g: &GUID) -> String {
    format!("{g:?}").to_lowercase()
}

fn is_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

// ----------------------------------------------------------------------------------------------
// adapters (GetAdaptersAddresses)

#[derive(Debug, Clone)]
struct Adapter {
    /// `{xxxxxxxx-xxxx-...}` lower-case, the same id the connection profiles use.
    guid: String,
    name: String,
    description: String,
    if_type: u32,
    up: bool,
    ipv4: Vec<String>,
    has_gateway: bool,
}

fn if_type_name(t: u32) -> &'static str {
    match t {
        6 => "Ethernet",
        71 => "Wi-Fi",
        23 => "PPP/VPN",
        131 => "Tunnel",
        243 | 244 => "Mobile broadband",
        24 => "Loopback",
        53 => "Virtual",
        _ => "other",
    }
}

fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u8> = Vec::new();
    for _ in 0..4 {
        buf.resize(size as usize, 0);
        let rc = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size)
        };
        if rc == 0 {
            break;
        }
        if rc != 111 {
            return vec![]; // ERROR_BUFFER_OVERFLOW (111) means "retry with `size`"; anything else is a failure
        }
    }
    let mut out = Vec::new();
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let a = unsafe { &*cur };
        let mut ipv4 = Vec::new();
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            let ua = unsafe { &*u };
            let sa = ua.Address.lpSockaddr;
            if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                let b = unsafe { sin.sin_addr.S_un.S_un_b };
                ipv4.push(format!("{}.{}.{}.{}", b.s_b1, b.s_b2, b.s_b3, b.s_b4));
            }
            u = ua.Next;
        }
        let to_string = |p: windows::core::PWSTR| if p.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } };
        out.push(Adapter {
            guid: unsafe { a.AdapterName.to_string().unwrap_or_default() }.to_lowercase(),
            name: to_string(a.FriendlyName),
            description: to_string(a.Description),
            if_type: a.IfType,
            up: a.OperStatus.0 == 1,
            ipv4,
            has_gateway: !a.FirstGatewayAddress.is_null(),
        });
        cur = a.Next;
    }
    out
}

/// Finds an adapter by (part of) its name, description or GUID.
fn find_adapter<'a>(list: &'a [Adapter], query: &str) -> Option<&'a Adapter> {
    let q = query.to_lowercase();
    list.iter()
        .find(|a| a.name.to_lowercase() == q || a.guid == q)
        .or_else(|| list.iter().find(|a| a.name.to_lowercase().contains(&q) || a.description.to_lowercase().contains(&q)))
}

// ----------------------------------------------------------------------------------------------
// connection profiles + tethering

fn capability_name(c: TetheringCapability) -> &'static str {
    match c {
        TetheringCapability::Enabled => "ENABLED (sharing from this connection is allowed)",
        TetheringCapability::DisabledByGroupPolicy => "disabled by group policy",
        TetheringCapability::DisabledByHardwareLimitation => "disabled by hardware limitation",
        TetheringCapability::DisabledByOperator => "disabled by operator",
        TetheringCapability::DisabledBySku => "disabled by this Windows edition",
        TetheringCapability::DisabledByRequiredAppNotInstalled => "disabled: required app not installed",
        TetheringCapability::DisabledDueToUnknownCause => "disabled, unknown cause",
        TetheringCapability::DisabledBySystemCapability => "disabled by system capability",
        _ => "unknown",
    }
}

fn state_name(s: TetheringOperationalState) -> &'static str {
    match s {
        TetheringOperationalState::On => "ON",
        TetheringOperationalState::Off => "off",
        TetheringOperationalState::InTransition => "in transition",
        _ => "unknown",
    }
}

fn status_name(s: TetheringOperationStatus) -> String {
    match s {
        TetheringOperationStatus::Success => "Success".into(),
        TetheringOperationStatus::WiFiDeviceOff => "WiFiDeviceOff (turn Wi-Fi on)".into(),
        TetheringOperationStatus::AlreadyOn => "AlreadyOn".into(),
        TetheringOperationStatus::OperationInProgress => "OperationInProgress".into(),
        TetheringOperationStatus::NetworkLimitedConnectivity => "NetworkLimitedConnectivity (source has no internet)".into(),
        TetheringOperationStatus::RadioRestriction => "RadioRestriction".into(),
        TetheringOperationStatus::BandInterference => "BandInterference".into(),
        other => format!("{other:?}"),
    }
}

fn connectivity_name(l: NetworkConnectivityLevel) -> &'static str {
    match l {
        NetworkConnectivityLevel::None => "none",
        NetworkConnectivityLevel::LocalAccess => "local access",
        NetworkConnectivityLevel::ConstrainedInternetAccess => "constrained internet",
        NetworkConnectivityLevel::InternetAccess => "INTERNET",
        _ => "unknown",
    }
}

struct Profile {
    profile: ConnectionProfile,
    name: String,
    adapter_guid: String,
}

fn profiles() -> Vec<Profile> {
    let mut out = Vec::new();
    let Ok(list) = NetworkInformation::GetConnectionProfiles() else { return out };
    for p in list {
        let name = p.ProfileName().map(|n| n.to_string_lossy()).unwrap_or_default();
        let adapter_guid = p
            .NetworkAdapter()
            .and_then(|a| a.NetworkAdapterId())
            .map(|g| format!("{{{}}}", guid_string(&g).trim_matches(|c| c == '{' || c == '}')))
            .unwrap_or_default();
        out.push(Profile { profile: p, name, adapter_guid });
    }
    out
}

fn profile_for_adapter<'a>(profiles: &'a [Profile], a: &Adapter) -> Option<&'a Profile> {
    profiles.iter().find(|p| p.adapter_guid == a.guid)
}

fn describe_access_point(r: &mut Report, mgr: &NetworkOperatorTetheringManager) {
    match mgr.GetCurrentAccessPointConfiguration() {
        Ok(cfg) => {
            r.line(format!("    configured SSID : {}", cfg.Ssid().map(|s| s.to_string_lossy()).unwrap_or_default()));
            let bands = [
                (TetheringWiFiBand::Auto, "auto"),
                (TetheringWiFiBand::TwoPointFourGigahertz, "2.4 GHz"),
                (TetheringWiFiBand::FiveGigahertz, "5 GHz"),
                (TetheringWiFiBand::SixGigahertz, "6 GHz"),
            ];
            let ok: Vec<&str> = bands.iter().filter(|(b, _)| cfg.IsBandSupported(*b).unwrap_or(false)).map(|(_, n)| *n).collect();
            r.line(format!("    bands supported : {}", ok.join(", ")));
            let auths = [
                (TetheringWiFiAuthenticationKind::Wpa2, "WPA2"),
                (TetheringWiFiAuthenticationKind::Wpa3TransitionMode, "WPA2+WPA3"),
                (TetheringWiFiAuthenticationKind::Wpa3, "WPA3"),
            ];
            let ok: Vec<&str> = auths.iter().filter(|(k, _)| cfg.IsAuthenticationKindSupported(*k).unwrap_or(false)).map(|(_, n)| *n).collect();
            r.line(format!("    security kinds  : {}", ok.join(", ")));
        }
        Err(e) => r.line(format!("    (could not read the access point settings: {e})")),
    }
}

// ----------------------------------------------------------------------------------------------
// read-only report

fn read_only_report(r: &mut Report) {
    r.section("Windows");
    r.line(run_cmd("cmd", &["/c", "ver"]));
    for v in ["ProductName", "DisplayVersion", "CurrentBuild", "UBR"] {
        let out = run_cmd("reg", &["query", r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "/v", v]);
        if let Some(l) = out.lines().find(|l| l.contains("REG_")) {
            r.line(format!("{}", l.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
    }
    r.line(format!("running as administrator: {}", is_admin()));

    r.section("Network adapters");
    let list = adapters();
    r.line(format!("{:<28} {:<10} {:<6} {:<8} {:<16} {}", "NAME", "TYPE", "UP", "GATEWAY", "IPV4", "DESCRIPTION / GUID"));
    for a in &list {
        r.line(format!(
            "{:<28} {:<10} {:<6} {:<8} {:<16} {} {}",
            a.name.chars().take(28).collect::<String>(),
            if_type_name(a.if_type),
            if a.up { "up" } else { "down" },
            if a.has_gateway { "yes" } else { "no" },
            a.ipv4.first().cloned().unwrap_or_default(),
            a.description,
            a.guid
        ));
    }

    r.section("Connections Windows can share from (connection profiles)");
    let profs = profiles();
    if profs.is_empty() {
        r.line("(no connection profiles)");
    }
    for p in &profs {
        let adapter = list.iter().find(|a| a.guid == p.adapter_guid);
        r.line(format!(
            "- profile \"{}\"  adapter: {}",
            p.name,
            adapter.map(|a| format!("{} ({})", a.name, if_type_name(a.if_type))).unwrap_or_else(|| format!("unknown {}", p.adapter_guid))
        ));
        r.line(format!(
            "    connectivity    : {}",
            p.profile.GetNetworkConnectivityLevel().map(connectivity_name).unwrap_or("?")
        ));
        r.line(format!(
            "    wifi={}  mobile-broadband={}",
            p.profile.IsWlanConnectionProfile().unwrap_or(false),
            p.profile.IsWwanConnectionProfile().unwrap_or(false)
        ));
        match NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&p.profile) {
            Ok(c) => r.line(format!("    can share from  : {}", capability_name(c))),
            Err(e) => r.line(format!("    can share from  : (error {e})")),
        }
    }
    r.line("");
    match NetworkInformation::GetInternetConnectionProfile() {
        Ok(p) => r.line(format!("Windows' current internet connection: \"{}\"", p.ProfileName().map(|n| n.to_string_lossy()).unwrap_or_default())),
        Err(e) => r.line(format!("no current internet connection profile ({e})")),
    }

    r.section("Hotspot (Mobile Hotspot) status and features");
    match NetworkInformation::GetInternetConnectionProfile().and_then(|p| NetworkOperatorTetheringManager::CreateFromConnectionProfile(&p)) {
        Ok(mgr) => {
            r.line(format!("state: {}", mgr.TetheringOperationalState().map(state_name).unwrap_or("?")));
            r.line(format!("connected devices: {}  (max {})", mgr.ClientCount().unwrap_or(0), mgr.MaxClientCount().unwrap_or(0)));
            describe_access_point(r, &mgr);
        }
        Err(e) => r.line(format!("(could not create the hotspot manager: {e})")),
    }

    r.section("Wi-Fi driver (netsh wlan show drivers)");
    r.line(run_cmd("netsh", &["wlan", "show", "drivers"]));

    r.section("Services");
    for s in ["SharedAccess", "icssvc", "WlanSvc"] {
        let out = run_cmd("sc", &["query", s]);
        let state = out.lines().find(|l| l.contains("STATE")).map(|l| l.trim().to_string()).unwrap_or_else(|| out.clone());
        r.line(format!("{s:<13} {state}"));
    }

    r.section("Internet Connection Sharing (ICS): current bindings");
    if is_admin() {
        r.line(powershell(ICS_LIST));
    } else {
        r.line("(not running as administrator; ICS details are skipped. Re-run from an elevated terminal for them.)");
    }
}

/// Lists every connection ICS knows with its sharing role.
const ICS_LIST: &str = r#"
$m = New-Object -ComObject HNetCfg.HNetShare
"{0,-30} {1,-44} {2,-14} {3}" -f 'NAME','DEVICE','STATUS','SHARING'
foreach ($c in $m.EnumEveryConnection) {
  $p = $m.NetConnectionProps.Invoke($c)
  $g = $m.INetSharingConfigurationForINetConnection.Invoke($c)
  $role = if ($g.SharingEnabled) { if ($g.SharingConnectionType -eq 0) { 'PUBLIC (source)' } else { 'PRIVATE (clients)' } } else { '-' }
  "{0,-30} {1,-44} {2,-14} {3}" -f $p.Name, $p.DeviceName, $p.Status, $role
}
"#;

// ----------------------------------------------------------------------------------------------
// experiment: start a real hotspot

struct Opts {
    try_hotspot: bool,
    source: Option<String>,
    target_adapter: Option<String>,
    ssid: String,
    password: String,
    seconds: u64,
    ics_source: Option<String>,
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts {
        try_hotspot: false,
        source: None,
        target_adapter: None,
        ssid: "airhop-test".into(),
        password: "airhop-test-123".into(),
        seconds: 40,
        ics_source: None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--try-hotspot" => o.try_hotspot = true,
            "--source" => o.source = Some(val()?),
            "--target-adapter" => o.target_adapter = Some(val()?),
            "--ssid" => o.ssid = val()?,
            "--password" => o.password = val()?,
            "--seconds" => o.seconds = val()?.parse().map_err(|_| "--seconds needs a number")?,
            "--ics-source" => o.ics_source = Some(val()?),
            "-h" | "--help" => return Err(USAGE.into()),
            other => return Err(format!("unknown option: {other}\n\n{USAGE}")),
        }
    }
    if o.ics_source.is_some() && !o.try_hotspot {
        return Err("--ics-source needs --try-hotspot".into());
    }
    if o.password.len() < 8 {
        return Err("--password must be at least 8 characters".into());
    }
    Ok(o)
}

const USAGE: &str = "airhop-winprobe [options]
  (no options)             read-only report: adapters, what Windows can share, hotspot features, sharing service
  --try-hotspot            START A REAL TEST HOTSPOT for --seconds, then stop it
      --source NAME        adapter to share from (name, part of the name, or GUID). Default: Windows' current internet connection
      --target-adapter N   Wi-Fi adapter to host the hotspot (needs a recent Windows 11), optional
      --ssid NAME          default: airhop-test
      --password PASS      default: airhop-test-123 (8+ characters)
      --seconds N          how long each phase lasts, default 40
      --ics-source NAME    EXPERIMENT (needs administrator): after the hotspot is up, make this adapter (for example your
                           VPN) the sharing source, wait, pause sharing, wait, resume, then restore everything";

fn wait_with_progress(r: &mut Report, mgr: &NetworkOperatorTetheringManager, seconds: u64, label: &str, stop: &Arc<AtomicBool>) {
    r.line(format!("[{label}] watching for {seconds} s. Connect a phone to the hotspot now; Ctrl+C ends early."));
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut last_count = u32::MAX;
    while Instant::now() < end && !stop.load(Ordering::Relaxed) {
        let count = mgr.ClientCount().unwrap_or(0);
        if count != last_count {
            r.line(format!("    connected devices: {count}"));
            if let Ok(clients) = mgr.GetTetheringClients() {
                for c in clients {
                    let mac = c.MacAddress().map(|m| m.to_string_lossy()).unwrap_or_default();
                    let hosts: Vec<String> = c
                        .HostNames()
                        .map(|h| h.into_iter().filter_map(|n| n.DisplayName().ok()).map(|n| n.to_string_lossy()).collect())
                        .unwrap_or_default();
                    r.line(format!("      - {mac}  {}", hosts.join(", ")));
                }
            }
            last_count = count;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Runs the ICS experiment as one PowerShell session so that it can always restore what it changed.
fn ics_script(public: &str, seconds: u64) -> String {
    // the name goes inside PowerShell single quotes: double any single quote
    let public = public.replace('\'', "''");
    format!(
        r#"
$ErrorActionPreference = 'Stop'
$m = New-Object -ComObject HNetCfg.HNetShare
function Conns {{ $l = @(); foreach ($c in $m.EnumEveryConnection) {{ $p = $m.NetConnectionProps.Invoke($c); $g = $m.INetSharingConfigurationForINetConnection.Invoke($c); $l += [pscustomobject]@{{C=$c;P=$p;G=$g}} }}; $l }}
$all = Conns
# what Windows set up for the hotspot: the connected Wi-Fi Direct virtual adapter is the PRIVATE side
$private = $all | Where-Object {{ $_.P.DeviceName -like '*Wi-Fi Direct Virtual*' -and $_.P.Status -eq 2 }} | Select-Object -First 1
if (-not $private) {{ throw 'no connected "Wi-Fi Direct Virtual Adapter" found (is the hotspot on?)' }}
$src = $all | Where-Object {{ $_.P.Name -eq '{public}' -or $_.P.DeviceName -like '*{public}*' }} | Select-Object -First 1
if (-not $src) {{ throw 'source adapter "{public}" not found in the ICS connection list' }}
$saved = $all | Where-Object {{ $_.G.SharingEnabled }} | ForEach-Object {{ [pscustomobject]@{{Name=$_.P.Name; Type=$_.G.SharingConnectionType}} }}
"hotspot (private) side : $($private.P.Name)  [$($private.P.DeviceName)]"
"requested source       : $($src.P.Name)  [$($src.P.DeviceName)]  status=$($src.P.Status)"
"ICS roles before       : " + (($saved | ForEach-Object {{ "$($_.Name)=" + $(if ($_.Type -eq 0) {{ 'public' }} else {{ 'private' }}) }}) -join ', ')
function ClearAll {{ foreach ($x in (Conns)) {{ if ($x.G.SharingEnabled) {{ $x.G.DisableSharing() }} }} }}
function Restore {{
  ClearAll
  foreach ($s in ($saved | Sort-Object Type)) {{
    $x = (Conns) | Where-Object {{ $_.P.Name -eq $s.Name }} | Select-Object -First 1
    if ($x) {{ try {{ $x.G.EnableSharing($s.Type) }} catch {{ "restore warning for $($s.Name): $_" }} }}
  }}
}}
try {{
  # PHASE 1: our source becomes the PUBLIC side
  ClearAll
  $src.G.EnableSharing(0)
  $private.G.EnableSharing(1)
  "[{{0:HH:mm:ss}}] PHASE 1: sharing from '$($src.P.Name)'. Check the phone's internet (an IP lookup page should show the source's address)." -f (Get-Date)
  Start-Sleep -Seconds {seconds}
  # PHASE 2: pause = sharing switched off, hotspot stays up
  (Conns | Where-Object {{ $_.P.Name -eq $src.P.Name }}).G.DisableSharing()
  "[{{0:HH:mm:ss}}] PHASE 2: PAUSED (sharing off, hotspot still on). The phone should now have NO internet." -f (Get-Date)
  Start-Sleep -Seconds {seconds}
  # PHASE 3: resume
  $x = (Conns) | Where-Object {{ $_.P.Name -eq $src.P.Name }}
  $x.G.EnableSharing(0)
  "[{{0:HH:mm:ss}}] PHASE 3: RESUMED. The phone's internet should come back." -f (Get-Date)
  Start-Sleep -Seconds {seconds}
}} finally {{
  Restore
  "[{{0:HH:mm:ss}}] restored the previous sharing setup." -f (Get-Date)
}}
"#
    )
}

fn try_hotspot(r: &mut Report, o: &Opts) {
    r.section("EXPERIMENT: start a real hotspot");
    let list = adapters();
    let profs = profiles();

    // which connection do we share from?
    let profile: ConnectionProfile = match &o.source {
        Some(q) => {
            let Some(a) = find_adapter(&list, q) else {
                r.line(format!("no adapter matches \"{q}\". Adapters: {}", list.iter().map(|a| a.name.clone()).collect::<Vec<_>>().join(", ")));
                return;
            };
            r.line(format!("source adapter: {} ({}, {})", a.name, if_type_name(a.if_type), a.description));
            match profile_for_adapter(&profs, a) {
                Some(p) => {
                    r.line(format!("its connection profile: \"{}\"", p.name));
                    p.profile.clone()
                }
                None => {
                    r.line("this adapter has NO connection profile in Windows (typical for some VPN adapters), so Windows' own hotspot cannot use it directly.");
                    r.line("-> use the Windows internet connection for the hotspot and try --ics-source to bind this adapter afterwards.");
                    match NetworkInformation::GetInternetConnectionProfile() {
                        Ok(p) => p,
                        Err(e) => {
                            r.line(format!("and there is no internet connection profile either ({e}); stopping."));
                            return;
                        }
                    }
                }
            }
        }
        None => match NetworkInformation::GetInternetConnectionProfile() {
            Ok(p) => {
                r.line(format!("source: Windows' current internet connection \"{}\"", p.ProfileName().map(|n| n.to_string_lossy()).unwrap_or_default()));
                p
            }
            Err(e) => {
                r.line(format!("no internet connection profile ({e}); stopping."));
                return;
            }
        },
    };

    if let Ok(c) = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile) {
        r.line(format!("sharing capability: {}", capability_name(c)));
    }

    // create the manager, optionally choosing which Wi-Fi adapter hosts the hotspot
    let mgr = match &o.target_adapter {
        Some(t) => {
            let Some(a) = find_adapter(&list, t) else {
                r.line(format!("no adapter matches \"{t}\"; stopping."));
                return;
            };
            r.line(format!("hotspot adapter requested: {} ({})", a.name, a.description));
            let wanted = a.guid.trim_matches(|c| c == '{' || c == '}').to_string();
            // the Wi-Fi adapters Windows knows, matched by GUID
            let found = windows::Devices::WiFi::WiFiAdapter::FindAllAdaptersAsync()
                .and_then(|op| op.join())
                .map(|v| {
                    v.into_iter()
                        .filter_map(|w| w.NetworkAdapter().ok())
                        .find(|na| na.NetworkAdapterId().map(|g| guid_string(&g).trim_matches(|c| c == '{' || c == '}') == wanted).unwrap_or(false))
                });
            match found {
                Ok(Some(na)) => match NetworkOperatorTetheringManager::CreateFromConnectionProfileWithTargetAdapter(&profile, &na) {
                    Ok(m) => {
                        r.line("using CreateFromConnectionProfileWithTargetAdapter (the hotspot is hosted on that adapter)");
                        m
                    }
                    Err(e) => {
                        r.line(format!("CreateFromConnectionProfileWithTargetAdapter failed: {e} (needs a recent Windows 11); stopping."));
                        return;
                    }
                },
                Ok(None) => {
                    r.line("that adapter is not a Wi-Fi adapter Windows can host a hotspot on; stopping.");
                    return;
                }
                Err(e) => {
                    r.line(format!("could not list Wi-Fi adapters: {e}; stopping."));
                    return;
                }
            }
        }
        None => match NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile) {
            Ok(m) => m,
            Err(e) => {
                r.line(format!("CreateFromConnectionProfile failed: {e}"));
                return;
            }
        },
    };
    r.line(format!("hotspot state before: {}", mgr.TetheringOperationalState().map(state_name).unwrap_or("?")));

    // configure name and password
    let cfg = match NetworkOperatorTetheringAccessPointConfiguration::new() {
        Ok(c) => c,
        Err(e) => {
            r.line(format!("could not create the access point settings: {e}"));
            return;
        }
    };
    let _ = cfg.SetSsid(&HSTRING::from(o.ssid.as_str()));
    let _ = cfg.SetPassphrase(&HSTRING::from(o.password.as_str()));
    let _ = cfg.SetBand(TetheringWiFiBand::Auto);
    match mgr.ConfigureAccessPointAsync(&cfg).and_then(|op| op.join()) {
        Ok(()) => r.line(format!("configured: SSID \"{}\", password \"{}\"", o.ssid, o.password)),
        Err(e) => {
            r.line(format!("ConfigureAccessPointAsync failed: {e}"));
            return;
        }
    }

    // start
    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        let _ = ctrlc::set_handler(move || s.store(true, Ordering::Relaxed));
    }
    r.line("starting the hotspot...");
    let started = Instant::now();
    match mgr.StartTetheringAsync().and_then(|op| op.join()) {
        Ok(res) => {
            let status = res.Status().unwrap_or(TetheringOperationStatus::Unknown);
            let extra = res.AdditionalErrorMessage().map(|m| m.to_string_lossy()).unwrap_or_default();
            r.line(format!("StartTethering result: {}{}  (took {:.1} s)", status_name(status), if extra.is_empty() { String::new() } else { format!(" - {extra}") }, started.elapsed().as_secs_f32()));
            if status != TetheringOperationStatus::Success && status != TetheringOperationStatus::AlreadyOn {
                return;
            }
        }
        Err(e) => {
            r.line(format!("StartTetheringAsync failed: {e}"));
            return;
        }
    }
    r.line(format!("hotspot state now: {}", mgr.TetheringOperationalState().map(state_name).unwrap_or("?")));

    match &o.ics_source {
        None => wait_with_progress(r, &mgr, o.seconds, "hotspot on", &stop),
        Some(src) => {
            if !is_admin() {
                r.line("the ICS experiment needs administrator rights; skipping it. Re-run from an elevated terminal.");
                wait_with_progress(r, &mgr, o.seconds, "hotspot on", &stop);
            } else {
                r.line(format!("running the ICS experiment with source \"{src}\" ({} s per phase)...", o.seconds));
                // watch the device list in the background while the script runs
                let out = powershell(&ics_script(src, o.seconds));
                r.line(out);
                r.line(format!("devices connected at the end: {}", mgr.ClientCount().unwrap_or(0)));
            }
        }
    }

    r.line("stopping the hotspot...");
    match mgr.StopTetheringAsync().and_then(|op| op.join()) {
        Ok(res) => r.line(format!("StopTethering result: {}", status_name(res.Status().unwrap_or(TetheringOperationStatus::Unknown)))),
        Err(e) => r.line(format!("StopTetheringAsync failed: {e}  (turn the hotspot off in Settings > Network & internet > Mobile hotspot)")),
    }
    r.line(format!("hotspot state after: {}", mgr.TetheringOperationalState().map(state_name).unwrap_or("?")));
}

pub fn run() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            println!("{e}");
            std::process::exit(2);
        }
    };
    // WinRT needs the apartment set up first.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

    let mut report = Report(String::new());
    report.line(format!("Airhop Windows probe {}", env!("CARGO_PKG_VERSION")));
    read_only_report(&mut report);
    if opts.try_hotspot {
        try_hotspot(&mut report, &opts);
    } else {
        report.line("");
        report.line("This was the read-only report. To try a real test hotspot: airhop-winprobe --try-hotspot --source \"<adapter name>\"");
    }
    report.save();
}

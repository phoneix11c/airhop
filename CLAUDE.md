# Airhop: handoff and working notes

Read this first. It is written for the next coding agent (and for people) picking up the project. The previous session ran
on a Linux (Fedora) machine, which could **not** build or run Windows code. **You are probably on the Windows PC now: the
current job is to test and build the Windows version.** See "Where we are right now".

## What Airhop is

Open-source (GPL-3.0-only) Rust app, in the spirit of Connectify Hotspot: share **one chosen network adapter** (Ethernet, Wi-Fi,
a VPN such as OpenVPN/WireGuard/Speedify, mobile broadband) as a Wi-Fi hotspot, with the user's own name and password.
Only that adapter's traffic is shared. **If the chosen adapter's link goes down, sharing pauses** (hotspot stays up, client
traffic is blocked, no fallback to another adapter) and resumes when it is back. This is the core promise; keep it.

- Linux: **done and released** (v1.0.4, v1.0.5). Tested on Fedora (Intel Wi-Fi) and the `.deb` on Ubuntu 24.04.
- Windows: **in progress** (diagnostic step done, real app not started). macOS: planned last, best effort (no public API to
  create an access point there).
- Packages are unsigned. Target: Windows 10+ `.exe` installer, macOS 12+ `.dmg`, `.deb`, `.rpm`.

## Where we are right now (Windows)

1. `crates/airhop-winprobe` is a command-line diagnostic (no window) that reports what a Windows PC can do, and has opt-in
   experiments that start a real throwaway hotspot. It is built by `.github/workflows/windows-probe.yml` on GitHub and
   built fine (run #1 succeeded). It has **not been run on Windows yet**. That run is the next step.
2. The real Windows app is **not written**. Do not start it before reading the probe results: Windows has several
   incompatible ways to make a hotspot and the right one depends on the Windows version, the Wi-Fi driver and whether a VPN
   can be the source.

### Run the probe (on the Windows PC, PowerShell as administrator)

```
cargo build --release -p airhop-winprobe          # or download the "airhop-winprobe" artifact from the GitHub Action
.\target\release\airhop-winprobe.exe                                  # read-only report, changes nothing
.\target\release\airhop-winprobe.exe --try-hotspot --source "Ethernet"   # real test hotspot "airhop-test" / "airhop-test-123"
.\target\release\airhop-winprobe.exe --try-hotspot --source "Ethernet" --ics-source "<VPN adapter name>"
```
Each run writes `airhop-probe-report.txt` in the current folder (the second and third runs overwrite it: copy it between runs).
Options: `--seconds N` (phase length, default 40), `--ssid`, `--password`, `--target-adapter` (host the hotspot on a specific
Wi-Fi adapter; needs a recent Windows 11). Full options: `airhop-winprobe --help`. Details also in `docs/WINDOWS.md`.

The VPN experiment runs three phases (sharing / paused / resumed) and needs a person with a phone to note what a "what is my
IP" page shows in each phase. If you are an agent on the Windows PC, **ask the user to do the phone part** and report back.

### What to look for in the results, and what it decides

| Question | Where to look | If yes | If no |
|---|---|---|---|
| Does Windows allow sharing from the adapter (Ethernet / Wi-Fi / mobile)? | report: "can share from : ENABLED" per profile; `--try-hotspot` result `Success` | Mobile Hotspot API is the base for the access point | Investigate the status code (`WiFiDeviceOff`, `NetworkLimitedConnectivity`, ...); consider netsh hosted network (deprecated, driver dependent) |
| Does a VPN adapter have a connection profile? | "Connections Windows can share from" lists it with a capability | Use Mobile Hotspot directly for it | Bind it with ICS after the hotspot is up (`--ics-source`) |
| Does the ICS rebinding work and does the phone get the **VPN's** IP in phase 1? | `--ics-source` output + phone | ICS is the source-selection mechanism | Rethink VPN sharing (see "Open questions") |
| Does **pause** (phase 2: sharing off, hotspot still on) cut the phone's internet and **resume** (phase 3) restore it? | phone | Use `DisableSharing`/`EnableSharing` as the pause/resume | Need another kill switch, e.g. Windows Firewall/WFP rules on the hotspot subnet |
| Which bands/security does the card support, can it host the hotspot while connected to Wi-Fi? | "Hotspot (Mobile Hotspot) status and features", `netsh wlan show drivers` | Offer those options in the GUI | Hide the options |
| Does `--target-adapter` work (choose which Wi-Fi adapter hosts)? | `--try-hotspot --target-adapter ...` | Offer the "Hotspot adapter" dropdown on Windows | Hide it on Windows |

## The user and how to work with them

- Wants a **simple, practical** app, not "so many fancy things". Prefers concise answers and plain language.
- **Git is the user's.** Do not commit, push or tag unless asked, and do not volunteer commit messages (they will ask). Do not
  change commit attribution. Do not rewrite history.
- **Versioning:** the workspace version is the single `version = "x.y.z"` in the root `Cargo.toml` (currently **1.0.6**: the user asked for this bump when the Linux package CI was added). During
  the Windows work **do not bump per change** unless the user asks. When the user confirms everything works on Windows, bump to **1.2.0**, rebuild,
  and write `docs/releases/v1.2.0.md` (copy the style of `docs/releases/v1.0.6.md`; update the "Latest release" line in
  `README.md`). After that, the rule returns to "bump the last number with every change" until the user says otherwise.
- Be honest about what was and was not verified. State clearly when something was only type-checked or simulated.
- Ask before destructive or outward-facing actions (anything touching the user's machine settings, network, or accounts).

## Repository map

```
Cargo.toml                workspace; the version is the `version =` line under [workspace.package] (find it with grep, do not
                          rely on a line number: it moves); [profile.release] strip + thin LTO
.cargo/config.toml        Windows: static C runtime (no VC++ redistributable needed)
crates/
  airhop-core/            shared: adapter model, HotspotConfig + validation, state machine, IPC messages (ipc.rs),
                          device model + naming (device.rs), Backend trait (backend.rs), blocking socket client (client.rs, unix only today)
  airhop-daemon/          the privileged service (Linux today): controller.rs (pause/resume policy, owns the backend),
                          service.rs (lifecycle + socket server), auth.rs (polkit), autostart.rs, devices.rs (history),
                          friendly.rs (plain-language errors), state_file.rs, linux/ (adapters, monitor, plan, apply = hostapd/dnsmasq/nft)
  airhop-gui/             Slint desktop app: ui/main.slint, src/main.rs (thin client), form.rs, settings.rs, password.rs
  airhop-cli/             `airhop` command-line client
  airhop-winprobe/        Windows diagnostic (this is what is being tested now)
packaging/
  linux/                  systemd units, polkit policy, .desktop, icon, dev installer
  rpm/ deb/ build-packages.sh   builds .rpm and .deb from release binaries (Linux only)
docs/                     ARCHITECTURE.md, ROADMAP.md, WINDOWS.md, releases/, screenshots/
.github/workflows/        windows-probe.yml (builds the probe .exe); linux-packages.yml (tests, builds the .deb on Ubuntu 24.04
                          and the .rpm on Fedora, installs and removes each, collects them with SHA256SUMS as the
                          "airhop-linux-packages" artifact; runs on push to main, pull requests and manually)
```

## How the Linux version works (the model to mirror on Windows)

Split design: an **elevated service** does everything privileged; an **unprivileged GUI/CLI** talks to it over a local socket
(`/run/airhop/airhop.sock`, one JSON message per line, types in `airhop-core/src/ipc.rs`). Read-only requests are open;
Start/Stop/device changes are authorised per request (polkit on Linux). The service starts on demand (systemd socket activation)
and the hotspot keeps running if the window closes.

Key behaviours that must carry over:
- **Kill switch / fail closed.** The hotspot starts with traffic blocked; traffic is allowed only through the chosen adapter;
  a failed block means the hotspot refuses to start (`controller.rs`). Pause on link-down, resume with retries.
- **One thread owns the backend** while a hotspot runs; the service sends it commands over a channel (`Command` in `controller.rs`).
- `Backend` trait (`airhop-core/src/backend.rs`): `list_adapters`, `start_ap`, `stop_ap`, `route_via`, `block_traffic`,
  `unblock_traffic`, plus `notice`, `list_devices` (live devices), `set_device_blocked`, `ready_to_start`.
- **Device history and names** live in the service (`devices.rs`): remembered across sessions, lifetime data, blocked devices
  stay blocked, names from your own name > DHCP hostname > maker (IEEE vendor list) > OS hint > fallback.
- **Start at boot:** the service saves the hotspot config to its state dir and enables its own unit; on a one-card laptop it waits
  for the Wi-Fi to connect first (one card can only use one channel), then retries.
- **Plain-language errors:** `friendly.rs` maps raw failures to "cause + what to do" and keeps the raw text as "Details".
- GUI saves its settings (including the password) in the user's config dir with private permissions; the first-run password is
  random (`password.rs`); nothing is hard-coded.
- Everything user-supplied that reaches a root process is validated (`HotspotConfig::validate`, `valid_mac`, `clean_name`).
  Keep that discipline on Windows (the service runs as SYSTEM).

More in `docs/ARCHITECTURE.md`.

## Plan for the real Windows app (after the probe results)

Working approach (confirm with the probe): **Mobile Hotspot API** (`Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager`,
no admin) creates the access point; **Internet Connection Sharing** (`INetSharingManager`, admin) selects the source adapter,
which is how a VPN becomes the source. Same split design: a **Windows service (LocalSystem)** + unprivileged GUI/CLI.

Stages:
1. **Make the shared crates build on Windows.** Today these are Unix-only and must be gated or abstracted:
   `airhop-core/src/client.rs` (`UnixStream`; on Windows a named pipe can be opened with `std::fs::OpenOptions` as a file),
   `airhop-daemon/src/service.rs` (`UnixListener`, `peer_cred`), `auth.rs` (polkit, `SO_PEERCRED`), `state_file.rs` and
   `devices.rs` (`std::os::unix::fs` permissions), `main.rs` (`#[cfg(target_os = "linux")]` everywhere), `linux/` backend,
   `airhop-gui/src/settings.rs` (unix permissions), `password.rs` (`/dev/urandom`: use the `getrandom` crate), `main.rs`
   (`set_xdg_app_id` is unix-only; the offline hint mentions `systemctl`). Keep `controller.rs`, `devices.rs` logic, `friendly.rs`
   (add Windows cases), `form.rs` and the Slint UI shared.
2. **IPC on Windows:** named pipe `\\.\pipe\airhop`, ACL allowing authenticated local users, reject remote clients;
   authorisation = interactive local user (Mobile Hotspot itself needs no admin), service does the privileged ICS part.
3. **Windows backend** (`airhop-daemon/src/windows/`): adapters via `GetAdaptersAddresses` (a working version is in
   `airhop-winprobe/src/win.rs`: reuse it), link monitor (poll or `NotifyIpInterfaceChange`), hotspot via WinRT, source via ICS
   (use the COM interfaces in `windows::Win32::NetworkManagement::WindowsFirewall`; the probe uses PowerShell as a quick test only),
   pause/resume per the probe results, device list from `GetTetheringClients`.
4. **Windows service** (`windows-service` crate), state dir `%ProgramData%\Airhop` locked down with `icacls`
   (SYSTEM + Administrators), start at boot via the service start type (`sc config ... start= auto`).
5. **Installer:** an `.exe` installer (Inno Setup is the likely choice) that installs the service, GUI, CLI, Start-menu shortcut
   and icon (`packaging/linux/airhop.svg/png` are the icon sources); build it in GitHub Actions.
6. **GUI on Windows:** the Slint GUI should work as is once the transport is abstracted; hide options Windows cannot honour
   (see the table in `docs/WINDOWS.md`; expected unavailable: hidden SSID, max devices, channel, custom DNS, per-device block).
7. Docs, README (Windows install), release notes, then the **1.2.0** bump once the user confirms it all works on Windows.

### Open questions the probe should answer
- Can a VPN adapter (OpenVPN TAP/Wintun, WireGuard, Speedify) be the ICS source reliably, and does ICS survive the VPN
  reconnecting (the adapter and its GUID can change)?
- Is ICS "disable = pause" a real kill switch, or can client traffic leak through another adapter? If it can leak, add a Windows
  Firewall rule set for the hotspot subnet.
- Does starting the Mobile Hotspot through the API from a service/background process work (it may need a user session)?
- Wi-Fi + hotspot on the **same** card at the same time (single-channel limit, like Linux) and 5 GHz behaviour.

## Build, test and verification notes

- Linux: `cargo build --workspace`, `cargo test --workspace` (about 91 tests; most logic, including the service over a real socket,
  is tested without root). Release packages: `cargo build --release && packaging/build-packages.sh all` (needs `rpmbuild`; the
  `.deb` is assembled with `ar`/`tar`; the script wipes `target/packaging`; build paths with spaces break rpm, the script handles it).
- Windows: `cargo build --release` (needs Rust + Visual Studio Build Tools "Desktop development with C++"). On Linux you can still
  type-check Windows code: `rustup target add x86_64-pc-windows-msvc && cargo check -p <crate> --target x86_64-pc-windows-msvc`.
- Windows API crate: `windows` **0.101**. Notable differences from older docs: `HSTRING` has no `Display` (use `.to_string_lossy()`),
  async operations block with `.join()`, WinRT needs `RoInitialize` first. Read the crate source under `~/.cargo/registry` (or
  `%USERPROFILE%\.cargo\registry`) rather than guessing signatures.
- Keep Rust 1.80 compatibility (the workspace declares it): e.g. no `Option::is_none_or`, no `AtomicU32::try_update`.
- GUI visual checks: Slint can render a window to an image (`window().take_snapshot()`); the previous session used a temporary
  "demo hook" in `airhop-gui/src/main.rs` for screenshots and always removed it afterwards. Never leave demo code in.
- Do not hide failures: show the raw detail under a plain-language message.

## Deferred on purpose (the user said "later"; do not build unless asked)

QR code to join, "Automatic" source (best working connection), wired router mode, bridged mode, repeater mode, gaming mode,
custom address range / fixed IPs, local-network access switches, per-device speed limits. Also: a way for the GUI to show whether
start-at-boot is really on (it currently shows what was last saved in the app).

## Known gaps

- Nothing in `airhop-winprobe` has run on Windows yet.
- DHCP vendor-class hints (OS guess) depend on dnsmasq's `--log-dhcp` format; the parser is tolerant and only verified against a sample.
- 4G/5G adapters should work as a source on Linux but were never tried.
- GitHub Actions shows a harmless Node.js 20 deprecation warning for `actions/checkout@v4` and `actions/upload-artifact@v4`;
  raise the versions when the real Windows installer workflow is written (`linux-packages.yml` already uses checkout v7,
  upload-artifact v7, download-artifact v8).

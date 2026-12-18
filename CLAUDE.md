# Airhop: handoff and working notes

Read this first. It is written for the next coding agent (and for people) picking up the project. Linux was built on a
Fedora machine; Windows was then built and tested on a Windows 11 PC (see "Where we are right now").

## What Airhop is

Open-source (GPL-3.0-only) Rust app, in the spirit of Connectify Hotspot: share **one chosen network adapter** (Ethernet, Wi-Fi,
a VPN such as OpenVPN/WireGuard/Speedify, mobile broadband) as a Wi-Fi hotspot, with the user's own name and password.
Only that adapter's traffic is shared. **If the chosen adapter's link goes down, sharing pauses** (hotspot stays up, client
traffic is blocked, no fallback to another adapter) and resumes when it is back. This is the core promise; keep it.

- Linux: **done and released** (v1.0.4, v1.0.5). Tested on Fedora (Intel Wi-Fi) and the `.deb` on Ubuntu 24.04.
- Windows: **done** (first release 1.2.0; **1.2.3 was tested again on a Windows PC by the user and works**). Tested on
  Windows 11, Intel Wi-Fi, sharing from Wi-Fi and VPN adapters. macOS: planned last, best effort (no public API to create an access point there).
- Packages are unsigned. Target: Windows 10+ `.exe` installer, macOS 12+ `.dmg`, `.deb`, `.rpm`.

## Where we are right now (Windows)

The Windows app is written, installs from `Airhop-<version>-windows-x64-setup.exe` and was confirmed working by the user
(hotspot from Wi-Fi and from a VPN, kill switch, devices list, data used). Full description: `docs/WINDOWS.md`.

How it works, in short:
- **Mobile Hotspot** (`NetworkOperatorTetheringManager`) makes the access point.
- **Windows Filtering Platform** rules (`crates/airhop-daemon/src/win/wfp.rs`) are the kill switch and the "only this adapter"
  rule: persistent block filters for the hotspot's virtual adapters, plus permit filters (dynamic session, so they vanish
  if the service dies) to and from the chosen source adapter. Pause = remove the permits.
- **ICS does not work** for this (the plan in older notes): while Mobile Hotspot is on, ICS shows no roles and refuses
  to enable sharing (`0x80040201`); an ICS "pause" would only look like it worked. Do not go back to it.
- A Windows service (`AirhopService`, LocalSystem) runs the same controller as Linux; GUI/CLI talk over the named pipe
  `\\.\pipe\airhop`. State in `%ProgramData%\Airhop`.
- Build the installer: `packaging\windows\build-installer.ps1` (needs Inno Setup 6). Workflow:
  `.github/workflows/windows-installer.yml` (it was fixed after its first runs on GitHub; look at the latest run before relying on it).

Lessons (each cost a crash): keep the multi-threaded COM apartment alive for the whole process (`CoIncrementMTAUsage` in
`win/mod.rs`) or the second hotspot start crashes; run elevated tests with `airhop-daemon --service` in an administrator
terminal, and stop it before using the installed service (the pipe has one owner).

Not tested: Windows 10, other Wi-Fi cards (WPA3, 6 GHz), a VPN whose adapter has no connection profile and no default route
(then the hotspot has no internet and, by design, no fallback), start at boot after a real reboot, upgrading over an older
install and the GitHub installer workflow.

Verified on Linux after the shared-code changes (2026-12-18): the workspace builds without warnings, all 92 tests pass, the
daemon, CLI and GUI run, and a locked release build produces both packages. The Linux packages workflow
(`linux-packages.yml`) was confirmed by the user to build the `.rpm` and `.deb` on GitHub.

Known limits on Windows: no per-device block, no hidden network/channel/max devices/custom DNS, no hotspot-adapter choice;
data used is exact only while one device is connected (Windows counts the hotspot adapter, not each device); a fraction of a
second between the hotspot coming up and the block rules.

## The user and how to work with them

- Wants a **simple, practical** app, not "so many fancy things". Prefers concise answers and plain language.
- **Git is the user's.** Do not commit, push or tag unless asked, and do not volunteer commit messages (they will ask). Do not
  change commit attribution. Do not rewrite history.
- **Versioning:** the workspace version is the single `version = "x.y.z"` in the root `Cargo.toml` (currently **1.2.3**; 1.2.0 was the first Windows
  release, see `docs/releases/v1.2.0.md`). The rule is "bump the last number with every change" until the user says
  otherwise: bump, rebuild the Linux packages, write `docs/releases/v<version>.md`, and update the "Latest release" line in
  the README. Change the version by matching its **text** (`sed -i 's/^version = "1.2.3"$/version = "1.2.4"/' Cargo.toml`), never
  by line number: adding a crate has already moved it once and a line-number edit silently did nothing.
- Be honest about what was and was not verified. State clearly when something was only type-checked or simulated.
- Ask before destructive or outward-facing actions (anything touching the user's machine settings, network, or accounts).

## Repository map

```
Cargo.toml                workspace; the version is the `version =` line under [workspace.package]; [profile.release] strip + thin LTO
.cargo/config.toml        Windows: static C runtime (no VC++ redistributable needed)
crates/
  airhop-core/            shared: adapter model, HotspotConfig + validation, state machine, IPC messages (ipc.rs),
                          device model + naming (device.rs), Backend trait (backend.rs), blocking socket client (client.rs, unix only today)
  airhop-daemon/          the privileged service (Linux today): controller.rs (pause/resume policy, owns the backend),
                          service.rs (lifecycle + socket server), auth.rs (polkit), autostart.rs, devices.rs (history),
                          friendly.rs (plain-language errors), state_file.rs, linux/ (adapters, monitor, plan, apply = hostapd/dnsmasq/nft)
  airhop-gui/             Slint desktop app: ui/main.slint, src/main.rs (thin client), form.rs, settings.rs, password.rs
  airhop-cli/             `airhop` command-line client
  airhop-winprobe/        Windows diagnostic (read-only report; --try-hotspot starts a throwaway hotspot)
  (airhop-daemon/src/win/ is the Windows backend: adapters, Mobile Hotspot backend, wfp, pipe server, service)
packaging/
  linux/                  systemd units, polkit policy, .desktop, icon, dev installer
  rpm/ deb/ build-packages.sh   builds .rpm and .deb from release binaries (Linux only)
  windows/                Inno Setup script, build-installer.ps1, icon
docs/                     ARCHITECTURE.md, ROADMAP.md, WINDOWS.md, releases/, screenshots/
.github/workflows/        windows-probe.yml (builds the probe .exe), windows-installer.yml (builds the installer)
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

- See "Not tested" under "Where we are right now" for what was not verified on Windows.
- DHCP vendor-class hints (OS guess) depend on dnsmasq's `--log-dhcp` format; the parser is tolerant and only verified against a sample.
- 4G/5G adapters should work as a source on Linux but were never tried.
- GitHub Actions shows a harmless Node.js 20 deprecation warning for `actions/checkout@v4`, `actions/upload-artifact@v4`
  and `softprops/action-gh-release@v2` in both installer workflows; raise the versions when convenient (checkout and
  upload-artifact were at v7 in 2026-12).
- Done in 1.2.3 and **tested by the user on a Windows PC (reported working)**: the service checks that `C:\ProgramData\Airhop` is a real folder owned by
  SYSTEM or Administrators before using it, and moves anything else aside (`win/statedir.rs`; its tests run on the GitHub
  Windows runner). To re-test by hand: as a normal user create `C:\ProgramData\Airhop` with a file in it, run
  `sc stop AirhopService` then `sc start AirhopService` in an administrator terminal, and check that the folder was renamed to
  `Airhop.untrusted-<time>`, that a new `Airhop` exists, that `icacls C:\ProgramData\Airhop` lists only SYSTEM and
  Administrators, and that the planted file is not in it.
- Not done, hardening ideas: the firewall rules cover IPv4 forwarding only (test whether the hotspot hands out IPv6 while
  sharing a VPN); the pipe lets any signed-in user control the hotspot (could be narrowed to interactive users).

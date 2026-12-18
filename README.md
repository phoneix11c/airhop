# Airhop

**Share one network connection as a Wi-Fi hotspot, and only that connection.**

Airhop is an open-source hotspot app in the spirit of [Connectify Hotspot](https://connectify.me/),
built in Rust for Linux and Windows (macOS is planned). Pick **one** network adapter,
such as Ethernet, Wi-Fi, OpenVPN, WireGuard or Speedify, and Airhop shares *only that adapter's
traffic* over a hotspot with the name and password you choose.

If the chosen adapter loses its link (for example your VPN disconnects while the computer still has
internet), sharing **pauses**: the hotspot stays up, client traffic is blocked, and nothing leaks out
through another adapter. When the adapter comes back, sharing resumes on its own.

<p align="center">
  <img src="docs/screenshots/idle.png" width="250" alt="Choosing an internet source and hotspot settings">
  <img src="docs/screenshots/sharing.png" width="250" alt="Hotspot is on">
  <img src="docs/screenshots/paused.png" width="250" alt="Sharing paused because the source adapter lost its link">
</p>

> Airhop is an independent project. It is not affiliated with or endorsed by Connectify.

## Status

| Platform | Status |
|---|---|
| **Linux** | Working. Developed on Fedora with an Intel Wi-Fi card. The `.deb` has also been installed and run on Ubuntu 24.04. Other distributions should work but are untested. |
| **Windows 10+** | Working. Tested on Windows 11 with an Intel Wi-Fi card, sharing from Wi-Fi and from VPN adapters (checked again with 1.2.3). See [Windows notes](docs/WINDOWS.md). |
| macOS 12+ | Planned, best effort (macOS has no public API for creating an access point) |

## Latest release

**1.2.3**. See the [release notes](docs/releases/v1.2.3.md) (previous: [1.2.2](docs/releases/v1.2.2.md), [1.2.1](docs/releases/v1.2.1.md); first Windows release: [1.2.0](docs/releases/v1.2.0.md); Linux [1.0.5](docs/releases/v1.0.5.md), first release: [1.0.4](docs/releases/v1.0.4.md)). Check your installed version with `airhop --version`.

## Features

Working today (Linux):

- Lists all network adapters (Wi-Fi, Ethernet, VPN, mobile broadband, virtual) and lets you pick any one as the internet source.
- **Only the chosen adapter's traffic is shared**, enforced with policy routing and a firewall rule that drops everything else from the hotspot.
- **Kill switch:** if the chosen adapter's link goes down, client traffic is blocked and resumes automatically when the link returns. The hotspot starts fail-closed too.
- Your own hotspot name and password; WPA2, WPA3, or both.
- Advanced settings: which Wi-Fi adapter hosts the hotspot (for example a USB dongle), band (2.4/5 GHz), channel, hidden network, maximum number of devices, and the DNS servers handed to devices (standard, ad/tracker blocking, malware blocking, or your own).
- **Start at boot:** the hotspot can come back by itself after a reboot, with the same settings. On a one-card laptop it waits for the Wi-Fi to connect first.
- **Clear error messages:** common failures (region not set, a card that can't host a hotspot, a busy DHCP port, a missing program) say what is wrong and what to do.
- **Connected devices and history:** a live list with each device's name, address and data used, plus everyone who joined before (when they were last seen and their lifetime data). Tap a device to **rename** it, **block** it, or forget it. Blocked devices stay blocked next time, even before they reconnect.
- **Device names:** Airhop uses the name you give a device, then the name it announces, then its maker (looked up from the MAC address) or operating system, since many phones hide their name behind a private address.
- Change settings while the hotspot is running: the **Settings** button opens the same form, and a restart applies your changes (with a prompt if you leave with unsaved edits). The new settings are checked before anything is stopped.
- Remembers your settings between runs.
- Works while the same Wi-Fi card is connected to a network (the hotspot uses that network's channel, see [Limitations](#limitations)).
- Desktop app (Slint, light and dark theme) with a launcher entry and icon, plus a command-line tool.
- Runs as a background service that starts on demand. The GUI and CLI never run as root, and the hotspot keeps working if the window is closed.
- `.rpm` and `.deb` packages.

Planned: QR code joining, wired router mode, bridged and repeater modes, per-device speed limits, and the macOS
port. See the [roadmap](docs/ROADMAP.md).

## Windows

Install `Airhop-<version>-windows-x64-setup.exe` (Windows 10 or later, 64-bit). It installs the app, the command-line
tool `airhop`, and a background service (`AirhopService`, starts with Windows). The installer is unsigned, so
SmartScreen will warn: choose *More info*, then *Run anyway*. Open **Airhop** from the Start menu.

Windows' own Mobile Hotspot creates the access point, and Airhop adds the rule that only the adapter you chose can carry
the hotspot's traffic, with a kill switch when its link drops. Several options are not available on Windows (hidden
network, channel, maximum devices, custom DNS, blocking one device, choosing the hotspot adapter), and data used is
exact per device only while one device is connected. Details: [Windows notes](docs/WINDOWS.md).

## Requirements (Linux)

- A Wi-Fi adapter that supports access-point (AP) mode. Check with `iw list` (look for `* AP` under supported interface modes).
- `hostapd`, `dnsmasq`, `nftables`, `iproute2`, `iw`, polkit and systemd. The IEEE vendor list (`hwdata` on Fedora, `ieee-data` on Debian/Ubuntu) is recommended so devices can be named by maker.
- NetworkManager is optional. If present, Airhop tells it to ignore the hotspot interface.
- To build: a recent stable [Rust toolchain](https://rustup.rs/), plus the fontconfig development files for the GUI.

On Fedora:

```sh
sudo dnf install hostapd dnsmasq nftables iw polkit hwdata fontconfig-devel
```

On Debian/Ubuntu (the packages are checked on Ubuntu 24.04; building from source there is untested):

```sh
sudo apt install hostapd dnsmasq nftables iw policykit-1 ieee-data libfontconfig1-dev pkg-config
```

## Install

### From a package

Build the packages once (this needs `rpmbuild` for the `.rpm`; the `.deb` needs only `ar` and `tar`):

```sh
cargo build --release
packaging/build-packages.sh          # writes to target/packaging/
```

Then install the one for your distribution. The package pulls in `hostapd`, `dnsmasq`, `nftables` and the other
runtime dependencies:

```sh
sudo dnf install ./target/packaging/airhop-*.rpm       # Fedora / RHEL family
sudo apt install ./target/packaging/airhop_*.deb       # Debian / Ubuntu (checked on Ubuntu 24.04)
```

The binaries link against the glibc of the machine that built them, so build on the oldest distribution you want to
support. Packages are unsigned.

### Directly from the source tree

```sh
git clone <this repository>
cd <repository folder>

cargo build --release
sudo packaging/linux/install.sh
```

The installer copies the programs to `/usr/bin`, installs the systemd units, the polkit policy, the launcher entry and
the icon, and enables `airhop.socket`. The service itself starts on demand the first time the GUI or CLI connects, so
there is nothing to start by hand.

Open **Airhop** from your application menu, or run `airhop-gui`.

To remove everything: `sudo packaging/linux/install.sh remove` (or uninstall the package).

## Usage

### GUI

Choose an internet source, enter a hotspot name and password, and press **Start hotspot**. Open **Advanced settings**
for band, channel, hidden network, device limit and DNS. The status ring and badge show whether sharing is on, paused,
or failed. While the hotspot is on, the **Connected devices** card lists everyone who joined, and **Block** cuts one
device off without disconnecting it. **Settings** opens the form again while the hotspot runs, and a restart applies your
changes.

Device history (names you gave, blocks, when each device was seen) is kept by the service in `/var/lib/airhop/devices.json`,
readable only by root, so it is recorded even while the window is closed. The history holds at most 500 devices.

The first time you run the GUI it pre-fills the name `airhop` and generates a **random password** (shown with the Show
button). Change either one whenever you like.

Your settings, including the password, are saved to `~/.config/airhop/settings.json`, readable only by you.

### Command line

```sh
airhop list                                  # show adapters
airhop start --ssid MyHotspot --password 'a-good-password' --source tun0
airhop status
airhop devices                               # who is connected, and everyone seen before
airhop rename aa:bb:cc:dd:ee:ff Dad's phone  # give a device a name (--reset for the automatic one)
airhop block aa:bb:cc:dd:ee:ff               # cut one device's internet access
airhop unblock aa:bb:cc:dd:ee:ff
airhop forget aa:bb:cc:dd:ee:ff             # remove a device from the history
airhop autostart off                         # stop starting the hotspot at boot
airhop stop
```

`airhop start` also accepts `--ap IFACE`, `--security wpa2|wpa3|mixed`, `--band 2.4|5|auto`, `--channel N`,
`--hidden`, `--max-clients N`, `--country XX`, `--dns IP,IP` and `--autostart` (start this hotspot at boot).

## How it works

Airhop is split into an unprivileged front end and a small privileged service:

```
 GUI / CLI (your user)  <--- local socket --->  airhop-daemon (root, systemd)
                                                 ├ hostapd   access point
                                                 ├ dnsmasq   DHCP
                                                 ├ nftables  NAT + kill switch
                                                 └ ip rule   routes hotspot traffic via the chosen adapter only
```

- Reading adapters and status is open to every local user. **Start and Stop are authorised per request** with
  polkit (the shipped policy lets the logged-in desktop user do this without a password; edit
  `packaging/linux/org.airhop.policy` to require one). Root is always allowed.
- The service creates its own virtual AP interface (`ah0`) and removes it, its firewall rules and its
  routes when it stops, or on the next start if it crashed.
- Clients receive public DNS servers directly, so their DNS queries also travel through the chosen adapter.
- Blocking a device adds a firewall rule for its MAC address; the device stays associated but nothing it sends is forwarded.
- The password is written only to a root-only config file and is never logged. If you turn on start at boot, the
  hotspot's settings (including the password) are kept in `/var/lib/airhop/autostart.json`, readable only by root.

More detail is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Limitations

- **One channel on one card.** Many Wi-Fi cards, including the Intel card Airhop was developed on, can only use one
  channel at a time. If that card is connected to a Wi-Fi network while you share, the hotspot must use the same
  channel. If that network is on 5 GHz, the hotspot is on 5 GHz too, and some older devices only see 2.4 GHz networks.
  Using a second adapter (Ethernet, or a USB Wi-Fi dongle for the hotspot) avoids this.
- Wi-Fi cards without AP mode support cannot host a hotspot.
- Only Linux is implemented so far.

## Troubleshooting

- **The GUI says the service is unavailable.** Run `sudo systemctl enable --now airhop.socket`. The GUI has a Copy
  button for the command.
- **A device connects but gets no IP address or internet.** `firewalld` may be blocking it. Airhop tries to place
  its interface in the `trusted` zone; check `sudo firewall-cmd --get-active-zones`.
- **Start fails.** The error is shown in the GUI and printed by `airhop start`. On SELinux systems, look for
  denials with `sudo journalctl -u airhop -b | grep -i avc`.
- **The hotspot is not visible on an older phone.** See the channel limitation above.
- **"Your Wi-Fi region isn't set".** Run `sudo iw reg set XX` once, with your two-letter country code.
- **The hotspot doesn't come back after a reboot.** Check that "Start when the computer starts" is on, and look at
  `sudo journalctl -u airhop -b`. On a one-card laptop the hotspot waits up to 40 seconds for the Wi-Fi to connect.

## Project layout

| Path | Purpose |
|---|---|
| `crates/airhop-core` | Shared types: adapters, config and validation, state machine, socket protocol and client |
| `crates/airhop-daemon` | Privileged service and the Linux backend |
| `crates/airhop-gui` | Slint desktop app |
| `crates/airhop-cli` | `airhop` command-line client |
| `packaging/linux` | systemd units, polkit policy, launcher entry, icon, dev installer |
| `packaging/rpm`, `packaging/deb`, `packaging/build-packages.sh` | `.rpm` spec, `.deb` metadata and the package builder |
| `docs` | Architecture, roadmap, screenshots |

Run the tests with `cargo test --workspace`. Most of the logic, including the pause/resume policy and the service
over a real socket, is tested without root.

## Contributing

Issues and pull requests are welcome. Windows and macOS backends, and testing on more distributions, are the biggest
open areas.

## License

[GPL-3.0-only](LICENSE)

# Airhop

**Share one network connection as a Wi-Fi hotspot, and only that connection.**

Airhop is an open-source hotspot app in the spirit of [Connectify Hotspot](https://connectify.me/),
built in Rust for Linux first (Windows and macOS are planned). Pick **one** network adapter,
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
| **Linux** | Working. Developed and tested on Fedora with an Intel Wi-Fi card. Other distributions should work but are untested. |
| Windows 10+ | Planned |
| macOS 12+ | Planned, best effort (macOS has no public API for creating an access point) |

## Features

Working today (Linux):

- Lists all network adapters (Wi-Fi, Ethernet, VPN, mobile broadband, virtual) and lets you pick any one as the internet source.
- **Only the chosen adapter's traffic is shared**, enforced with policy routing and a firewall rule that drops everything else from the hotspot.
- **Kill switch:** if the chosen adapter's link goes down, client traffic is blocked and resumes automatically when the link returns. The hotspot starts fail-closed too.
- Your own hotspot name and password; WPA2, WPA3, or both.
- Works while the same Wi-Fi card is connected to a network (the hotspot uses that network's channel, see [Limitations](#limitations)).
- Desktop GUI (Slint, light and dark theme) and a command-line tool.
- Runs as a background service. The GUI and CLI never run as root, and the hotspot keeps working if the window is closed.

Planned: band and channel selection in the GUI, hidden SSID, client limit, DNS choice with ad/malware-blocking
DNS, a list of connected devices with per-device controls and traffic, QR code joining, saved settings,
`.deb`/`.rpm` packages, wired router mode, bridged and repeater modes, and the Windows and macOS ports. See the
[roadmap](docs/ROADMAP.md).

## Requirements (Linux)

- A Wi-Fi adapter that supports access-point (AP) mode. Check with `iw list` (look for `* AP` under supported interface modes).
- `hostapd`, `dnsmasq`, `nftables`, `iproute2`, `iw`, polkit and systemd.
- NetworkManager is optional. If present, Airhop tells it to ignore the hotspot interface.
- To build: a recent stable [Rust toolchain](https://rustup.rs/), plus the fontconfig development files for the GUI.

On Fedora:

```sh
sudo dnf install hostapd dnsmasq nftables iw polkit fontconfig-devel
```

On Debian/Ubuntu (untested):

```sh
sudo apt install hostapd dnsmasq nftables iw policykit-1 libfontconfig1-dev pkg-config
```

## Install from source

```sh
git clone <this repository>
cd <repository folder>

cargo build --release
sudo packaging/linux/install.sh
```

The installer copies `airhop-daemon` and `airhop` to `/usr/bin`, installs the systemd units and the polkit
policy, and enables `airhop.socket`. The service itself starts on demand the first time the GUI or CLI
connects, so there is nothing to start by hand.

Run the GUI with `target/release/airhop-gui`.

To remove everything: `sudo packaging/linux/install.sh remove`.

## Usage

### GUI

Choose an internet source, enter a hotspot name and password, and press **Start hotspot**. The status ring
and badge show whether sharing is on, paused, or failed.

The GUI pre-fills a default hotspot name and password for convenience. **Change the password before using
the hotspot anywhere other people could join it**, since the default is public in this repository.

### Command line

```sh
airhop list                                  # show adapters
airhop start --ssid MyHotspot --password 'a-good-password' --source tun0
airhop status
airhop stop
```

`airhop start` also accepts `--ap IFACE`, `--security wpa2|wpa3|mixed`, `--band 2.4|5|auto`, `--channel N`,
`--hidden`, `--max-clients N`, `--country XX` and `--dns IP,IP`. The command line currently exposes more
options than the GUI.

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
- The password is written only to a root-only config file and is never logged.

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

## Project layout

| Path | Purpose |
|---|---|
| `crates/airhop-core` | Shared types: adapters, config and validation, state machine, socket protocol and client |
| `crates/airhop-daemon` | Privileged service and the Linux backend |
| `crates/airhop-gui` | Slint desktop app |
| `crates/airhop-cli` | `airhop` command-line client |
| `packaging/linux` | systemd units, polkit policy, installer |
| `docs` | Architecture, roadmap, screenshots |

Run the tests with `cargo test --workspace`. Most of the logic, including the pause/resume policy and the service
over a real socket, is tested without root.

## Contributing

Issues and pull requests are welcome. Windows and macOS backends and distribution packaging are the biggest
open areas.

## License

[GPL-3.0-only](LICENSE)

# Architecture

Split design: a privileged **daemon** does the real work; an unprivileged **GUI/CLI** talks to
it over a local socket (Linux: `/run/airhop/airhop.sock`). The GUI never holds root, and the
hotspot + kill switch keep working if the GUI closes or crashes.

| Crate | Role |
|---|---|
| `airhop-core` | Adapter model, config, pure state machine, IPC types, `Backend` trait. No OS code. |
| `airhop-daemon` | Elevated service: AP, NAT, firewall, link monitor, applies pause/resume policy. |
| `airhop-gui` | Slint desktop app (IPC client). |
| `airhop-cli` | `airhop` command-line client (IPC client). |

Privilege/service model: Linux = systemd service + polkit; Windows = Windows Service;
macOS = LaunchDaemon. User authorises once at install time.

## Linux backend
`hostapd` (AP) + `dnsmasq` (DHCP/DNS) + `nftables` (NAT + kill switch), NetworkManager keeps
managing the source connection; the AP interface is marked unmanaged.

- Forwarding rule matches `iifname <ap> oifname <source>` only; there is no fallback route.
  When the source link drops, the daemon switches to a drop rule (AP stays up).
- Pause trigger: link-down (netlink) on the selected adapter, including a VPN dropping.
- Same-card sharing: needs `managed + AP` concurrency. Verified on the Intel iwlwifi dev laptop,
  but limited to `#channels <= 1`, so the AP must use the source Wi-Fi's channel.

## Platform risks
- Windows: WinRT tethering API / Wi-Fi Direct; hosted network is deprecated.
- macOS: no public API to create an AP; best-effort, last.

## Service and IPC (Linux)
`airhop-daemon --service` runs under systemd and serves `/run/airhop/airhop.sock` (JSON, one message
per line; types in `airhop-core::ipc`).

- **Socket activation:** systemd owns the socket (`packaging/linux/airhop.socket`) and starts
  `airhop.service` on the first connection, so users never start the service by hand. The daemon accepts
  the socket via `LISTEN_FDS`; run without systemd (development) it binds the socket itself.

- **Read-only** requests (`ListAdapters`, `GetStatus`) are open to every local user.
- **`Start` / `Stop`** are authorised per request: root, or polkit action `org.airhop.control`
  checked with `pkcheck` against the caller's pid (kernel-verified via `SO_PEERCRED`).
  The shipped policy (`packaging/linux/org.airhop.policy`) allows the active local user
  without a prompt (like NetworkManager's Wi-Fi sharing); edit `allow_active` to require a password.
  If `pkcheck` or the action is missing, the request is denied.
- Requests are capped at 64 KiB and at most 16 clients are served at once.
- On SIGTERM the service stops the hotspot (removes firewall rules and routes) before exiting;
  on start-up it removes anything a crashed run left behind.
- Per-hotspot files live in `/run/airhop/ap` (mode 0700); the password is only written to
  the root-only hostapd config and is never logged.

## Devices and settings
- **Connected devices** come from the kernel (`iw dev ah0 station dump`: signal, bytes, time connected)
  joined with the DHCP lease file (name, address). Both are read by the controller thread.
- **Per-device blocking** adds the device's MAC to an `ether saddr { ... } drop` rule in the forward chain,
  ahead of every accept rule, so it holds in the running and paused states alike. MACs are validated
  strictly before they reach the firewall.
- **One writer:** while a hotspot runs, a single controller thread owns the backend. The service sends it
  commands (list devices, block a device) over a channel, so firewall changes are never concurrent.
- **Notice:** the backend reports how the session was set up (for example, that the AP was forced onto the
  Wi-Fi card's channel). It is shown in the GUI session card.
- **Settings** are stored by the GUI, not the service, in `~/.config/airhop/settings.json` (mode 0600).
  The service stays stateless apart from the running hotspot.

## Device history and names
- The **service** owns the history (`airhop-daemon/src/devices.rs`), not the GUI, so it keeps recording when
  the window is closed. It is stored in `/var/lib/airhop/devices.json` (systemd `StateDirectory=airhop`,
  mode 0700, file 0600), written atomically; counters are written at most once a minute, everything else
  immediately. It holds at most 500 devices; the oldest unnamed, unblocked ones are dropped first.
- Each poll, the live list from the controller is **merged** into the history. Lifetime data use grows by
  the increment since the last look; a smaller counter means the device reconnected.
- **Names** come from, in order: the name you gave, the DHCP hostname, the maker (IEEE vendor list from
  `hwdata`/`ieee-data`, skipped for random "private" addresses) or the operating system guessed from the DHCP
  vendor class, then a fallback. dnsmasq runs with `--log-dhcp`; the log is parsed (tolerantly, by transaction
  id) for the vendor class and client-provided name.
- **Blocks are remembered.** They are stored with the device and applied after the access point is up but
  before any traffic is allowed; if one cannot be applied the hotspot refuses to start.

## Hotspot adapter, start at boot, errors
- **Hotspot adapter.** The GUI offers the Wi-Fi adapters that can host an access point (plus "Automatic"). The service
  checks the choice before starting and says why a bad one is refused (missing, not Wi-Fi, no AP mode). A separate
  adapter has its own radio, so it avoids the one-channel limit of a single card.
- **Start at boot.** Starting a hotspot with `autostart` set makes the service save that config to
  `/var/lib/airhop/autostart.json` (root-only, atomic) and run `systemctl enable airhop.service`; starting without it
  removes both. The save happens before the hotspot starts, so a failure is reported instead of silently ignored, and a
  refused start changes nothing. At service start the saved hotspot is brought up: first wait (up to 40 s) until a
  one-card Wi-Fi has joined its network, because an AP started first would pin the card to its own channel and stop it
  from joining; then up to 5 attempts, since adapters and VPNs appear at different speeds. The unit is only enabled
  while the setting is on; otherwise it still starts on demand through the socket.
- **Errors.** `friendly.rs` turns raw failures (hostapd/dnsmasq/nft output, OS errors) into a cause and a fix, and keeps
  the raw text underneath as "Details".
- **First-run password.** The GUI generates a random `xxxx-xxxx-xxxx` password the first time (from `/dev/urandom`,
  without modulo bias); nothing is hard-coded.


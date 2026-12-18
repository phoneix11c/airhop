# Roadmap

1. **Linux MVP (Fedora) — done:** list adapters, choose one, SSID/password, start AP, NAT only via the
   chosen adapter, auto-pause on link-down, kill switch.
2. **Linux full — done:** desktop GUI and CLI, on-demand service with polkit, band/channel/WPA2/WPA3,
   hidden SSID, max clients, DNS choice (incl. ad/malware blocking), connected devices with per-device
   block and history, device names, saved settings, hotspot-adapter choice, start at boot, plain-language errors, random first-run password, `.rpm`/`.deb` packages, launcher and icon.
3. **Linux advanced:** QR code joining, wired router mode, bridged mode, repeater mode, per-device
   speed limits, gaming mode, IP range/DHCP options.
4. **Windows port — done (1.2.0):** Mobile Hotspot backend with a Windows Filtering Platform kill switch, Windows
   service, named-pipe control channel, `.exe` installer (Windows 10+).
5. **macOS port (12+):** best-effort backend, `.dmg`.

All packages unsigned (document SmartScreen / Gatekeeper first-run steps).

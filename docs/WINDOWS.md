# Airhop on Windows

Status: **working**. Tested on Windows 11 with an Intel Wi-Fi card, sharing from Wi-Fi and from VPN adapters (first release
1.2.0; checked again on a Windows PC with 1.2.3).

## How it works

Windows has no hostapd or nftables, and its own Mobile Hotspot does not let other programs control the internet sharing
behind it. So:

- **Access point:** Windows' **Mobile Hotspot** (`NetworkOperatorTetheringManager`, a WinRT API) creates the hotspot:
  name, password, band, WPA2/WPA3 if the driver supports it, and the list of connected devices.
- **Only the chosen adapter, and the kill switch:** the **Windows Filtering Platform** (WFP, the engine under Windows
  Firewall). At the forward layer (`FWPM_LAYER_IPFORWARD_V4`), in an Airhop sublayer:
  - *Block* filters drop everything forwarded from or to the hotspot's virtual adapters ("Microsoft Wi-Fi Direct Virtual
    Adapter"). They are persistent, so a crash of the service leaves the hotspot blocked.
  - *Permit* filters allow hotspot traffic to and from the chosen source adapter only. They live in a dynamic WFP session,
    so Windows removes them if the service dies.
  - Sharing is "on" while the permits exist and "paused" without them. Source adapter changes (a VPN reconnecting with a
    new interface number) are handled because the interface number is looked up again on every resume.
  - The hotspot starts blocked. There is a short gap (a fraction of a second) between Windows bringing the hotspot up and
    the block rules being added.
- **Why not Internet Connection Sharing (ICS)?** The first plan used ICS to choose the source and to pause. On a real PC the
  Mobile Hotspot does not appear as ICS roles (`INetSharingConfiguration` reports nothing shared while the hotspot is on) and
  Windows refuses to switch sharing on again (error `0x80040201`), so an ICS "pause" would only look like it worked.
- **Service and control channel:** a Windows service (`AirhopService`, LocalSystem, start type automatic) runs the same
  controller as on Linux. The GUI and CLI talk to it over the named pipe `\\.\pipe\airhop` (same JSON lines as the Unix
  socket). The pipe allows SYSTEM, Administrators and signed-in users, and rejects remote clients. State lives in
  `%ProgramData%\Airhop` (locked to SYSTEM and Administrators with `icacls`; the folder is not used if that fails). Before using it, the service
  checks that it made the folder: it must be a real folder (not a link) owned by SYSTEM or Administrators. `%ProgramData%`
  lets any user create folders, so a folder that fails the check (made by someone else first) is renamed to
  `Airhop.untrusted-<time>`, not deleted, and the service creates a fresh one. If anything fails, nothing is kept on disk.
- **Data used:** Windows counts bytes for the hotspot adapter as a whole (`GetIfEntry2`), not per device. Bytes are credited
  to a device while it is the only one connected; with several devices they are not credited to any.

## Differences from Linux

| Feature | Windows |
|---|---|
| Choose the source adapter (Ethernet, Wi-Fi, mobile, VPN) | Yes. Adapters Windows has a connection profile for are used directly; others (typically a VPN) share Windows' own connection, and the rules only let the traffic leave through the chosen adapter |
| Name, password, 2.4/5 GHz | Yes |
| WPA2 / WPA3 | WPA2 everywhere; WPA3 only if the driver supports it (a clear message otherwise) |
| Pause when the source link drops, resume | Yes (WFP rules) |
| Connected devices list, names, history, rename | Yes (name and address from Windows) |
| Data used per device | Exact with one device connected, see above |
| Block a single device | No |
| Hidden network, channel, maximum devices, custom DNS | No (hidden in the app) |
| Choose which Wi-Fi adapter hosts the hotspot | No (Windows picks it) |
| Start at boot | Yes (the service always starts; the hotspot starts if the saved settings say so) |

## Building

Needs Rust (MSVC), the Visual Studio Build Tools "Desktop development with C++", and Inno Setup 6
(`winget install JRSoftware.InnoSetup`). Then:

```
packaging\windows\build-installer.ps1
```

which builds the release programs and writes `target\installer\Airhop-<version>-windows-x64-setup.exe`. The workflow
`.github/workflows/windows-installer.yml` does the same on GitHub.

The installer is unsigned (SmartScreen warns). It creates the service, with restart-on-failure, starts it, and on uninstall
stops and deletes it and removes `%ProgramData%\Airhop`.

## Development

- `airhop-daemon --service` runs the service in an **administrator** terminal (do not run it while the installed service
  runs: the pipe can only have one owner).
- `airhop-daemon --start --ssid X --password Y --source "Wi-Fi"` runs one hotspot in the foreground until Ctrl-C.
- `airhop-daemon --list`, `--watch <adapter>` as on Linux.
- `airhop-winprobe.exe` is the original diagnostic (read-only report; `--try-hotspot` starts a throwaway hotspot).
- Lessons that cost time: WinRT needs the multi-threaded apartment kept alive for the whole process
  (`CoIncrementMTAUsage`), or the second hotspot start crashes; the Windows sharing COM objects (ICS) crash if their
  connection objects are released early.

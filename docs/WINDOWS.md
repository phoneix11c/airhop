# Airhop on Windows

Status: **in progress.** Step 1 is a diagnostic program (`airhop-winprobe.exe`) that finds out what a given Windows PC
can do. The real app is built after its results are in.

## The approach

Windows has no hostapd or nftables. It does have two features that together can do the job:

- **Mobile Hotspot** (the `NetworkOperatorTetheringManager` API) creates the access point: name, password, band,
  WPA2/WPA3, a list of connected devices, start and stop. It needs no administrator rights.
- **Internet Connection Sharing (ICS)** decides which adapter's connection the hotspot clients use. Mobile Hotspot picks a
  *connection profile*, and some adapters (VPNs in particular) have none. ICS can be pointed at any adapter, so it is how
  a VPN would be the source. It needs administrator rights, which is what the background service is for.

The architecture is the same as on Linux: an elevated **Windows service** does the work and an unprivileged GUI and CLI
talk to it (over a named pipe instead of a Unix socket).

What the probe has to prove before building all of that:

1. Windows allows sharing from the adapter you want (Ethernet, Wi-Fi, mobile broadband).
2. A VPN adapter can be made the sharing source with ICS, and sharing can be **paused and resumed** (our pause when the
   chosen adapter loses its link).
3. How much of the Linux feature set Windows can offer.

## Expected differences from Linux

| Feature | Windows |
|---|---|
| Choose the source adapter | Yes (Mobile Hotspot profile, or ICS for adapters without one) |
| Name, password, 2.4/5/6 GHz | Yes |
| WPA2 / WPA3 | Depends on the Windows version and driver |
| Pause when the source link drops | Planned through ICS (the probe tests whether it works) |
| Connected devices list | Yes (name and MAC) |
| Block a device, hidden network, max devices, channel, custom DNS | Probably not available through Windows' hotspot |
| Choose which Wi-Fi adapter hosts the hotspot | Recent Windows 11 only |

These will be confirmed (or corrected) by what the probe reports.

## Running the probe on your Windows PC

1. **Get `airhop-winprobe.exe`.** Push the repository to GitHub, open the **Actions** tab, pick *Windows probe*, press
   **Run workflow**, and when it finishes download the `airhop-winprobe` artifact from the run. (Or, with Rust and the
   Visual Studio Build Tools installed, run `cargo build --release -p airhop-winprobe` on the PC.)
2. Open **PowerShell as administrator** in the folder with the file.
3. **Read-only report** (changes nothing):
   ```
   .\airhop-winprobe.exe
   ```
4. **Real test hotspot** from your normal connection, using its adapter name as listed in step 3 (for example `Wi-Fi` or
   `Ethernet`). It starts a hotspot named `airhop-test` (password `airhop-test-123`) for 40 seconds and then stops it.
   Join it with a phone and check that the internet works:
   ```
   .\airhop-winprobe.exe --try-hotspot --source "Ethernet"
   ```
5. **The VPN experiment** (only if you have a VPN installed): connect the VPN first, then name its adapter. The probe
   starts the hotspot, makes the VPN the source, then pauses sharing and resumes it, 40 seconds per phase, and restores
   your sharing setup at the end. On the phone, note what an "what is my IP" page shows in each phase:
   ```
   .\airhop-winprobe.exe --try-hotspot --source "Ethernet" --ics-source "<VPN adapter name>"
   ```
6. Each run writes `airhop-probe-report.txt` in the current folder. Send that file, plus what you saw on the phone in
   each phase.

If a run leaves the hotspot on, turn it off in **Settings > Network & internet > Mobile hotspot**.

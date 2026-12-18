//! Airhop Windows probe.
//!
//! A diagnostic that answers: what can this PC do for Airhop? It looks at the adapters, at which
//! connections Windows allows sharing from, at the hotspot (Mobile Hotspot) features of the Wi-Fi
//! card, and at the Internet Connection Sharing service. Optional experiments start a real
//! throwaway hotspot. It writes everything to `airhop-probe-report.txt` next to where you run it.
//!
//! Safe by default: with no options it only reads.

#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("airhop-winprobe only runs on Windows.");
    std::process::exit(1);
}

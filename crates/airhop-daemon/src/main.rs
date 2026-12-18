mod auth;
mod autostart;
mod controller;
mod devices;
mod friendly;
mod monitor;
mod state_file;
#[cfg(any(target_os = "linux", windows))]
mod service;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;

use airhop_core::args::parse_hotspot_args;
use airhop_core::state::{Event, HotspotState};

const USAGE: &str = "usage:
  airhop-daemon --service [--socket PATH]   run as the privileged service (systemd; on Windows: in this terminal, as administrator)
  airhop-daemon --windows-service          (Windows) what the Windows service starts; not for typing
  airhop-daemon --list
  airhop-daemon --watch <iface>
  sudo airhop-daemon --start <hotspot options>   run once in the foreground (development)
hotspot options: --ssid NAME --password PASS --source IFACE [--ap IFACE] [--security ..] ...
  (see `airhop start --help` for the full list)";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-V" | "--version") => println!("airhop-daemon {}", env!("CARGO_PKG_VERSION")),
        Some("--list") => list(),
        Some("--watch") if args.len() == 2 => watch(&args[1]),
        Some("--start") => start(&args[1..]),
        Some("--service") => service(&args[1..]),
        #[cfg(windows)]
        Some("--windows-service") => {
            if let Err(e) = win::svc::run_dispatcher() {
                eprintln!("error: this mode is only for the Windows Service Control Manager: {e}");
            }
        }
        #[cfg(target_os = "linux")]
        Some("--dump-nft") if args.len() == 4 || args.len() == 5 => {
            // dev tool: --dump-nft AP SRC running|blocked [mac,mac]
            let macs: Vec<String> = args.get(4).map(|m| m.split(',').map(String::from).collect()).unwrap_or_default();
            print!("{}", linux::plan::nft_ruleset(&args[1], &args[2], args[3] == "blocked", &macs))
        }
        _ => eprintln!("{USAGE}"),
    }
}

#[cfg(target_os = "linux")]
fn start(args: &[String]) {
    use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
    let mut cfg = match parse_hotspot_args(args) {
        Ok(c) => c,
        Err(e) => return eprintln!("error: {e}\n{USAGE}"),
    };
    if cfg.ap_adapter.is_empty() {
        // default: first Wi-Fi adapter that can host an AP
        cfg.ap_adapter = linux::adapters::list_adapters()
            .unwrap_or_default()
            .into_iter()
            .find(|a| a.supports_ap)
            .map(|a| a.name)
            .unwrap_or_default();
    }
    if let Err(e) = cfg.validate() {
        return eprintln!("error: {e}");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || s.store(true, Ordering::Relaxed)).expect("signal handler");

    let (tx, rx) = mpsc::channel();
    let src = cfg.source_adapter.clone();
    let up = linux::adapters::link_up(&src);
    let mon_stop = stop.clone();
    std::thread::spawn(move || linux::monitor::watch_link(src, tx, &mon_stop));

    let mut backend = linux::apply::LinuxBackend::new();
    println!("starting \"{}\" sharing {} over {} (Ctrl-C to stop)", cfg.ssid, cfg.source_adapter, cfg.ap_adapter);
    if let Err(e) = {
        struct Console;
        impl controller::Observer for Console {
            fn state(&mut self, _: airhop_core::state::HotspotState) {}
            fn notice(&mut self, _: Option<String>) {}
            fn log(&mut self, m: &str) {
                println!("[airhop] {m}");
            }
        }
        let (_cmd_tx, cmd_rx) = mpsc::channel();
        controller::run(&mut backend, &cfg, up, &rx, &cmd_rx, &stop, &mut Console, &[])
    } {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    println!("stopped and cleaned up");
}

/// The service's state directory (`StateDirectory=airhop`, /var/lib/airhop): device history and the
/// remembered hotspot for starting at boot. Unprivileged development runs have none (in memory only).
#[cfg(target_os = "linux")]
fn state_dir(is_root: bool) -> Option<std::path::PathBuf> {
    std::env::var_os("STATE_DIRECTORY")
        .map(|d| std::path::PathBuf::from(d.to_string_lossy().split(':').next().unwrap_or("").to_string()))
        .filter(|p| p.is_absolute())
        .or_else(|| is_root.then(|| std::path::PathBuf::from("/var/lib/airhop")))
}

/// Tells systemd (`Type=notify`) that the socket is accepting connections. No-op outside systemd.
#[cfg(target_os = "linux")]
fn sd_notify_ready() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let Some(path) = path.to_str() else { return };
    let Ok(sock) = UnixDatagram::unbound() else { return };
    let addr = match path.strip_prefix('@') {
        Some(name) => SocketAddr::from_abstract_name(name.as_bytes()),
        None => SocketAddr::from_pathname(path),
    };
    if let Ok(addr) = addr {
        let _ = sock.send_to_addr(b"READY=1", &addr);
    }
}

/// Runs the privileged service until SIGTERM/SIGINT (systemd stop, Ctrl-C).
#[cfg(target_os = "linux")]
fn service(args: &[String]) {
    use airhop_core::ipc::LINUX_SOCKET_PATH;
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    let custom = match args {
        [] => None,
        [f, p] if f == "--socket" => Some(p.clone()),
        _ => return eprintln!("{USAGE}"),
    };
    let is_root = std::fs::read_to_string("/proc/self/status")
        .map(|s| s.lines().any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(2) == Some("0")))
        .unwrap_or(false);
    if custom.is_none() && !is_root {
        return eprintln!("error: the service must run as root (use systemd); --socket PATH allows an unprivileged dev run");
    }
    if is_root {
        linux::apply::LinuxBackend::cleanup_stale(); // leftovers from a crashed run
    }
    // Prefer a socket handed over by systemd (socket activation); otherwise bind our own.
    let path = custom.unwrap_or_else(|| LINUX_SOCKET_PATH.to_string());
    let (listener, owned_path) = match service::inherited_listener() {
        Some(l) => {
            println!("airhop-daemon started by socket activation");
            (l, None)
        }
        None => match service::bind(std::path::Path::new(&path)) {
            Ok(l) => {
                println!("airhop-daemon listening on {path}");
                (l, Some(path))
            }
            Err(e) => return eprintln!("error: cannot create socket {path}: {e}"),
        },
    };

    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || s.store(true, Ordering::Relaxed)).expect("signal handler");

    let svc = service::Service::new(
        Arc::new(|| Box::new(linux::apply::LinuxBackend::new())),
        Arc::new(|iface: &str| linux::adapters::link_up(iface)),
        linux::monitor::POLL_INTERVAL,
        devices::DeviceStore::new(state_dir(is_root).map(|d| d.join("devices.json")), devices::Oui::system()),
        autostart::Autostart::new(state_dir(is_root).map(|d| d.join("autostart.json"))),
    );

    // Starting at boot: bring the remembered hotspot back (the unit is only enabled when this is on).
    if let Some(cfg) = svc.autostart_config() {
        println!("airhop-daemon: starting the hotspot \"{}\" (start at boot)", cfg.ssid);
        let svc = svc.clone();
        std::thread::spawn(move || svc.boot_start(cfg, std::time::Duration::from_secs(40), std::time::Duration::from_secs(10), 5));
    }
    let authz: service::Authorizer = Arc::new(auth::polkit_authorize_peer);
    let res = service::serve(svc.clone(), listener, authz, &stop, sd_notify_ready);
    svc.stop(); // tear the hotspot down on shutdown
    svc.flush(); // and write out any unsaved device history
    if let Some(p) = owned_path {
        let _ = std::fs::remove_file(p); // only remove a socket we created; systemd owns its own
    }
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    println!("airhop-daemon stopped");
}

#[cfg(target_os = "linux")]
fn list() {
    match linux::adapters::list_adapters() {
        Ok(v) => {
            for a in v {
                println!(
                    "{:<16} {:<9} link={:<5} ipv4={:<5} ap={}",
                    a.name, format!("{:?}", a.kind), a.link_up, a.has_ipv4, a.supports_ap
                );
            }
        }
        Err(e) => eprintln!("cannot list adapters: {e}"),
    }
}

/// Dev tool: drive the real state machine from the real link monitor.
#[cfg(target_os = "linux")]
fn watch(iface: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = iface.to_string();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::spawn(move || linux::monitor::watch_link(name, tx, &stop));
    let mut st = HotspotState::Stopped.next(Event::Start).next(Event::Started);
    println!("watching {iface}; state = {st:?}");
    for ev in rx {
        st = st.next(ev);
        println!("{ev:?} -> {st:?}");
    }
}

#[cfg(windows)]
fn list() {
    for a in win::adapters::list_adapters() {
        println!("{:<30} {:<9} link={:<5} ipv4={:<5}", a.name, format!("{:?}", a.kind), a.link_up, a.has_ipv4);
    }
}

/// Dev tool: drive the real state machine from the real link monitor.
#[cfg(windows)]
fn watch(name: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = name.to_string();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let n2 = name.clone();
    std::thread::spawn(move || monitor::watch_with(|| win::adapters::link_up(&n2), tx, &stop, monitor::POLL_INTERVAL));
    let mut st = HotspotState::Stopped.next(Event::Start).next(Event::Started);
    println!("watching {name}; state = {st:?}");
    for ev in rx {
        st = st.next(ev);
        println!("{ev:?} -> {st:?}");
    }
}

/// Dev tool: run one hotspot in this (administrator) terminal until Ctrl-C, without the service.
#[cfg(windows)]
fn start(args: &[String]) {
    use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
    let mut cfg = match parse_hotspot_args(args) {
        Ok(c) => c,
        Err(e) => return eprintln!("error: {e}
{USAGE}"),
    };
    if cfg.ap_adapter.is_empty() {
        cfg.ap_adapter = win::adapters::list_adapters().into_iter().find(|a| a.supports_ap).map(|a| a.name).unwrap_or_default();
    }
    if let Err(e) = cfg.validate() {
        return eprintln!("error: {e}");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || s.store(true, Ordering::Relaxed)).expect("signal handler");

    let (tx, rx) = mpsc::channel();
    let src = cfg.source_adapter.clone();
    let up = win::adapters::link_up(&src);
    let mon_stop = stop.clone();
    std::thread::spawn(move || monitor::watch_with(|| win::adapters::link_up(&src), tx, &mon_stop, monitor::POLL_INTERVAL));

    let mut backend = win::backend::WindowsBackend::new();
    println!("starting \"{}\" sharing {} (Ctrl-C to stop)", cfg.ssid, cfg.source_adapter);
    struct Console;
    impl controller::Observer for Console {
        fn state(&mut self, s: airhop_core::state::HotspotState) {
            println!("[airhop] state: {s:?}");
        }
        fn notice(&mut self, _: Option<String>) {}
        fn log(&mut self, m: &str) {
            println!("[airhop] {m}");
        }
    }
    let (_cmd_tx, cmd_rx) = mpsc::channel();
    if let Err(e) = controller::run(&mut backend, &cfg, up, &rx, &cmd_rx, &stop, &mut Console, &[]) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    println!("stopped and cleaned up");
}

#[cfg(windows)]
fn service(args: &[String]) {
    if !args.is_empty() {
        return eprintln!("{USAGE}");
    }
    win::svc::run_console();
}

#[cfg(not(any(target_os = "linux", windows)))]
fn list() { eprintln!("not implemented on this platform yet"); }
#[cfg(not(any(target_os = "linux", windows)))]
fn watch(_: &str) { let _ = (Event::Start, HotspotState::Stopped); eprintln!("not implemented on this platform yet"); }
#[cfg(not(any(target_os = "linux", windows)))]
fn start(_: &[String]) { let _ = parse_hotspot_args; eprintln!("not implemented on this platform yet"); }
#[cfg(not(any(target_os = "linux", windows)))]
fn service(_: &[String]) { eprintln!("not implemented on this platform yet"); }

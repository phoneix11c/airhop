//! The service: owns the hotspot lifecycle and serves the local socket.

use crate::{
    auth::Peer,
    autostart::Autostart,
    controller::{self, Command, Observer},
    devices::DeviceStore,
    friendly, monitor,
};
use airhop_core::{
    adapter::AdapterKind,
    backend::Backend,
    config::HotspotConfig,
    device::{valid_mac, LiveDevice},
    ipc::{Request, Response, StatusInfo, MAX_LINE},
    state::HotspotState,
};
use std::sync::mpsc::Sender;
#[cfg(unix)]
use std::{
    os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}},
    path::Path,
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub type BackendFactory = Arc<dyn Fn() -> Box<dyn Backend + Send> + Send + Sync>;
pub type LinkProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Decides whether a connected peer may Start/Stop.
pub type Authorizer = Arc<dyn Fn(&Peer) -> bool + Send + Sync>;

struct Inner {
    status: StatusInfo,
    stop: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    /// Present while a hotspot is running; carries device commands to the controller thread.
    commands: Option<Sender<Command>>,
}

/// Writes what the controller reports into the shared status.
struct StatusObserver(Arc<Mutex<Inner>>);

impl Observer for StatusObserver {
    fn state(&mut self, s: HotspotState) {
        lock(&self.0).status.state = s;
    }
    fn notice(&mut self, n: Option<String>) {
        lock(&self.0).status.notice = n;
    }
    fn log(&mut self, m: &str) {
        lock(&self.0).status.message = Some(m.to_string());
    }
}

#[derive(Clone)]
pub struct Service {
    inner: Arc<Mutex<Inner>>,
    factory: BackendFactory,
    probe: LinkProbe,
    poll: Duration,
    /// Device history; outlives individual hotspot sessions.
    store: Arc<Mutex<DeviceStore>>,
    /// "Start at boot": the remembered hotspot settings and the unit that runs them.
    autostart: Arc<Autostart>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Service {
    pub fn new(factory: BackendFactory, probe: LinkProbe, poll: Duration, store: DeviceStore, autostart: Autostart) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner { status: StatusInfo::stopped(), stop: None, worker: None, commands: None })),
            factory,
            probe,
            poll,
            store: Arc::new(Mutex::new(store)),
            autostart: Arc::new(autostart),
        }
    }

    /// The hotspot to bring up after boot, if starting at boot is on.
    pub fn autostart_config(&self) -> Option<HotspotConfig> {
        self.autostart.load()
    }

    fn store(&self) -> MutexGuard<'_, DeviceStore> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes any unsaved device history (service shutdown).
    pub fn flush(&self) {
        self.store().flush();
    }

    pub fn status(&self) -> StatusInfo {
        lock(&self.inner).status.clone()
    }

    /// `authorized` is only evaluated for requests that change state.
    pub fn handle(&self, req: Request, authorized: &dyn Fn() -> bool) -> Response {
        match req {
            Request::ListAdapters => match (self.factory)().list_adapters() {
                Ok(a) => Response::Adapters(a),
                Err(e) => Response::Error(e.to_string()),
            },
            Request::GetStatus => Response::Status(self.status()),
            Request::Start(_)
            | Request::Stop
            | Request::ListDevices
            | Request::SetDeviceBlocked { .. }
            | Request::RenameDevice { .. }
            | Request::ForgetDevice { .. }
            | Request::DisableAutostart
                if !authorized() =>
            {
                Response::Error("not authorised to control the hotspot".into())
            }
            Request::Start(cfg) => self.start(cfg),
            Request::Stop => self.stop(),
            Request::ListDevices => self.list_devices(),
            Request::SetDeviceBlocked { mac, blocked } => self.set_device_blocked(mac, blocked),
            Request::RenameDevice { mac, name } => self.rename_device(mac, name),
            Request::ForgetDevice { mac } => self.forget_device(mac),
            Request::DisableAutostart => match self.autostart.disable() {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error(e),
            },
        }
    }

    /// Picks (or checks) the Wi-Fi adapter that will host the hotspot, with messages a person can act on.
    fn resolve_ap_adapter(&self, cfg: &mut HotspotConfig) -> Result<(), String> {
        let list = (self.factory)().list_adapters().unwrap_or_default();
        let hosts: Vec<_> = list.iter().filter(|a| a.kind == AdapterKind::Wifi && a.supports_ap).collect();
        if cfg.ap_adapter.is_empty() {
            return match hosts.first() {
                Some(a) => {
                    cfg.ap_adapter = a.name.clone();
                    Ok(())
                }
                None if cfg!(windows) => Err("No Wi-Fi adapter was found. Airhop needs a Wi-Fi adapter to host the hotspot                              (turn Wi-Fi on in Windows if it is off). A USB Wi-Fi adapter also works."
                    .into()),
                None => Err("No Wi-Fi adapter that can host a hotspot was found. Airhop needs a Wi-Fi adapter with access-point \
                             mode (check `iw list` for `* AP`). A USB Wi-Fi dongle that supports it also works."
                    .into()),
            };
        }
        match list.iter().find(|a| a.name == cfg.ap_adapter) {
            None => Err(format!("The Wi-Fi adapter “{}” wasn't found. If it's a USB adapter, check that it's plugged in, or choose Automatic.", cfg.ap_adapter)),
            Some(a) if a.kind != AdapterKind::Wifi || !a.supports_ap => Err(format!(
                "“{}” can't host a hotspot: it isn't a Wi-Fi adapter with access-point mode. Choose another adapter or Automatic.",
                cfg.ap_adapter
            )),
            Some(_) => Ok(()),
        }
    }

    fn start(&self, mut cfg: HotspotConfig) -> Response {
        if let Err(e) = self.resolve_ap_adapter(&mut cfg) {
            return Response::Error(e);
        }
        if let Err(e) = cfg.validate() {
            return Response::Error(e);
        }
        // Refuse before touching the boot setting, so a rejected start changes nothing.
        if matches!(self.status().state, HotspotState::Starting | HotspotState::Running | HotspotState::Paused(_)) {
            return Response::Error("hotspot is already running; stop it first".into());
        }
        // Remember (or forget) the settings for starting at boot; if that fails, don't pretend it worked.
        if let Err(e) = self.autostart.apply(&cfg) {
            return Response::Error(format!("Couldn't set up starting at boot: {e}"));
        }
        let old_worker;
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        {
            let mut g = lock(&self.inner);
            if matches!(g.status.state, HotspotState::Starting | HotspotState::Running | HotspotState::Paused(_)) {
                return Response::Error("hotspot is already running; stop it first".into());
            }
            g.status = StatusInfo {
                state: HotspotState::Starting,
                ssid: Some(cfg.ssid.clone()),
                source_adapter: Some(cfg.source_adapter.clone()),
                message: None,
                notice: None,
            };
            g.stop = Some(stop.clone());
            g.commands = Some(cmd_tx);
            old_worker = g.worker.take();
        }
        if let Some(w) = old_worker {
            let _ = w.join(); // already finished; just reap it
        }

        let blocked_macs = self.store().blocked_macs();
        let (inner, factory, probe, poll) = (self.inner.clone(), self.factory.clone(), self.probe.clone(), self.poll);
        let store = self.store.clone();
        let handle = thread::spawn(move || {
            let (tx, rx) = mpsc::channel();
            let src = cfg.source_adapter.clone();
            let up = probe(&src);
            let (mon_stop, p2) = (stop.clone(), probe.clone());
            let mon = thread::spawn(move || monitor::watch_with(|| p2(&src), tx, &mon_stop, poll));

            let mut backend = factory();
            let res = controller::run(&mut *backend, &cfg, up, &rx, &cmd_rx, &stop, &mut StatusObserver(inner.clone()), &blocked_macs);
            stop.store(true, Ordering::Relaxed);
            let _ = mon.join();
            store.lock().unwrap_or_else(|e| e.into_inner()).all_disconnected();

            let mut g = lock(&inner);
            g.commands = None;
            match res {
                Ok(()) => g.status = StatusInfo::stopped(),
                Err(e) => {
                    g.status.state = HotspotState::Failed;
                    g.status.message = Some(friendly::explain(&e.to_string()));
                }
            }
        });
        lock(&self.inner).worker = Some(handle);
        Response::Ok
    }

    /// Brings up the remembered hotspot after boot. On a one-card laptop the hotspot must not start
    /// before the card has joined its Wi-Fi network (one card, one channel), so wait for that first
    /// (up to `ready_wait`); then try a few times, since adapters and VPNs appear at different speeds.
    pub fn boot_start(&self, cfg: HotspotConfig, ready_wait: Duration, retry_every: Duration, attempts: u32) {
        let deadline = std::time::Instant::now() + ready_wait;
        while !(self.factory)().ready_to_start(&cfg) && std::time::Instant::now() < deadline {
            thread::sleep(retry_every.min(Duration::from_secs(2)));
        }
        for attempt in 0..attempts {
            match self.start(cfg.clone()) {
                Response::Ok => {
                    // wait for the start to settle
                    loop {
                        match self.status().state {
                            HotspotState::Starting => thread::sleep(Duration::from_millis(100)),
                            HotspotState::Running | HotspotState::Paused(_) => return,
                            _ => break, // failed: try again
                        }
                    }
                }
                Response::Error(e) if e.contains("already running") => return, // someone started it already
                Response::Error(_) => {}
                _ => {}
            }
            if attempt + 1 < attempts {
                thread::sleep(retry_every);
            }
        }
    }

    /// Synchronous and idempotent: returns once everything is torn down.
    pub fn stop(&self) -> Response {
        let (stop, worker) = {
            let mut g = lock(&self.inner);
            (g.stop.take(), g.worker.take())
        };
        if let Some(s) = stop {
            s.store(true, Ordering::Relaxed);
        }
        if let Some(w) = worker {
            let _ = w.join();
        }
        self.store().all_disconnected();
        let mut g = lock(&self.inner);
        g.commands = None;
        g.status = StatusInfo::stopped();
        Response::Ok
    }

    fn commands(&self) -> Option<Sender<Command>> {
        lock(&self.inner).commands.clone()
    }

    /// Devices connected right now, straight from the controller thread.
    fn live_devices(&self) -> Result<Vec<LiveDevice>, String> {
        let Some(tx) = self.commands() else { return Ok(vec![]) };
        let (rt, rr) = mpsc::channel();
        if tx.send(Command::ListDevices(rt)).is_err() {
            return Ok(vec![]); // hotspot is shutting down
        }
        match rr.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => r,
            Err(_) => Ok(vec![]),
        }
    }

    /// Every device we know: connected now, and seen before. Works while the hotspot is stopped.
    fn list_devices(&self) -> Response {
        match self.live_devices() {
            Ok(live) => Response::Devices(self.store().merge(&live, now())),
            Err(e) => Response::Error(e),
        }
    }

    fn set_device_blocked(&self, mac: String, blocked: bool) -> Response {
        if !valid_mac(&mac) {
            return Response::Error("invalid MAC address".into());
        }
        let mac = mac.to_lowercase();
        let previous = self.store().is_blocked(&mac);
        // Remember first, so the choice survives even if the hotspot is off right now.
        self.store().set_blocked(&mac, blocked, now());
        let Some(tx) = self.commands() else { return Response::Ok };
        let (rt, rr) = mpsc::channel();
        let result = if tx.send(Command::SetDeviceBlocked { mac: mac.clone(), blocked, reply: rt }).is_err() {
            Ok(()) // shutting down: the stored choice applies at the next start
        } else {
            match rr.recv_timeout(Duration::from_secs(5)) {
                Ok(r) => r,
                Err(_) => Err("timed out".into()),
            }
        };
        match result {
            Ok(()) => Response::Ok,
            Err(e) => {
                // the firewall did not change, so do not pretend it did
                self.store().set_blocked(&mac, previous, now());
                Response::Error(e)
            }
        }
    }

    fn rename_device(&self, mac: String, name: Option<String>) -> Response {
        if !valid_mac(&mac) {
            return Response::Error("invalid MAC address".into());
        }
        match self.store().rename(&mac.to_lowercase(), name.as_deref()) {
            Ok(()) => Response::Ok,
            Err(e) => Response::Error(e),
        }
    }

    fn forget_device(&self, mac: String) -> Response {
        if !valid_mac(&mac) {
            return Response::Error("invalid MAC address".into());
        }
        match self.store().forget(&mac.to_lowercase()) {
            Ok(()) => Response::Ok,
            Err(e) => Response::Error(e),
        }
    }
}

fn send(stream: &mut impl Write, resp: &Response) -> io::Result<()> {
    let mut line = serde_json::to_string(resp).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())
}

/// Answers requests from one client until it disconnects. `reader` and `writer` are the two halves
/// of the connection (a Unix socket or a Windows named pipe).
pub fn serve_connection(svc: &Service, reader: impl Read, mut writer: impl Write, peer: Peer, authz: &Authorizer) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        let n = (&mut reader).take(MAX_LINE).read_line(&mut line)?;
        if n == 0 {
            return Ok(()); // client closed
        }
        if !line.ends_with('\n') {
            send(&mut writer, &Response::Error("request too large".into()))?;
            return Ok(());
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => svc.handle(req, &|| authz(&peer)),
            Err(e) => Response::Error(format!("bad request: {e}")),
        };
        send(&mut writer, &resp)?;
    }
}

#[cfg(unix)]
fn serve_unix_connection(svc: &Service, stream: UnixStream, peer: Peer, authz: &Authorizer) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let writer = stream.try_clone()?;
    serve_connection(svc, stream, writer, peer, authz)
}

/// Creates and binds the control socket ourselves (development runs, or no systemd).
/// World-connectable by design: access control is per request (see `auth`).
#[cfg(unix)]
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

/// Socket passed in by systemd socket activation (`LISTEN_FDS`, fd 3), if any. With activation
/// systemd owns the socket and starts us on the first connection, so the user never has to
/// start the service by hand.
#[cfg(unix)]
pub fn inherited_listener() -> Option<UnixListener> {
    use std::os::fd::FromRawFd;
    const SD_LISTEN_FDS_START: i32 = 3;
    let pid_ok = std::env::var("LISTEN_PID").ok()?.parse::<u32>().ok()? == std::process::id();
    let fds: i32 = std::env::var("LISTEN_FDS").ok()?.parse().ok()?;
    std::env::remove_var("LISTEN_PID");
    std::env::remove_var("LISTEN_FDS");
    std::env::remove_var("LISTEN_FDNAMES");
    if !pid_ok || fds < 1 {
        return None;
    }
    // Don't leak the listening socket into hostapd/dnsmasq children.
    unsafe { libc::fcntl(SD_LISTEN_FDS_START, libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(unsafe { UnixListener::from_raw_fd(SD_LISTEN_FDS_START) })
}

/// Accept loop. Returns when `stop` is set. The caller owns the socket file.
#[cfg(unix)]
pub fn serve(
    svc: Service,
    listener: UnixListener,
    authz: Authorizer,
    stop: &AtomicBool,
    ready: impl FnOnce(),
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    ready(); // socket is accepting: tell systemd (Type=notify)
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let Ok(peer) = crate::auth::peer_of(&stream) else { continue };
                if active.load(Ordering::Relaxed) >= 16 {
                    continue; // drop: too many clients
                }
                active.fetch_add(1, Ordering::Relaxed);
                let (svc, authz, active) = (svc.clone(), authz.clone(), active.clone());
                thread::spawn(move || {
                    let _ = serve_unix_connection(&svc, stream, peer, &authz);
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::controller::tests::{adapter, cfg, Mock};
    use airhop_core::adapter::AdapterKind;
    use std::{io::{BufRead, BufReader, Write}, sync::atomic::AtomicBool, time::Instant};

    struct Harness {
        sock: std::path::PathBuf,
        stop: Arc<AtomicBool>,
        calls: Arc<Mutex<Vec<String>>>,
        link: Arc<AtomicBool>,
        server: Option<JoinHandle<()>>,
    }

    impl Harness {
        fn new(allow: bool, mock: Mock) -> Self {
            Self::build(allow, mock, Autostart::new(None))
        }

        fn build(allow: bool, mock: Mock, autostart: Autostart) -> Self {
            let calls = mock.calls.clone();
            let link = Arc::new(AtomicBool::new(true));
            let l2 = link.clone();
            let factory: BackendFactory = Arc::new(move || Box::new(mock.clone()));
            let probe: LinkProbe = Arc::new(move |_| l2.load(Ordering::Relaxed));
            let svc = Service::new(factory, probe, Duration::from_millis(20), crate::devices::DeviceStore::new(None, crate::devices::Oui::none()), autostart);
            let sock = std::env::temp_dir().join(format!("ah-test-{}-{:?}.sock", std::process::id(), thread::current().id()));
            let stop = Arc::new(AtomicBool::new(false));
            let (s2, p2) = (stop.clone(), sock.clone());
            let authz: Authorizer = Arc::new(move |_| allow);
            let listener = bind(&p2).unwrap();
            let server = thread::spawn(move || serve(svc, listener, authz, &s2, || {}).unwrap());
            for _ in 0..100 {
                if sock.exists() { break; }
                thread::sleep(Duration::from_millis(20));
            }
            Harness { sock, stop, calls, link, server: Some(server) }
        }

        fn call(&self, req: &Request) -> Response {
            let mut s = UnixStream::connect(&self.sock).unwrap();
            writeln!(s, "{}", serde_json::to_string(req).unwrap()).unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn wait_state(&self, want: impl Fn(&StatusInfo) -> bool) -> StatusInfo {
            let t = Instant::now();
            loop {
                if let Response::Status(s) = self.call(&Request::GetStatus) {
                    if want(&s) { return s; }
                }
                assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for state");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(s) = self.server.take() { let _ = s.join(); }
            let _ = std::fs::remove_file(&self.sock);
        }
    }

    #[test]
    fn full_lifecycle_with_pause_and_resume() {
        let h = Harness::new(true, Mock::default());
        assert!(matches!(h.call(&Request::Start(cfg())), Response::Ok));
        let s = h.wait_state(|s| s.state == HotspotState::Running);
        assert_eq!(s.ssid.as_deref(), Some("t"));
        // second start is refused
        assert!(matches!(h.call(&Request::Start(cfg())), Response::Error(_)));

        h.link.store(false, Ordering::Relaxed);
        h.wait_state(|s| matches!(s.state, HotspotState::Paused(_)));
        h.link.store(true, Ordering::Relaxed);
        h.wait_state(|s| s.state == HotspotState::Running);

        assert!(matches!(h.call(&Request::Stop), Response::Ok));
        assert_eq!(h.wait_state(|_| true).state, HotspotState::Stopped);
        let calls = h.calls.lock().unwrap().clone();
        assert_eq!(calls, ["start", "unblock", "block", "unblock", "stop"]);
        // can be started again after a stop
        assert!(matches!(h.call(&Request::Start(cfg())), Response::Ok));
        h.wait_state(|s| s.state == HotspotState::Running);
        h.call(&Request::Stop);
    }

    #[test]
    fn unauthorised_cannot_start_or_stop_but_can_read() {
        let h = Harness::new(false, Mock::default());
        assert!(matches!(h.call(&Request::Start(cfg())), Response::Error(m) if m.contains("not authorised")));
        assert!(matches!(h.call(&Request::Stop), Response::Error(_)));
        assert!(matches!(h.call(&Request::GetStatus), Response::Status(_)));
        assert!(matches!(h.call(&Request::ListAdapters), Response::Adapters(_)));
        assert!(h.calls.lock().unwrap().is_empty(), "backend must not be touched");
    }

    #[test]
    fn failed_start_reports_failure() {
        let h = Harness::new(true, Mock { fail_start: true, ..Default::default() });
        h.call(&Request::Start(cfg()));
        let s = h.wait_state(|s| s.state == HotspotState::Failed);
        assert!(s.message.unwrap().contains("boom"));
        assert_eq!(h.calls.lock().unwrap().clone(), ["start", "stop"]);
        h.call(&Request::Stop);
        assert_eq!(h.wait_state(|_| true).state, HotspotState::Stopped);
    }

    #[test]
    fn invalid_config_and_garbage_are_rejected() {
        let h = Harness::new(true, Mock::default());
        let mut bad = cfg();
        bad.password = "x".into();
        assert!(matches!(h.call(&Request::Start(bad)), Response::Error(_)));
        let mut s = UnixStream::connect(&h.sock).unwrap();
        writeln!(s, "not json").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        assert!(line.contains("bad request"));
        assert!(h.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn oversized_request_is_cut_off() {
        let h = Harness::new(true, Mock::default());
        let mut s = UnixStream::connect(&h.sock).unwrap();
        let _ = s.write_all(&vec![b'a'; (MAX_LINE as usize) + 10]);
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        assert!(line.contains("too large"));
    }

    fn devices(h: &Harness) -> Vec<airhop_core::device::Device> {
        match h.call(&Request::ListDevices) {
            Response::Devices(d) => d,
            other => panic!("unexpected {other:?}"),
        }
    }

    const PHONE: &str = "aa:bb:cc:dd:ee:01"; // the mock backend's connected device

    #[test]
    fn devices_list_block_and_status_notice() {
        let h = Harness::new(true, Mock::default());
        assert!(devices(&h).is_empty(), "nothing known yet");

        h.call(&Request::Start(cfg()));
        let s = h.wait_state(|s| s.state == HotspotState::Running);
        assert_eq!(s.notice.as_deref(), Some("Channel 6"));

        let d = devices(&h);
        assert_eq!(d.len(), 1);
        assert!(d[0].online);
        assert_eq!(d[0].display_name(), "phone");
        assert_eq!(d[0].os_hint.as_deref(), Some("Android"));

        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: PHONE.into(), blocked: true }), Response::Ok));
        // malformed MACs never reach the backend
        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: "x; drop".into(), blocked: true }), Response::Error(_)));
        assert!(h.calls.lock().unwrap().contains(&format!("device {PHONE} blocked=true")));
        assert_eq!(h.calls.lock().unwrap().iter().filter(|c| c.starts_with("device")).count(), 1);
        assert!(devices(&h)[0].blocked);

        h.call(&Request::Stop);
        assert_eq!(h.wait_state(|_| true).notice, None);
    }

    #[test]
    fn devices_are_remembered_after_the_hotspot_stops() {
        let h = Harness::new(true, Mock::default());
        h.call(&Request::Start(cfg()));
        h.wait_state(|s| s.state == HotspotState::Running);
        assert!(devices(&h)[0].online);
        h.call(&Request::Stop);
        h.wait_state(|s| s.state == HotspotState::Stopped);
        let d = devices(&h); // hotspot off: history only
        assert_eq!(d.len(), 1);
        assert!(!d[0].online);
        assert_eq!((d[0].display_name().as_str(), d[0].total_tx), ("phone", 20));
    }

    #[test]
    fn rename_and_forget_through_the_socket() {
        let h = Harness::new(true, Mock::default());
        h.call(&Request::Start(cfg()));
        h.wait_state(|s| s.state == HotspotState::Running);
        devices(&h);
        assert!(matches!(h.call(&Request::RenameDevice { mac: PHONE.into(), name: Some("Dad's phone".into()) }), Response::Ok));
        assert_eq!(devices(&h)[0].display_name(), "Dad's phone");
        assert!(matches!(h.call(&Request::RenameDevice { mac: PHONE.into(), name: Some("   ".into()) }), Response::Error(_)));
        assert!(matches!(h.call(&Request::ForgetDevice { mac: PHONE.into() }), Response::Error(m) if m.contains("connected")));
        assert!(matches!(h.call(&Request::RenameDevice { mac: PHONE.into(), name: None }), Response::Ok));
        assert_eq!(devices(&h)[0].display_name(), "phone");
        h.call(&Request::Stop);
        h.wait_state(|s| s.state == HotspotState::Stopped);
        assert!(matches!(h.call(&Request::ForgetDevice { mac: PHONE.into() }), Response::Ok));
        assert!(devices(&h).is_empty());
    }

    #[test]
    fn a_block_set_while_stopped_is_applied_at_the_next_start() {
        let h = Harness::new(true, Mock::default());
        // pre-block a device that has never connected, with the hotspot off
        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: PHONE.into(), blocked: true }), Response::Ok));
        assert!(h.calls.lock().unwrap().is_empty(), "nothing to apply while stopped");
        assert!(devices(&h)[0].blocked);
        h.call(&Request::Start(cfg()));
        h.wait_state(|s| s.state == HotspotState::Running);
        // applied after the AP is up and before traffic is let through
        assert_eq!(h.calls.lock().unwrap().clone()[..3], ["start", &format!("device {PHONE} blocked=true"), "unblock"]);
        h.call(&Request::Stop);
    }

    #[test]
    fn unauthorised_cannot_list_or_block_devices() {
        let h = Harness::new(false, Mock::default());
        assert!(matches!(h.call(&Request::ListDevices), Response::Error(m) if m.contains("not authorised")));
        for req in [
            Request::SetDeviceBlocked { mac: "aa:bb:cc:dd:ee:01".into(), blocked: true },
            Request::RenameDevice { mac: "aa:bb:cc:dd:ee:01".into(), name: Some("x".into()) },
            Request::ForgetDevice { mac: "aa:bb:cc:dd:ee:01".into() },
        ] {
            assert!(matches!(h.call(&req), Response::Error(m) if m.contains("not authorised")));
        }
    }

    fn plain_service(mock: Mock, autostart: Autostart) -> Service {
        let factory: BackendFactory = Arc::new(move || Box::new(mock.clone()));
        let probe: LinkProbe = Arc::new(|_| true);
        Service::new(factory, probe, Duration::from_millis(20), crate::devices::DeviceStore::new(None, crate::devices::Oui::none()), autostart)
    }

    fn wait_for(svc: &Service, want: impl Fn(&StatusInfo) -> bool) -> StatusInfo {
        let t = Instant::now();
        loop {
            let s = svc.status();
            if want(&s) {
                return s;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "timed out; status = {s:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn error_of(r: Response) -> String {
        match r {
            Response::Error(e) => e,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    // ---- choosing the Wi-Fi adapter that hosts the hotspot ----

    #[test]
    fn automatic_adapter_picks_one_that_can_host_and_says_so_when_none_can() {
        let svc = plain_service(Mock { adapters: Some(vec![adapter("tun0", AdapterKind::Vpn, false), adapter("wlan9", AdapterKind::Wifi, true)]), ..Default::default() }, Autostart::new(None));
        let mut c = cfg();
        c.ap_adapter = String::new();
        assert!(matches!(svc.handle(Request::Start(c), &|| true), Response::Ok));
        wait_for(&svc, |s| s.state == HotspotState::Running);
        svc.stop();

        let none = plain_service(Mock { adapters: Some(vec![adapter("eth0", AdapterKind::Ethernet, false)]), ..Default::default() }, Autostart::new(None));
        let mut c = cfg();
        c.ap_adapter = String::new();
        assert!(error_of(none.handle(Request::Start(c), &|| true)).contains("No Wi-Fi adapter that can host a hotspot"));
    }

    #[test]
    fn an_explicit_adapter_is_checked_with_clear_messages() {
        let svc = plain_service(
            Mock { adapters: Some(vec![adapter("wlan0", AdapterKind::Wifi, true), adapter("wlan1", AdapterKind::Wifi, false), adapter("eth0", AdapterKind::Ethernet, false)]), ..Default::default() },
            Autostart::new(None),
        );
        let with = |name: &str| {
            let mut c = cfg();
            c.ap_adapter = name.into();
            c
        };
        assert!(error_of(svc.handle(Request::Start(with("wlan7")), &|| true)).contains("wasn't found"));
        assert!(error_of(svc.handle(Request::Start(with("wlan1")), &|| true)).contains("can't host a hotspot"));
        assert!(error_of(svc.handle(Request::Start(with("eth0")), &|| true)).contains("can't host a hotspot"));
        assert!(matches!(svc.handle(Request::Start(with("wlan0")), &|| true), Response::Ok));
        wait_for(&svc, |s| s.state == HotspotState::Running);
        svc.stop();
    }

    // ---- friendly failures ----

    #[test]
    fn a_failed_start_explains_itself_and_keeps_the_raw_details() {
        let svc = plain_service(Mock { fail_start: true, ..Default::default() }, Autostart::new(None));
        svc.handle(Request::Start(cfg()), &|| true);
        let s = wait_for(&svc, |s| s.state == HotspotState::Failed);
        let m = s.message.unwrap();
        assert!(m.contains("couldn't be started") && m.contains("Details: boom"), "{m}");
    }

    // ---- start at boot ----

    fn autostart_in(name: &str) -> (Autostart, Arc<Mutex<Vec<String>>>, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("airhop-svc-autostart-{}-{name}", std::process::id())).join("autostart.json");
        let calls = Arc::new(Mutex::new(vec![]));
        let c = calls.clone();
        let a = Autostart::with_runner(Some(path.clone()), Box::new(move |args| {
            c.lock().unwrap().push(args.join(" "));
            Ok(())
        }));
        (a, calls, path)
    }

    #[test]
    fn starting_with_autostart_remembers_and_a_plain_start_forgets() {
        let (a, calls, path) = autostart_in("remember");
        let svc = plain_service(Mock::default(), a);
        let mut c = cfg();
        c.autostart = true;
        assert!(matches!(svc.handle(Request::Start(c.clone()), &|| true), Response::Ok));
        wait_for(&svc, |s| s.state == HotspotState::Running);
        assert!(path.exists());
        assert_eq!(svc.autostart_config().map(|c| c.ssid), Some("t".to_string()));
        assert_eq!(calls.lock().unwrap().clone(), ["enable airhop.service"]);
        svc.stop();

        // the same hotspot without the switch turns boot-start off again
        assert!(matches!(svc.handle(Request::Start(cfg()), &|| true), Response::Ok));
        wait_for(&svc, |s| s.state == HotspotState::Running);
        assert!(!path.exists() && svc.autostart_config().is_none());
        assert_eq!(calls.lock().unwrap().last().map(String::as_str), Some("disable airhop.service"));
        svc.stop();
    }

    #[test]
    fn a_refused_start_does_not_change_the_boot_setting() {
        let (a, calls, path) = autostart_in("refused");
        let svc = plain_service(Mock::default(), a);
        svc.handle(Request::Start(cfg()), &|| true);
        wait_for(&svc, |s| s.state == HotspotState::Running);
        let mut c = cfg();
        c.autostart = true;
        assert!(error_of(svc.handle(Request::Start(c), &|| true)).contains("already running"));
        assert!(!path.exists() && calls.lock().unwrap().is_empty(), "nothing written for a refused start");
        svc.stop();
    }

    #[test]
    fn if_boot_setup_fails_the_hotspot_is_not_started() {
        let path = std::env::temp_dir().join(format!("airhop-svc-autostart-{}-fail", std::process::id())).join("autostart.json");
        let a = Autostart::with_runner(Some(path), Box::new(|_| Err(std::io::Error::other("no systemd"))));
        let svc = plain_service(Mock::default(), a);
        let mut c = cfg();
        c.autostart = true;
        assert!(error_of(svc.handle(Request::Start(c), &|| true)).contains("starting at boot"));
        assert_eq!(svc.status().state, HotspotState::Stopped);
    }

    #[test]
    fn disable_autostart_needs_authorisation_and_works() {
        let (a, calls, path) = autostart_in("disable");
        let svc = plain_service(Mock::default(), a);
        let mut c = cfg();
        c.autostart = true;
        svc.handle(Request::Start(c), &|| true);
        wait_for(&svc, |s| s.state == HotspotState::Running);
        assert!(error_of(svc.handle(Request::DisableAutostart, &|| false)).contains("not authorised"));
        assert!(path.exists());
        assert!(matches!(svc.handle(Request::DisableAutostart, &|| true), Response::Ok));
        assert!(!path.exists());
        assert_eq!(calls.lock().unwrap().last().map(String::as_str), Some("disable airhop.service"));
        svc.stop();
    }

    #[test]
    fn boot_start_waits_for_the_wifi_card_then_retries_until_it_works() {
        let mock = Mock::default();
        mock.not_ready_calls.store(3, std::sync::atomic::Ordering::SeqCst); // card not connected yet
        mock.fail_first_starts.store(2, std::sync::atomic::Ordering::SeqCst); // adapters appear late
        let calls = mock.calls.clone();
        let svc = plain_service(mock, Autostart::new(None));
        svc.boot_start(cfg(), Duration::from_secs(2), Duration::from_millis(20), 5);
        wait_for(&svc, |s| s.state == HotspotState::Running);
        let starts = calls.lock().unwrap().iter().filter(|c| *c == "start").count();
        assert_eq!(starts, 3, "two failures, then success");
        svc.stop();
    }

    #[test]
    fn boot_start_gives_up_after_the_attempts_and_reports_why() {
        let svc = plain_service(Mock { fail_start: true, ..Default::default() }, Autostart::new(None));
        svc.boot_start(cfg(), Duration::from_millis(100), Duration::from_millis(10), 3);
        let s = svc.status();
        assert_eq!(s.state, HotspotState::Failed);
        assert!(s.message.unwrap().contains("Details: boom"));
    }

    #[test]
    fn boot_start_does_not_fight_a_hotspot_someone_already_started() {
        let mock = Mock::default();
        let calls = mock.calls.clone();
        let svc = plain_service(mock, Autostart::new(None));
        svc.handle(Request::Start(cfg()), &|| true);
        wait_for(&svc, |s| s.state == HotspotState::Running);
        svc.boot_start(cfg(), Duration::from_millis(50), Duration::from_millis(10), 3);
        assert_eq!(calls.lock().unwrap().iter().filter(|c| *c == "start").count(), 1);
        svc.stop();
    }
}

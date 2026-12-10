//! The service: owns the hotspot lifecycle and serves the local socket.

use crate::{
    auth::Peer,
    controller::{self, Command, Observer},
    linux::monitor,
};
use airhop_core::{
    backend::Backend,
    config::HotspotConfig,
    ipc::{Request, Response, StatusInfo, MAX_LINE},
    state::HotspotState,
};
use std::sync::mpsc::Sender;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::Duration,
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
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Service {
    pub fn new(factory: BackendFactory, probe: LinkProbe, poll: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner { status: StatusInfo::stopped(), stop: None, worker: None, commands: None })),
            factory,
            probe,
            poll,
        }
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
            Request::Start(_) | Request::Stop | Request::ListDevices | Request::SetDeviceBlocked { .. }
                if !authorized() =>
            {
                Response::Error("not authorised to control the hotspot".into())
            }
            Request::Start(cfg) => self.start(cfg),
            Request::Stop => self.stop(),
            Request::ListDevices => self.list_devices(),
            Request::SetDeviceBlocked { mac, blocked } => self.set_device_blocked(mac, blocked),
        }
    }

    fn start(&self, mut cfg: HotspotConfig) -> Response {
        if cfg.ap_adapter.is_empty() {
            // default: first adapter that can host an access point
            if let Ok(list) = (self.factory)().list_adapters() {
                if let Some(a) = list.into_iter().find(|a| a.supports_ap) {
                    cfg.ap_adapter = a.name;
                }
            }
        }
        if let Err(e) = cfg.validate() {
            return Response::Error(e);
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

        let (inner, factory, probe, poll) = (self.inner.clone(), self.factory.clone(), self.probe.clone(), self.poll);
        let handle = thread::spawn(move || {
            let (tx, rx) = mpsc::channel();
            let src = cfg.source_adapter.clone();
            let up = probe(&src);
            let (mon_stop, p2) = (stop.clone(), probe.clone());
            let mon = thread::spawn(move || monitor::watch_with(|| p2(&src), tx, &mon_stop, poll));

            let mut backend = factory();
            let res = controller::run(&mut *backend, &cfg, up, &rx, &cmd_rx, &stop, &mut StatusObserver(inner.clone()));
            stop.store(true, Ordering::Relaxed);
            let _ = mon.join();

            let mut g = lock(&inner);
            g.commands = None;
            match res {
                Ok(()) => g.status = StatusInfo::stopped(),
                Err(e) => {
                    g.status.state = HotspotState::Failed;
                    g.status.message = Some(e.to_string());
                }
            }
        });
        lock(&self.inner).worker = Some(handle);
        Response::Ok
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
        let mut g = lock(&self.inner);
        g.commands = None;
        g.status = StatusInfo::stopped();
        Response::Ok
    }

    fn commands(&self) -> Option<Sender<Command>> {
        lock(&self.inner).commands.clone()
    }

    fn list_devices(&self) -> Response {
        let Some(tx) = self.commands() else { return Response::Devices(vec![]) };
        let (rt, rr) = mpsc::channel();
        if tx.send(Command::ListDevices(rt)).is_err() {
            return Response::Devices(vec![]); // hotspot is shutting down
        }
        match rr.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(d)) => Response::Devices(d),
            Ok(Err(e)) => Response::Error(e),
            Err(_) => Response::Devices(vec![]),
        }
    }

    fn set_device_blocked(&self, mac: String, blocked: bool) -> Response {
        if !airhop_core::device::valid_mac(&mac) {
            return Response::Error("invalid MAC address".into());
        }
        let Some(tx) = self.commands() else { return Response::Error("the hotspot is not running".into()) };
        let (rt, rr) = mpsc::channel();
        if tx.send(Command::SetDeviceBlocked { mac, blocked, reply: rt }).is_err() {
            return Response::Error("the hotspot is shutting down".into());
        }
        match rr.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Response::Ok,
            Ok(Err(e)) => Response::Error(e),
            Err(_) => Response::Error("timed out".into()),
        }
    }
}

fn send(stream: &mut UnixStream, resp: &Response) -> io::Result<()> {
    let mut line = serde_json::to_string(resp).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())
}

fn serve_connection(svc: &Service, stream: UnixStream, peer: Peer, authz: &Authorizer) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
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

/// Creates and binds the control socket ourselves (development runs, or no systemd).
/// World-connectable by design: access control is per request (see `auth`).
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
                    let _ = serve_connection(&svc, stream, peer, &authz);
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::tests::{cfg, Mock};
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
            let calls = mock.calls.clone();
            let link = Arc::new(AtomicBool::new(true));
            let l2 = link.clone();
            let factory: BackendFactory = Arc::new(move || Box::new(mock.clone()));
            let probe: LinkProbe = Arc::new(move |_| l2.load(Ordering::Relaxed));
            let svc = Service::new(factory, probe, Duration::from_millis(20));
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

    #[test]
    fn devices_list_block_and_status_notice() {
        let h = Harness::new(true, Mock::default());
        // nothing running yet
        assert!(matches!(h.call(&Request::ListDevices), Response::Devices(d) if d.is_empty()));
        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: "aa:bb:cc:dd:ee:01".into(), blocked: true }), Response::Error(_)));

        h.call(&Request::Start(cfg()));
        let s = h.wait_state(|s| s.state == HotspotState::Running);
        assert_eq!(s.notice.as_deref(), Some("Channel 6"));

        match h.call(&Request::ListDevices) {
            Response::Devices(d) => {
                assert_eq!(d.len(), 1);
                assert_eq!(d[0].hostname.as_deref(), Some("phone"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: "aa:bb:cc:dd:ee:01".into(), blocked: true }), Response::Ok));
        // malformed MACs never reach the backend
        assert!(matches!(h.call(&Request::SetDeviceBlocked { mac: "x; drop".into(), blocked: true }), Response::Error(_)));
        assert!(h.calls.lock().unwrap().contains(&"device aa:bb:cc:dd:ee:01 blocked=true".to_string()));
        assert_eq!(h.calls.lock().unwrap().iter().filter(|c| c.starts_with("device")).count(), 1);

        h.call(&Request::Stop);
        let s = h.wait_state(|_| true);
        assert_eq!(s.notice, None);
        assert!(matches!(h.call(&Request::ListDevices), Response::Devices(d) if d.is_empty()));
    }

    #[test]
    fn unauthorised_cannot_list_or_block_devices() {
        let h = Harness::new(false, Mock::default());
        assert!(matches!(h.call(&Request::ListDevices), Response::Error(m) if m.contains("not authorised")));
        assert!(matches!(
            h.call(&Request::SetDeviceBlocked { mac: "aa:bb:cc:dd:ee:01".into(), blocked: true }),
            Response::Error(m) if m.contains("not authorised")
        ));
    }
}

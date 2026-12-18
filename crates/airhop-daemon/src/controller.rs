//! Pause/resume policy, generic over the backend so it can be tested with a mock.
//! The controller owns the backend while a hotspot runs; the service talks to it through
//! `Command`s, so there is exactly one thread touching the firewall at any time.

use airhop_core::{
    backend::{Backend, BackendError},
    config::HotspotConfig,
    device::LiveDevice,
    state::{Event, HotspotState},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    time::Duration,
};

/// Requests from the service that must run on the controller thread.
pub enum Command {
    ListDevices(Sender<Result<Vec<LiveDevice>, String>>),
    SetDeviceBlocked { mac: String, blocked: bool, reply: Sender<Result<(), String>> },
}

/// Receives what the controller does. Implemented by the service (and by tests).
pub trait Observer {
    fn state(&mut self, s: HotspotState);
    fn notice(&mut self, n: Option<String>);
    fn log(&mut self, m: &str);
}

/// Starts the hotspot and runs until `stop` is set or the event channel closes.
/// `source_up` is the initial link state of the source adapter. The backend is always stopped on
/// exit, including on error, so a failed kill switch tears the hotspot down (fail closed).
/// `blocked` lists devices (MACs) whose access was switched off in an earlier session.
#[allow(clippy::too_many_arguments)]
pub fn run<B: Backend + ?Sized>(
    b: &mut B,
    cfg: &HotspotConfig,
    source_up: bool,
    rx: &Receiver<Event>,
    cmds: &Receiver<Command>,
    stop: &AtomicBool,
    obs: &mut dyn Observer,
    blocked: &[String],
) -> Result<(), BackendError> {
    let result = run_inner(b, cfg, source_up, rx, cmds, stop, obs, blocked);
    let stopped = b.stop_ap();
    result.and(stopped)
}

fn handle_command<B: Backend + ?Sized>(b: &mut B, c: Command) {
    match c {
        Command::ListDevices(reply) => {
            let _ = reply.send(b.list_devices().map_err(|e| e.to_string()));
        }
        Command::SetDeviceBlocked { mac, blocked, reply } => {
            let _ = reply.send(b.set_device_blocked(&mac, blocked).map_err(|e| e.to_string()));
        }
    }
}

fn run_inner<B: Backend + ?Sized>(
    b: &mut B,
    cfg: &HotspotConfig,
    source_up: bool,
    rx: &Receiver<Event>,
    cmds: &Receiver<Command>,
    stop: &AtomicBool,
    obs: &mut dyn Observer,
    blocked: &[String],
) -> Result<(), BackendError> {
    let mut st = HotspotState::Stopped.next(Event::Start);
    obs.state(st);
    b.start_ap(cfg)?; // starts fail-closed (traffic blocked)
    // Devices blocked in an earlier session stay blocked: apply before any traffic is allowed, and
    // refuse to start if that fails (otherwise a blocked device could slip through).
    for mac in blocked {
        b.set_device_blocked(mac, true)?;
    }
    obs.notice(b.notice());
    st = st.next(Event::Started);
    let mut need_unblock = false;
    if source_up {
        b.unblock_traffic()?;
        obs.state(st);
        obs.log("running");
    } else {
        st = st.next(Event::SourceDown);
        obs.state(st);
        obs.log("source adapter is down: paused (AP up, traffic blocked)");
    }

    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::SourceDown) => {
                // Block first; state only changes once the kill switch is confirmed.
                b.block_traffic()?;
                need_unblock = false;
                st = st.next(Event::SourceDown);
                obs.state(st);
                obs.log("source adapter link down: paused");
            }
            Ok(Event::SourceUp) => need_unblock = true,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(c) = cmds.try_recv() {
            handle_command(b, c);
        }
        if need_unblock {
            // Retry each tick: route/gateway may not be ready right after link-up.
            match b.unblock_traffic() {
                Ok(()) => {
                    need_unblock = false;
                    st = st.next(Event::SourceUp);
                    obs.state(st);
                    obs.log("source adapter back: resumed");
                }
                Err(e) => obs.log(&format!("resume failed, will retry: {e}")),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use airhop_core::{
        adapter::{Adapter, AdapterKind},
        config::*,
    };
    use std::sync::atomic::{AtomicU32, Ordering as O};

    /// Decrements a shared counter if it is above zero; true if it did.
    fn take_one(c: &AtomicU32) -> bool {
        loop {
            let n = c.load(O::SeqCst);
            if n == 0 {
                return false;
            }
            if c.compare_exchange(n, n - 1, O::SeqCst, O::SeqCst).is_ok() {
                return true;
            }
        }
    }
    use std::sync::{mpsc, Arc, Mutex};

    #[derive(Default, Clone)]
    pub struct Mock {
        pub calls: Arc<Mutex<Vec<String>>>,
        pub fail_unblock: u32,
        pub fail_start: bool,
        /// The first N starts fail (shared between clones, so it counts across hotspot starts).
        pub fail_first_starts: Arc<std::sync::atomic::AtomicU32>,
        /// `ready_to_start` says "not yet" this many times.
        pub not_ready_calls: Arc<std::sync::atomic::AtomicU32>,
        /// Adapters the mock reports; `None` = a Wi-Fi adapter that can host a hotspot, plus a VPN.
        pub adapters: Option<Vec<Adapter>>,
    }

    pub fn adapter(name: &str, kind: AdapterKind, ap: bool) -> Adapter {
        Adapter { name: name.into(), kind, link_up: true, has_ipv4: true, supports_ap: ap, label: None }
    }
    impl Backend for Mock {
        fn list_adapters(&self) -> Result<Vec<Adapter>, BackendError> {
            Ok(self.adapters.clone().unwrap_or_else(|| vec![adapter("wlan0", AdapterKind::Wifi, true), adapter("tun0", AdapterKind::Vpn, false)]))
        }
        fn ready_to_start(&self, _: &HotspotConfig) -> bool {
            !take_one(&self.not_ready_calls)
        }
        fn start_ap(&mut self, _: &HotspotConfig) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("start".into());
            if self.fail_start || take_one(&self.fail_first_starts) {
                return Err(BackendError::Other("boom".into()));
            }
            Ok(())
        }
        fn stop_ap(&mut self) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("stop".into());
            Ok(())
        }
        fn route_via(&mut self, _: &str) -> Result<(), BackendError> {
            Ok(())
        }
        fn block_traffic(&mut self) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("block".into());
            Ok(())
        }
        fn unblock_traffic(&mut self) -> Result<(), BackendError> {
            if self.fail_unblock > 0 {
                self.fail_unblock -= 1;
                return Err(BackendError::Other("no route yet".into()));
            }
            self.calls.lock().unwrap().push("unblock".into());
            Ok(())
        }
        fn notice(&self) -> Option<String> {
            Some("Channel 6".into())
        }
        fn list_devices(&mut self) -> Result<Vec<LiveDevice>, BackendError> {
            Ok(vec![LiveDevice {
                mac: "aa:bb:cc:dd:ee:01".into(),
                ip: Some("10.77.0.20".into()),
                hostname: Some("phone".into()),
                vendor_class: Some("android-dhcp-14".into()),
                signal_dbm: Some(-50),
                rx_bytes: 10,
                tx_bytes: 20,
                connected_secs: 5,
            }])
        }
        fn set_device_blocked(&mut self, mac: &str, blocked: bool) -> Result<(), BackendError> {
            if !airhop_core::device::valid_mac(mac) {
                return Err(BackendError::Other("invalid MAC address".into()));
            }
            self.calls.lock().unwrap().push(format!("device {mac} blocked={blocked}"));
            Ok(())
        }
    }

    pub fn cfg() -> HotspotConfig {
        HotspotConfig {
            ssid: "t".into(), password: "password1".into(), source_adapter: "tun0".into(),
            ap_adapter: "wlan0".into(), band: Band::Auto, channel: None, security: Security::Wpa2,
            hidden: false, max_clients: None, country_code: None, dns_servers: vec![], autostart: false,
        }
    }

    /// Records everything the controller reports.
    #[derive(Default)]
    pub struct Recorder {
        pub states: Vec<HotspotState>,
        pub notices: Vec<Option<String>>,
    }
    impl Observer for Recorder {
        fn state(&mut self, s: HotspotState) {
            self.states.push(s);
        }
        fn notice(&mut self, n: Option<String>) {
            self.notices.push(n);
        }
        fn log(&mut self, _: &str) {}
    }

    fn drive(source_up: bool, events: Vec<Event>, m: Mock) -> Vec<String> {
        let calls = m.calls.clone();
        let mut m = m;
        let (tx, rx) = mpsc::channel();
        let (_ctx, crx) = mpsc::channel();
        for e in events {
            tx.send(e).unwrap();
        }
        drop(tx); // channel closes => controller stops and cleans up
        let _ = run(&mut m, &cfg(), source_up, &rx, &crx, &AtomicBool::new(false), &mut Recorder::default(), &[]);
        let v = calls.lock().unwrap().clone();
        v
    }

    #[test]
    fn pause_then_resume() {
        let c = drive(true, vec![Event::SourceDown, Event::SourceUp], Mock::default());
        assert_eq!(c, ["start", "unblock", "block", "unblock", "stop"]);
    }

    #[test]
    fn starts_paused_when_source_down() {
        assert_eq!(drive(false, vec![], Mock::default()), ["start", "stop"]);
    }

    #[test]
    fn failed_start_still_cleans_up() {
        let c = drive(true, vec![], Mock { fail_start: true, ..Default::default() });
        assert_eq!(c, ["start", "stop"]);
    }

    #[test]
    fn reports_state_changes_and_notice() {
        let mut m = Mock::default();
        let (tx, rx) = mpsc::channel();
        let (_ctx, crx) = mpsc::channel();
        tx.send(Event::SourceDown).unwrap();
        drop(tx);
        let mut rec = Recorder::default();
        run(&mut m, &cfg(), true, &rx, &crx, &AtomicBool::new(false), &mut rec, &[]).unwrap();
        use HotspotState::*;
        assert_eq!(rec.states, [Starting, Running, Paused(airhop_core::state::PauseReason::SourceLinkDown)]);
        assert_eq!(rec.notices, [Some("Channel 6".to_string())]);
    }

    #[test]
    fn resume_retries_until_route_ready() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut m = Mock { calls: calls.clone(), fail_unblock: 2, ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let (_ctx, crx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        tx.send(Event::SourceUp).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            s2.store(true, Ordering::Relaxed);
        });
        // starts with the source down, then the link returns but the first 2 resumes fail
        run(&mut m, &cfg(), false, &rx, &crx, &stop, &mut Recorder::default(), &[]).unwrap();
        drop(tx);
        let v = calls.lock().unwrap().clone();
        assert_eq!(v, ["start", "unblock", "stop"]);
    }

    #[test]
    fn device_commands_run_on_the_controller_thread() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut m = Mock { calls: calls.clone(), ..Default::default() };
        let (_tx, rx) = mpsc::channel();
        let (ctx, crx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let (lt, lr) = mpsc::channel();
        let (bt, br) = mpsc::channel();
        ctx.send(Command::ListDevices(lt)).unwrap();
        ctx.send(Command::SetDeviceBlocked { mac: "aa:bb:cc:dd:ee:01".into(), blocked: true, reply: bt }).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            s2.store(true, Ordering::Relaxed);
        });
        run(&mut m, &cfg(), true, &rx, &crx, &stop, &mut Recorder::default(), &[]).unwrap();
        assert_eq!(lr.recv().unwrap().unwrap()[0].hostname.as_deref(), Some("phone"));
        assert!(br.recv().unwrap().is_ok());
        assert!(calls.lock().unwrap().contains(&"device aa:bb:cc:dd:ee:01 blocked=true".to_string()));
    }

    #[test]
    fn remembered_blocks_are_applied_before_traffic_is_allowed() {
        let mut m = Mock::default();
        let calls = m.calls.clone();
        let (tx, rx) = mpsc::channel();
        let (_ctx, crx) = mpsc::channel();
        drop(tx);
        let blocked = vec!["aa:bb:cc:dd:ee:09".to_string()];
        run(&mut m, &cfg(), true, &rx, &crx, &AtomicBool::new(false), &mut Recorder::default(), &blocked).unwrap();
        let v = calls.lock().unwrap().clone();
        assert_eq!(v, ["start", "device aa:bb:cc:dd:ee:09 blocked=true", "unblock", "stop"]);
    }

    #[test]
    fn failing_to_apply_a_remembered_block_refuses_to_start() {
        let mut m = Mock::default();
        let calls = m.calls.clone();
        let (_tx, rx) = mpsc::channel();
        let (_ctx, crx) = mpsc::channel();
        let blocked = vec!["not-a-mac".to_string()]; // the mock rejects invalid MACs
        assert!(run(&mut m, &cfg(), true, &rx, &crx, &AtomicBool::new(false), &mut Recorder::default(), &blocked).is_err());
        assert_eq!(calls.lock().unwrap().clone(), ["start", "stop"], "never unblocked");
    }
}

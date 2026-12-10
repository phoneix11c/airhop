//! Pause/resume policy, generic over the backend so it can be tested with a mock.

use airhop_core::{
    backend::{Backend, BackendError},
    config::HotspotConfig,
    state::{Event, HotspotState},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

/// Starts the hotspot and runs until `stop` is set or the event channel closes.
/// `source_up` is the initial link state of the source adapter. `report` is called on every
/// state change and `log` for human-readable events. The backend is always stopped on exit,
/// including on error, so a failed kill switch tears the hotspot down (fail closed).
pub fn run<B: Backend + ?Sized>(
    b: &mut B,
    cfg: &HotspotConfig,
    source_up: bool,
    rx: &Receiver<Event>,
    stop: &AtomicBool,
    mut report: impl FnMut(HotspotState),
    mut log: impl FnMut(&str),
) -> Result<(), BackendError> {
    let result = run_inner(b, cfg, source_up, rx, stop, &mut report, &mut log);
    let stopped = b.stop_ap();
    result.and(stopped)
}

fn run_inner<B: Backend + ?Sized>(
    b: &mut B,
    cfg: &HotspotConfig,
    source_up: bool,
    rx: &Receiver<Event>,
    stop: &AtomicBool,
    report: &mut impl FnMut(HotspotState),
    log: &mut impl FnMut(&str),
) -> Result<(), BackendError> {
    let mut st = HotspotState::Stopped.next(Event::Start);
    report(st);
    b.start_ap(cfg)?; // starts fail-closed (traffic blocked)
    st = st.next(Event::Started);
    let mut need_unblock = false;
    if source_up {
        b.unblock_traffic()?;
        report(st);
        log("running");
    } else {
        st = st.next(Event::SourceDown);
        report(st);
        log("source adapter is down: paused (AP up, traffic blocked)");
    }

    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::SourceDown) => {
                // Block first; state only changes once the kill switch is confirmed.
                b.block_traffic()?;
                need_unblock = false;
                st = st.next(Event::SourceDown);
                report(st);
                log("source adapter link down: paused");
            }
            Ok(Event::SourceUp) => need_unblock = true,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if need_unblock {
            // Retry each tick: route/gateway may not be ready right after link-up.
            match b.unblock_traffic() {
                Ok(()) => {
                    need_unblock = false;
                    st = st.next(Event::SourceUp);
                    report(st);
                    log("source adapter back: resumed");
                }
                Err(e) => log(&format!("resume failed, will retry: {e}")),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use airhop_core::{adapter::Adapter, config::*};
    use std::sync::{mpsc, Arc, Mutex};

    #[derive(Default, Clone)]
    pub struct Mock {
        pub calls: Arc<Mutex<Vec<&'static str>>>,
        pub fail_unblock: u32,
        pub fail_start: bool,
    }
    impl Backend for Mock {
        fn list_adapters(&self) -> Result<Vec<Adapter>, BackendError> {
            Ok(vec![])
        }
        fn start_ap(&mut self, _: &HotspotConfig) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("start");
            if self.fail_start {
                return Err(BackendError::Other("boom".into()));
            }
            Ok(())
        }
        fn stop_ap(&mut self) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("stop");
            Ok(())
        }
        fn route_via(&mut self, _: &str) -> Result<(), BackendError> {
            Ok(())
        }
        fn block_traffic(&mut self) -> Result<(), BackendError> {
            self.calls.lock().unwrap().push("block");
            Ok(())
        }
        fn unblock_traffic(&mut self) -> Result<(), BackendError> {
            if self.fail_unblock > 0 {
                self.fail_unblock -= 1;
                return Err(BackendError::Other("no route yet".into()));
            }
            self.calls.lock().unwrap().push("unblock");
            Ok(())
        }
    }

    pub fn cfg() -> HotspotConfig {
        HotspotConfig {
            ssid: "t".into(), password: "password1".into(), source_adapter: "tun0".into(),
            ap_adapter: "wlan0".into(), band: Band::Auto, channel: None, security: Security::Wpa2,
            hidden: false, max_clients: None, country_code: None, dns_servers: vec![],
        }
    }

    fn drive(source_up: bool, events: Vec<Event>, m: Mock) -> Vec<&'static str> {
        let calls = m.calls.clone();
        let mut m = m;
        let (tx, rx) = mpsc::channel();
        for e in events {
            tx.send(e).unwrap();
        }
        drop(tx); // channel closes => controller stops and cleans up
        let _ = run(&mut m, &cfg(), source_up, &rx, &AtomicBool::new(false), |_| {}, |_| {});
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
    fn reports_state_changes() {
        let mut m = Mock::default();
        let (tx, rx) = mpsc::channel();
        tx.send(Event::SourceDown).unwrap();
        drop(tx);
        let mut states = vec![];
        run(&mut m, &cfg(), true, &rx, &AtomicBool::new(false), |s| states.push(s), |_| {}).unwrap();
        use HotspotState::*;
        assert_eq!(states, [Starting, Running, Paused(airhop_core::state::PauseReason::SourceLinkDown)]);
    }

    #[test]
    fn resume_retries_until_route_ready() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut m = Mock { calls: calls.clone(), fail_unblock: 2, ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        tx.send(Event::SourceUp).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            s2.store(true, Ordering::Relaxed);
        });
        // starts with the source down, then the link returns but the first 2 resumes fail
        run(&mut m, &cfg(), false, &rx, &stop, |_| {}, |_| {}).unwrap();
        drop(tx);
        let v = calls.lock().unwrap().clone();
        assert_eq!(v, ["start", "unblock", "stop"]);
    }
}

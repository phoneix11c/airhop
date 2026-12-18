//! Running the daemon: as a real Windows service (started by the Service Control Manager, as LocalSystem)
//! or, for development, in a terminal.

use super::{adapters, backend::WindowsBackend, pipe, prepare_state_dir};
use crate::{auth, autostart::Autostart, devices, monitor, service::{Authorizer, Service}};
use std::{
    ffi::OsString,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use windows_service::{
    define_windows_service,
    service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType},
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
};

pub const SERVICE_NAME: &str = "AirhopService";

fn build_service() -> Service {
    // the state directory holds the saved hotspot password: if it can't be locked down, keep nothing on disk
    let dir = prepare_state_dir();
    if dir.is_none() {
        eprintln!("airhop-daemon: could not restrict the state folder to administrators; device history and start at boot are off");
    }
    Service::new(
        Arc::new(|| Box::new(WindowsBackend::new())),
        Arc::new(|name: &str| adapters::link_up(name)),
        monitor::POLL_INTERVAL,
        devices::DeviceStore::new(dir.as_ref().map(|d| d.join("devices.json")), devices::Oui::system()),
        Autostart::new(dir.as_ref().map(|d| d.join("autostart.json"))),
    )
}

/// Serves until `stop` is set. `ready` is called once the pipe exists.
fn run(stop: Arc<AtomicBool>, ready: impl FnOnce()) -> Result<(), String> {
    // rules left behind by a crashed run (nothing is being shared by us at this point)
    super::wfp::remove_leftovers();
    let svc = build_service();
    // Start at boot: bring the remembered hotspot back. Wi-Fi often connects a little after the service
    // starts, so wait for the source adapter first.
    if let Some(cfg) = svc.autostart_config() {
        println!("airhop-daemon: starting the hotspot \"{}\" (start at boot)", cfg.ssid);
        let svc = svc.clone();
        std::thread::spawn(move || svc.boot_start(cfg, Duration::from_secs(90), Duration::from_secs(10), 6));
    }
    let authz: Authorizer = Arc::new(auth::windows_authorize_peer);
    let res = pipe::serve(svc.clone(), authz, &stop, ready);
    svc.stop(); // tear the hotspot down on shutdown
    svc.flush(); // and write out any unsaved device history
    res.map_err(|e| format!("cannot serve the control pipe: {e}"))
}

/// `airhop-daemon --service`: run in this terminal until Ctrl-C (development; needs an administrator terminal).
pub fn run_console() {
    if !unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() {
        return eprintln!("error: the service must run as administrator (open an administrator terminal)");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || {
        s.store(true, Ordering::Relaxed);
        pipe::wake();
    })
    .expect("signal handler");
    println!("airhop-daemon listening on {}", airhop_core::ipc::WINDOWS_PIPE_PATH);
    if let Err(e) = run(stop, || {}) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    println!("airhop-daemon stopped");
}

define_windows_service!(ffi_service_main, service_main);

/// `airhop-daemon --windows-service`: what the Service Control Manager starts.
pub fn run_dispatcher() -> Result<(), windows_service::Error> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
}

fn set_state(h: &ServiceStatusHandle, state: ServiceState, accept: ServiceControlAccept, hint: Duration) {
    let _ = h.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: hint,
        process_id: None,
    });
}

fn service_main(_args: Vec<OsString>) {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let handler = move |ev| match ev {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            s.store(true, Ordering::Relaxed);
            pipe::wake();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else { return };
    let accept = ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN;
    set_state(&handle, ServiceState::StartPending, ServiceControlAccept::empty(), Duration::from_secs(10));
    let h2 = handle.clone();
    let res = run(stop, move || set_state(&h2, ServiceState::Running, accept, Duration::default()));
    if let Err(e) = &res {
        eprintln!("airhop-daemon: {e}");
    }
    let code = if res.is_ok() { 0 } else { 1 };
    let _ = handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });
}

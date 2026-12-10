//! Airhop desktop GUI. A thin client: all privileged work happens in the daemon,
//! reached through its local socket (see `airhop_core::client`).

slint::include_modules!();

use airhop_core::{
    adapter::{Adapter, AdapterKind},
    client::{default_socket, Client},
    config::{Band, HotspotConfig, Security},
    ipc::{Request, Response, StatusInfo},
    state::HotspotState,
};
use slint::{Model, ModelRc, VecModel};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

#[derive(Default)]
struct Shared {
    adapters: Vec<Adapter>,
    /// Name of the adapter the user picked; kept across list refreshes.
    selected: Option<String>,
    /// Last error from a Start/Stop click; shown until the hotspot state moves on.
    local_error: Option<String>,
}

fn adapter_item(a: &Adapter) -> AdapterItem {
    let (kind, label) = match a.kind {
        AdapterKind::Wifi => ("wifi", "Wi-Fi"),
        AdapterKind::Ethernet => ("ethernet", "Ethernet"),
        AdapterKind::Vpn => ("vpn", "VPN"),
        AdapterKind::Cellular => ("cellular", "Mobile broadband"),
        AdapterKind::Virtual => ("virtual", "Virtual"),
        AdapterKind::Other => ("other", "Other"),
    };
    AdapterItem { name: a.name.as_str().into(), kind: kind.into(), label: label.into(), up: a.link_up }
}

/// (state-kind, error message) for the UI. Wording for the other states lives in the UI.
fn describe(s: &StatusInfo) -> (&'static str, String) {
    match s.state {
        HotspotState::Stopped => ("stopped", String::new()),
        HotspotState::Starting => ("starting", String::new()),
        HotspotState::Running => ("running", String::new()),
        HotspotState::Paused(_) => ("paused", String::new()),
        HotspotState::Failed => (
            "failed",
            s.message.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| "The hotspot failed to start.".into()),
        ),
    }
}

fn security_from_index(i: i32) -> Security {
    match i {
        1 => Security::Wpa3,
        2 => Security::Wpa2Wpa3,
        _ => Security::Wpa2,
    }
}

/// Runs `f` on the UI thread.
fn on_ui(ui: &slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow) + Send + 'static) {
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui.upgrade() {
            f(&ui);
        }
    });
}

fn apply_adapters(ui: &MainWindow, shared: &Arc<Mutex<Shared>>, list: Vec<Adapter>) {
    let mut sh = shared.lock().unwrap();
    // keep the user's choice if it still exists, else first entry
    let idx = sh
        .selected
        .as_ref()
        .and_then(|n| list.iter().position(|a| &a.name == n))
        .unwrap_or(0);
    sh.selected = list.get(idx).map(|a| a.name.clone());
    let items: Vec<AdapterItem> = list.iter().map(adapter_item).collect();
    sh.adapters = list;
    ui.set_adapters(ModelRc::new(VecModel::from(items)));
    ui.set_source_index(idx as i32);
}

fn fetch_adapters() -> Result<Vec<Adapter>, String> {
    match Client::connect(&default_socket())?.call(&Request::ListAdapters)? {
        Response::Adapters(a) => Ok(a),
        Response::Error(e) => Err(e),
        _ => Err("unexpected reply".into()),
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    let shared = Arc::new(Mutex::new(Shared::default()));

    {
        let shared = shared.clone();
        ui.on_source_selected(move |i| {
            let mut sh = shared.lock().unwrap();
            sh.selected = sh.adapters.get(i as usize).map(|a| a.name.clone());
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_refresh(move || {
            let (weak, shared) = (weak.clone(), shared.clone());
            thread::spawn(move || match fetch_adapters() {
                Ok(list) => on_ui(&weak, move |ui| apply_adapters(ui, &shared, list)),
                Err(e) => on_ui(&weak, move |ui| ui.set_message(e.into())),
            });
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            let source = shared.lock().unwrap().selected.clone();
            let Some(source) = source else {
                ui.set_message("Choose an internet source first.".into());
                return;
            };
            let cfg = HotspotConfig {
                ssid: ui.get_ssid().to_string(),
                password: ui.get_password().to_string(),
                source_adapter: source,
                ap_adapter: String::new(), // the service picks the Wi-Fi adapter that can host an AP
                band: Band::Auto,
                channel: None,
                security: security_from_index(ui.get_security_index()),
                hidden: false,
                max_clients: None,
                country_code: None,
                dns_servers: vec![],
            };
            shared.lock().unwrap().local_error = None;
            ui.set_message("".into());
            ui.set_busy(true);
            let (weak, shared) = (weak.clone(), shared.clone());
            thread::spawn(move || {
                let res = Client::connect(&default_socket()).and_then(|mut c| c.call(&Request::Start(cfg)));
                let err = match res {
                    Ok(Response::Ok) => None,
                    Ok(Response::Error(e)) => Some(e),
                    Ok(_) => Some("unexpected reply".to_string()),
                    Err(e) => Some(e),
                };
                if let Some(e) = &err {
                    shared.lock().unwrap().local_error = Some(e.clone());
                }
                on_ui(&weak, move |ui| {
                    ui.set_busy(false);
                    if let Some(e) = err {
                        ui.set_state_kind("failed".into());
                        ui.set_message(e.into());
                    }
                });
            });
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_stop(move || {
            shared.lock().unwrap().local_error = None;
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(true);
            }
            let weak = weak.clone();
            thread::spawn(move || {
                let res = Client::connect(&default_socket()).and_then(|mut c| c.call(&Request::Stop));
                on_ui(&weak, move |ui| {
                    ui.set_busy(false);
                    match res {
                        Ok(Response::Error(e)) | Err(e) => ui.set_message(e.into()),
                        _ => ui.set_message("".into()),
                    }
                });
            });
        });
    }

    // Poller: status every second, adapters every 5 s (and right away when the service appears).
    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        thread::spawn(move || {
            let mut tick = 0u32;
            let mut was_offline = true;
            loop {
                let status = Client::connect(&default_socket()).and_then(|mut c| c.call(&Request::GetStatus));
                match status {
                    Ok(Response::Status(s)) => {
                        let (mut kind, mut msg) = describe(&s);
                        {
                            let mut sh = shared.lock().unwrap();
                            if s.state == HotspotState::Stopped {
                                // keep showing why the last start attempt failed
                                if let Some(e) = &sh.local_error {
                                    (kind, msg) = ("failed", e.clone());
                                }
                            } else {
                                sh.local_error = None;
                            }
                        }
                        let (ssid, source) = (s.ssid.clone().unwrap_or_default(), s.source_adapter.clone().unwrap_or_default());
                        on_ui(&weak, move |ui| {
                            ui.set_state_kind(kind.into());
                            ui.set_message(msg.into());
                            ui.set_active_ssid(ssid.into());
                            ui.set_active_source(source.into());
                        });
                        if was_offline || tick % 5 == 0 {
                            if let Ok(list) = fetch_adapters() {
                                let shared = shared.clone();
                                on_ui(&weak, move |ui| {
                                    // never reshuffle the picker while the hotspot is up
                                    if ui.get_state_kind() == "stopped" || ui.get_adapters().row_count() == 0 {
                                        apply_adapters(ui, &shared, list);
                                    }
                                });
                            }
                        }
                        was_offline = false;
                    }
                    Ok(_) | Err(_) => {
                        was_offline = true;
                        on_ui(&weak, |ui| {
                            ui.set_state_kind("offline".into());
                            ui.set_message("".into());
                        });
                    }
                }
                tick = tick.wrapping_add(1);
                thread::sleep(Duration::from_secs(1));
            }
        });
    }

    ui.run()
}

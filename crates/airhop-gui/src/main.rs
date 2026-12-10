//! Airhop desktop GUI. A thin client: all privileged work happens in the daemon,
//! reached through its local socket (see `airhop_core::client`).

slint::include_modules!();

mod form;
mod settings;

use airhop_core::{
    adapter::{Adapter, AdapterKind},
    client::{default_socket, Client},
    device::Device,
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
    /// Last error from a Start/Stop/Block click. Shown while stopped or running, and cleared
    /// by the next action or when the hotspot starts or fails.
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

fn device_item(d: &Device) -> DeviceItem {
    let (name, detail) = form::device_label(d);
    DeviceItem { mac: d.mac.as_str().into(), name: name.into(), detail: detail.into(), blocked: d.blocked }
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

fn set_devices(ui: &MainWindow, list: &[Device]) {
    let items: Vec<DeviceItem> = list.iter().map(device_item).collect();
    ui.set_devices(ModelRc::new(VecModel::from(items)));
}

fn call(req: &Request) -> Result<Response, String> {
    Client::connect(&default_socket())?.call(req)
}

fn fetch_adapters() -> Result<Vec<Adapter>, String> {
    match call(&Request::ListAdapters)? {
        Response::Adapters(a) => Ok(a),
        Response::Error(e) => Err(e),
        _ => Err("unexpected reply".into()),
    }
}

fn fetch_devices() -> Result<Vec<Device>, String> {
    match call(&Request::ListDevices)? {
        Response::Devices(d) => Ok(d),
        Response::Error(e) => Err(e),
        _ => Err("unexpected reply".into()),
    }
}

fn read_form(ui: &MainWindow) -> form::Form {
    form::Form {
        ssid: ui.get_ssid().to_string(),
        password: ui.get_password().to_string(),
        security_index: ui.get_security_index(),
        band_index: ui.get_band_index(),
        channel: ui.get_channel_text().to_string(),
        hidden: ui.get_hidden(),
        max_clients: ui.get_max_clients_text().to_string(),
        dns_index: ui.get_dns_index(),
        custom_dns: ui.get_custom_dns().to_string(),
    }
}

fn apply_settings(ui: &MainWindow, s: &settings::Settings) {
    ui.set_ssid(s.ssid.as_str().into());
    ui.set_password(s.password.as_str().into());
    ui.set_security_index(s.security_index.clamp(0, 2));
    ui.set_band_index(s.band_index.clamp(0, 2));
    ui.set_channel_text(s.channel.as_str().into());
    ui.set_hidden(s.hidden);
    ui.set_max_clients_text(s.max_clients.as_str().into());
    ui.set_dns_index(s.dns_index.clamp(0, 3));
    ui.set_custom_dns(s.custom_dns.as_str().into());
    ui.set_advanced_open(s.advanced_open);
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    // Must come after the window exists (Slint's context is created then) and before it is shown.
    // Matches airhop.desktop so the dock/taskbar shows the right name and icon on Wayland and X11.
    if let Err(e) = slint::set_xdg_app_id("airhop") {
        eprintln!("warning: could not set the application id (the taskbar icon may be generic): {e}");
    }
    let shared = Arc::new(Mutex::new(Shared::default()));

    // Restore the last used settings (first run keeps the built-in defaults).
    if let Some(saved) = settings::load() {
        apply_settings(&ui, &saved);
        shared.lock().unwrap().selected = saved.source;
    }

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
            shared.lock().unwrap().local_error = None;
            let source = shared.lock().unwrap().selected.clone();
            let fail = |ui: &MainWindow, e: String| {
                shared.lock().unwrap().local_error = Some(e.clone());
                ui.set_state_kind("failed".into());
                ui.set_message(e.into());
            };
            let Some(source) = source else {
                return fail(&ui, "Choose an internet source first.".into());
            };
            let f = read_form(&ui);
            let cfg = match form::build_config(&f, &source) {
                Ok(c) => c,
                Err(e) => return fail(&ui, e),
            };
            // Remember the form (best effort; never blocks starting).
            let _ = settings::save(&settings::Settings {
                ssid: f.ssid.clone(),
                password: f.password.clone(),
                source: Some(source),
                security_index: f.security_index,
                band_index: f.band_index,
                channel: f.channel.clone(),
                hidden: f.hidden,
                max_clients: f.max_clients.clone(),
                dns_index: f.dns_index,
                custom_dns: f.custom_dns.clone(),
                advanced_open: ui.get_advanced_open(),
            });
            ui.set_message("".into());
            ui.set_busy(true);
            let (weak, shared) = (weak.clone(), shared.clone());
            thread::spawn(move || {
                let err = match call(&Request::Start(cfg)) {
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
                let res = call(&Request::Stop);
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

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_block_device(move |mac, blocked| {
            let (weak, shared, mac) = (weak.clone(), shared.clone(), mac.to_string());
            thread::spawn(move || {
                let res = match call(&Request::SetDeviceBlocked { mac, blocked }) {
                    Ok(Response::Ok) => Ok(()),
                    Ok(Response::Error(e)) | Err(e) => Err(e),
                    Ok(_) => Err("unexpected reply".to_string()),
                };
                shared.lock().unwrap().local_error = res.err();
                // refresh straight away so the button flips without waiting for the next poll
                if let Ok(list) = fetch_devices() {
                    on_ui(&weak, move |ui| set_devices(ui, &list));
                }
            });
        });
    }

    // Poller: status every second, devices every 2 s while running, adapters every 5 s.
    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        thread::spawn(move || {
            let mut tick = 0u32;
            let mut was_offline = true;
            loop {
                match call(&Request::GetStatus) {
                    Ok(Response::Status(s)) => {
                        let (mut kind, mut msg) = describe(&s);
                        {
                            let mut sh = shared.lock().unwrap();
                            match s.state {
                                // keep showing why the last start attempt failed
                                HotspotState::Stopped => {
                                    if let Some(e) = &sh.local_error {
                                        (kind, msg) = ("failed", e.clone());
                                    }
                                }
                                // e.g. a device block that failed
                                HotspotState::Running | HotspotState::Paused(_) => {
                                    msg = sh.local_error.clone().unwrap_or_default();
                                }
                                HotspotState::Starting | HotspotState::Failed => sh.local_error = None,
                            }
                        }
                        let live = matches!(s.state, HotspotState::Running | HotspotState::Paused(_));
                        let (ssid, source, notice) = (
                            s.ssid.clone().unwrap_or_default(),
                            s.source_adapter.clone().unwrap_or_default(),
                            s.notice.clone().unwrap_or_default(),
                        );
                        on_ui(&weak, move |ui| {
                            ui.set_state_kind(kind.into());
                            ui.set_message(msg.into());
                            ui.set_active_ssid(ssid.into());
                            ui.set_active_source(source.into());
                            ui.set_notice(notice.into());
                            if !live {
                                ui.set_devices(ModelRc::new(VecModel::from(Vec::<DeviceItem>::new())));
                            }
                        });
                        if live && tick % 2 == 0 {
                            if let Ok(list) = fetch_devices() {
                                on_ui(&weak, move |ui| set_devices(ui, &list));
                            }
                        }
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

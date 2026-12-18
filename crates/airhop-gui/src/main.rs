//! Airhop desktop GUI. A thin client: all privileged work happens in the daemon,
//! reached through its local socket (see `airhop_core::client`).

// A GUI program on Windows: no console window behind it.
#![cfg_attr(windows, windows_subsystem = "windows")]

slint::include_modules!();

mod form;
mod password;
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
    /// The form (and source adapter) the running hotspot was started with. "Discard changes"
    /// on the settings page restores it.
    applied: Option<(form::Form, Option<String>)>,
    /// A restart is in progress: hide the brief "stopped" state between stop and start.
    restarting: bool,
    /// Wi-Fi adapters that can host the hotspot, as listed in the dropdown (entry 0 = "" = automatic).
    ap_names: Vec<String>,
    /// The chosen hotspot adapter; empty = automatic.
    ap_selected: String,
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
    AdapterItem { name: a.label.as_deref().unwrap_or(&a.name).into(), kind: kind.into(), label: label.into(), up: a.link_up }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn device_item(d: &Device, now: u64) -> DeviceItem {
    let t = form::device_text(d, now);
    DeviceItem {
        mac: d.mac.as_str().into(),
        name: t.name.into(),
        detail: t.detail.into(),
        details: t.details.into(),
        custom_name: t.custom_name.into(),
        auto_name: t.auto_name.into(),
        blocked: d.blocked,
        online: d.online,
    }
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
    // Wi-Fi adapters that can host a hotspot; "Automatic" first. A saved adapter that is gone
    // (unplugged dongle) falls back to Automatic.
    // (On Windows the hotspot always uses the Wi-Fi adapter Windows picks, so there is nothing to choose.)
    let hosts: Vec<&Adapter> =
        list.iter().filter(|a| !cfg!(windows) && a.kind == AdapterKind::Wifi && a.supports_ap).collect();
    let mut ap_names = vec![String::new()];
    ap_names.extend(hosts.iter().map(|a| a.name.clone()));
    let mut ap_labels: Vec<slint::SharedString> = vec!["Automatic (recommended)".into()];
    ap_labels.extend(hosts.iter().map(|a| slint::SharedString::from(format!("{} · Wi-Fi", a.name))));
    let ap_idx = ap_names.iter().position(|n| *n == sh.ap_selected).unwrap_or(0);
    sh.ap_selected = ap_names[ap_idx].clone();
    sh.ap_names = ap_names;
    ui.set_ap_options(ModelRc::new(VecModel::from(ap_labels)));
    ui.set_ap_index(ap_idx as i32);

    sh.adapters = list;
    ui.set_adapters(ModelRc::new(VecModel::from(items)));
    ui.set_source_index(idx as i32);
}

fn set_devices(ui: &MainWindow, list: &[Device]) {
    let now = now_secs();
    let items = |online: bool| -> Vec<DeviceItem> { list.iter().filter(|d| d.online == online).map(|d| device_item(d, now)).collect() };
    ui.set_online_devices(ModelRc::new(VecModel::from(items(true))));
    ui.set_history_devices(ModelRc::new(VecModel::from(items(false))));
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

/// Runs a device request, remembers a failure to show it, and refreshes the list straight away.
fn device_action(weak: &slint::Weak<MainWindow>, shared: &Arc<Mutex<Shared>>, req: Request) {
    let res = match call(&req) {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error(e)) | Err(e) => Err(e),
        Ok(_) => Err("unexpected reply".to_string()),
    };
    shared.lock().unwrap().local_error = res.err();
    if let Ok(list) = fetch_devices() {
        on_ui(weak, move |ui| set_devices(ui, &list));
    }
}

fn read_form(ui: &MainWindow, ap_adapter: &str) -> form::Form {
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
        ap_adapter: ap_adapter.to_string(),
        autostart: ui.get_autostart(),
    }
}

fn set_form(ui: &MainWindow, f: &form::Form) {
    ui.set_ssid(f.ssid.as_str().into());
    ui.set_password(f.password.as_str().into());
    ui.set_security_index(f.security_index.clamp(0, 2));
    ui.set_band_index(f.band_index.clamp(0, 2));
    ui.set_channel_text(f.channel.as_str().into());
    ui.set_hidden(f.hidden);
    ui.set_max_clients_text(f.max_clients.as_str().into());
    ui.set_dns_index(f.dns_index.clamp(0, 3));
    ui.set_custom_dns(f.custom_dns.as_str().into());
    ui.set_autostart(f.autostart);
}

fn apply_settings(ui: &MainWindow, s: &settings::Settings) {
    set_form(
        ui,
        &form::Form {
            ssid: s.ssid.clone(),
            password: s.password.clone(),
            security_index: s.security_index,
            band_index: s.band_index,
            channel: s.channel.clone(),
            hidden: s.hidden,
            max_clients: s.max_clients.clone(),
            dns_index: s.dns_index,
            custom_dns: s.custom_dns.clone(),
            ap_adapter: s.ap_adapter.clone().unwrap_or_default(),
            autostart: s.autostart,
        },
    );
    ui.set_advanced_open(s.advanced_open);
}

/// Starts the hotspot with the current form. With `restart`, stops the running one first, but only
/// after the new settings have passed validation, so a typo never takes a working hotspot down.
fn start_hotspot(ui: &MainWindow, weak: &slint::Weak<MainWindow>, shared: &Arc<Mutex<Shared>>, restart: bool) {
    shared.lock().unwrap().local_error = None;
    let source = shared.lock().unwrap().selected.clone();
    let fail = |ui: &MainWindow, e: String| {
        shared.lock().unwrap().local_error = Some(e.clone());
        // While restarting, the old hotspot is still running: keep its state and just show the error.
        if !restart {
            ui.set_state_kind("failed".into());
        }
        ui.set_message(e.into());
    };
    let Some(source) = source else {
        return fail(ui, "Choose an internet source first.".into());
    };
    let ap = shared.lock().unwrap().ap_selected.clone();
    let f = read_form(ui, &ap);
    let cfg = match form::build_config(&f, &source) {
        Ok(c) => c,
        Err(e) => return fail(ui, e),
    };
    if restart {
        // Same checks the service will make (it fills in the Wi-Fi adapter itself).
        let mut probe = cfg.clone();
        if probe.ap_adapter.is_empty() {
            probe.ap_adapter = "wlan0".into();
        }
        if let Err(e) = probe.validate() {
            return fail(ui, e);
        }
    }
    // Remember the form (best effort; never blocks starting).
    let _ = settings::save(&settings::Settings {
        ssid: f.ssid.clone(),
        password: f.password.clone(),
        source: Some(source.clone()),
        security_index: f.security_index,
        band_index: f.band_index,
        channel: f.channel.clone(),
        hidden: f.hidden,
        max_clients: f.max_clients.clone(),
        dns_index: f.dns_index,
        custom_dns: f.custom_dns.clone(),
        advanced_open: ui.get_advanced_open(),
        ap_adapter: Some(f.ap_adapter.clone()).filter(|a| !a.is_empty()),
        autostart: f.autostart,
    });
    {
        let mut sh = shared.lock().unwrap();
        sh.applied = Some((f, Some(source)));
        sh.restarting = restart;
    }
    ui.set_message("".into());
    ui.set_busy(true);
    if restart {
        ui.set_state_kind("starting".into());
    }
    let (weak, shared) = (weak.clone(), shared.clone());
    thread::spawn(move || {
        let mut err = None;
        if restart {
            match call(&Request::Stop) {
                Ok(Response::Ok) => {}
                Ok(Response::Error(e)) | Err(e) => err = Some(e),
                Ok(_) => err = Some("unexpected reply".to_string()),
            }
        }
        if err.is_none() {
            err = match call(&Request::Start(cfg)) {
                Ok(Response::Ok) => None,
                Ok(Response::Error(e)) => Some(e),
                Ok(_) => Some("unexpected reply".to_string()),
                Err(e) => Some(e),
            };
        }
        {
            let mut sh = shared.lock().unwrap();
            sh.restarting = false;
            if let Some(e) = &err {
                sh.local_error = Some(e.clone());
            }
        }
        on_ui(&weak, move |ui| {
            ui.set_busy(false);
            if let Some(e) = err {
                ui.set_state_kind("failed".into());
                ui.set_message(e.into());
            }
        });
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    // Must come after the window exists (Slint's context is created then) and before it is shown.
    // Matches airhop.desktop so the dock/taskbar shows the right name and icon on Wayland and X11.
    #[cfg(unix)]
    if let Err(e) = slint::set_xdg_app_id("airhop") {
        eprintln!("warning: could not set the application id (the taskbar icon may be generic): {e}");
    }
    ui.set_windows(cfg!(windows));
    let shared = Arc::new(Mutex::new(Shared::default()));

    // Restore the last used settings (first run keeps the built-in defaults).
    let saved = settings::load();
    if let Some(saved) = &saved {
        apply_settings(&ui, saved);
        let mut sh = shared.lock().unwrap();
        sh.selected = saved.source.clone();
        sh.ap_selected = saved.ap_adapter.clone().unwrap_or_default();
    }
    // First run (or no password saved): a random one, so no password ships in the source.
    if saved.as_ref().map(|s| s.password.is_empty()).unwrap_or(true) {
        if let Some(p) = password::generate() {
            ui.set_password(p.into());
        }
    }

    {
        let shared = shared.clone();
        ui.on_source_selected(move |i| {
            let mut sh = shared.lock().unwrap();
            sh.selected = sh.adapters.get(i as usize).map(|a| a.name.clone());
        });
    }

    {
        let shared = shared.clone();
        ui.on_ap_selected(move |i| {
            let mut sh = shared.lock().unwrap();
            sh.ap_selected = sh.ap_names.get(i as usize).cloned().unwrap_or_default();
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
            if let Some(ui) = weak.upgrade() {
                start_hotspot(&ui, &weak, &shared, false);
            }
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_restart(move || {
            if let Some(ui) = weak.upgrade() {
                start_hotspot(&ui, &weak, &shared, true);
            }
        });
    }

    // Opening the settings page: if this window did not start the hotspot (it was already running
    // when the app opened), the current form is the baseline for "Discard changes".
    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_open_settings(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut sh = shared.lock().unwrap();
            if sh.applied.is_none() {
                let snapshot = read_form(&ui, &sh.ap_selected);
                sh.applied = Some((snapshot, sh.selected.clone()));
            }
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_discard_changes(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut sh = shared.lock().unwrap();
            if let Some((f, source)) = sh.applied.clone() {
                set_form(&ui, &f);
                if let Some(name) = &source {
                    if let Some(i) = sh.adapters.iter().position(|a| &a.name == name) {
                        ui.set_source_index(i as i32);
                    }
                }
                sh.selected = source;
                // the hotspot adapter is not part of the Slint form fields: restore it by name
                let idx = sh.ap_names.iter().position(|n| *n == f.ap_adapter).unwrap_or(0);
                sh.ap_selected = sh.ap_names.get(idx).cloned().unwrap_or_default();
                ui.set_ap_index(idx as i32);
            }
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
            thread::spawn(move || device_action(&weak, &shared, Request::SetDeviceBlocked { mac, blocked }));
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_rename_device(move |mac, name| {
            let (weak, shared, mac) = (weak.clone(), shared.clone(), mac.to_string());
            let name = Some(name.trim().to_string()).filter(|n| !n.is_empty());
            thread::spawn(move || device_action(&weak, &shared, Request::RenameDevice { mac, name }));
        });
    }

    {
        let (weak, shared) = (ui.as_weak(), shared.clone());
        ui.on_forget_device(move |mac| {
            let (weak, shared, mac) = (weak.clone(), shared.clone(), mac.to_string());
            thread::spawn(move || device_action(&weak, &shared, Request::ForgetDevice { mac }));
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
                                    if sh.restarting {
                                        kind = "starting"; // between stop and start of a restart
                                    } else if let Some(e) = &sh.local_error {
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
                        });
                        if (live && tick % 2 == 0) || (!live && tick % 5 == 0) {
                            // history is available even while the hotspot is stopped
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

//! `airhop`: talks to the airhop-daemon service over its local socket.

use airhop_core::{
    args::{parse_hotspot_args, HOTSPOT_OPTIONS},
    client::{default_socket, Client},
    ipc::{Request, Response, StatusInfo, LINUX_SOCKET_PATH},
    state::HotspotState,
};
use std::{
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

fn usage() -> String {
    format!(
        "usage: airhop [--socket PATH] <command>
  list                 show network adapters
  status               show hotspot state
  start {HOTSPOT_OPTIONS}
  stop                 stop the hotspot
  autostart off        stop starting the hotspot at boot (turn it on with `start ... --autostart`)
  --version            show the version
  devices              show connected devices and the ones seen before
  rename MAC NAME...   give a device a name (use `rename MAC --reset` to go back to the automatic name)
  forget MAC           remove a device that is not connected from the history
  block MAC            cut a device's internet access (it stays connected)
  unblock MAC          restore a device's internet access
The socket defaults to {LINUX_SOCKET_PATH} (or $AIRHOP_SOCKET)."
    )
}

fn ago(now: u64, then: u64) -> String {
    let d = now.saturating_sub(then);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

fn human_bytes(n: u64) -> String {
    const U: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let (mut v, mut u) = (n as f64 / 1000.0, 0);
    while v >= 1000.0 && u < U.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    format!("{v:.1} {}", U[u])
}

fn describe(s: &StatusInfo) -> String {
    let state = match s.state {
        HotspotState::Stopped => "stopped".to_string(),
        HotspotState::Starting => "starting".to_string(),
        HotspotState::Running => "running".to_string(),
        HotspotState::Paused(_) => "PAUSED (source adapter down, client traffic blocked)".to_string(),
        HotspotState::Failed => "FAILED".to_string(),
    };
    let mut out = format!("state:  {state}");
    if let Some(n) = &s.ssid {
        out.push_str(&format!("\nssid:   {n}"));
    }
    if let Some(n) = &s.source_adapter {
        out.push_str(&format!("\nsource: {n}"));
    }
    if let Some(n) = &s.notice {
        out.push_str(&format!("\n        {n}"));
    }
    if let Some(m) = &s.message {
        out.push_str(&format!("\nnote:   {m}"));
    }
    out
}

fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = args;
    let mut socket = default_socket();
    if args.first().map(String::as_str) == Some("--socket") {
        if args.len() < 2 {
            return Err(usage());
        }
        socket = args[1].clone();
        args.drain(..2);
    }
    let Some(cmd) = args.first().cloned() else { return Err(usage()) };
    let rest = &args[1..];

    match cmd.as_str() {
        "-V" | "--version" | "version" => {
            println!("airhop {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        "list" => match Client::connect(&socket)?.call(&Request::ListAdapters)? {
            Response::Adapters(list) => {
                println!("{:<16} {:<9} {:<6} {:<6} AP-capable", "NAME", "KIND", "LINK", "IPV4");
                for a in list {
                    println!(
                        "{:<16} {:<9} {:<6} {:<6} {}",
                        a.name, format!("{:?}", a.kind), if a.link_up { "up" } else { "down" },
                        if a.has_ipv4 { "yes" } else { "no" }, if a.supports_ap { "yes" } else { "no" }
                    );
                }
                Ok(())
            }
            Response::Error(e) => Err(e),
            _ => Err("unexpected reply".into()),
        },
        "status" => match Client::connect(&socket)?.call(&Request::GetStatus)? {
            Response::Status(s) => {
                println!("{}", describe(&s));
                Ok(())
            }
            Response::Error(e) => Err(e),
            _ => Err("unexpected reply".into()),
        },
        "devices" => match Client::connect(&socket)?.call(&Request::ListDevices)? {
            Response::Devices(list) if list.is_empty() => {
                println!("no devices known yet");
                Ok(())
            }
            Response::Devices(list) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                println!("{:<18} {:<30} {:<15} {:<22} {:>10} {:>10}", "MAC", "NAME", "IP", "STATE", "DOWN", "UP");
                for d in list {
                    let state = match (d.online, d.blocked) {
                        (true, false) => "connected".to_string(),
                        (true, true) => "connected, BLOCKED".to_string(),
                        (false, b) => format!("seen {}{}", ago(now, d.last_seen), if b { ", BLOCKED" } else { "" }),
                    };
                    println!(
                        "{:<18} {:<30} {:<15} {:<22} {:>10} {:>10}",
                        d.mac,
                        d.display_name().chars().take(30).collect::<String>(),
                        d.ip.as_deref().unwrap_or("-"),
                        state,
                        human_bytes(d.total_tx),
                        human_bytes(d.total_rx),
                    );
                }
                println!("(DOWN and UP are totals over all connections)");
                Ok(())
            }
            Response::Error(e) => Err(e),
            _ => Err("unexpected reply".into()),
        },
        "rename" => {
            let [mac, name @ ..] = rest else { return Err(usage()) };
            let name = match name {
                [] => return Err(usage()),
                [flag] if flag == "--reset" => None,
                words => Some(words.join(" ")),
            };
            match Client::connect(&socket)?.call(&Request::RenameDevice { mac: mac.clone(), name })? {
                Response::Ok => {
                    println!("renamed {mac}");
                    Ok(())
                }
                Response::Error(e) => Err(e),
                _ => Err("unexpected reply".into()),
            }
        }
        "autostart" => match rest {
            [flag] if flag == "off" => match Client::connect(&socket)?.call(&Request::DisableAutostart)? {
                Response::Ok => {
                    println!("the hotspot will no longer start at boot");
                    Ok(())
                }
                Response::Error(e) => Err(e),
                _ => Err("unexpected reply".into()),
            },
            _ => Err("usage: airhop autostart off   (to turn it on, start the hotspot with --autostart)".into()),
        },
        "forget" => {
            let [mac] = rest else { return Err(usage()) };
            match Client::connect(&socket)?.call(&Request::ForgetDevice { mac: mac.clone() })? {
                Response::Ok => {
                    println!("forgot {mac}");
                    Ok(())
                }
                Response::Error(e) => Err(e),
                _ => Err("unexpected reply".into()),
            }
        }
        "block" | "unblock" => {
            let [mac] = rest else { return Err(usage()) };
            let req = Request::SetDeviceBlocked { mac: mac.clone(), blocked: cmd == "block" };
            match Client::connect(&socket)?.call(&req)? {
                Response::Ok => {
                    println!("{} {mac}", if cmd == "block" { "blocked" } else { "unblocked" });
                    Ok(())
                }
                Response::Error(e) => Err(e),
                _ => Err("unexpected reply".into()),
            }
        }
        "stop" => match Client::connect(&socket)?.call(&Request::Stop)? {
            Response::Ok => {
                println!("stopped");
                Ok(())
            }
            Response::Error(e) => Err(e),
            _ => Err("unexpected reply".into()),
        },
        "start" => {
            let cfg = parse_hotspot_args(rest)?;
            let mut c = Client::connect(&socket)?;
            match c.call(&Request::Start(cfg))? {
                Response::Ok => {}
                Response::Error(e) => return Err(e),
                _ => return Err("unexpected reply".into()),
            }
            // Start is asynchronous: wait until it settles so scripts get a real result.
            let t = Instant::now();
            loop {
                thread::sleep(Duration::from_millis(300));
                if let Response::Status(s) = c.call(&Request::GetStatus)? {
                    match s.state {
                        HotspotState::Starting if t.elapsed() < Duration::from_secs(30) => continue,
                        HotspotState::Running | HotspotState::Paused(_) => {
                            println!("{}", describe(&s));
                            return Ok(());
                        }
                        HotspotState::Starting => return Err("timed out waiting for the hotspot to start".into()),
                        _ => return Err(s.message.unwrap_or_else(|| "failed to start".into())),
                    }
                }
            }
        }
        _ => Err(usage()),
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

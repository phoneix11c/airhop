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
The socket defaults to {LINUX_SOCKET_PATH} (or $AIRHOP_SOCKET)."
    )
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

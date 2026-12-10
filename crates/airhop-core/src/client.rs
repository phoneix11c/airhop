//! Blocking client for the daemon's local socket, shared by the CLI and the GUI.

use crate::ipc::{Request, Response, LINUX_SOCKET_PATH, MAX_LINE};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

pub fn default_socket() -> String {
    std::env::var("AIRHOP_SOCKET").unwrap_or_else(|_| LINUX_SOCKET_PATH.to_string())
}

pub struct Client(UnixStream);

impl Client {
    pub fn connect(path: &str) -> Result<Self, String> {
        let s = UnixStream::connect(path).map_err(|e| {
            format!("cannot reach the airhop service at {path}: {e}\n(is it running? `systemctl status airhop`)")
        })?;
        // Start/Stop tear down or bring up the AP synchronously, so allow some time.
        let t = Some(Duration::from_secs(30));
        s.set_read_timeout(t).map_err(|e| e.to_string())?;
        s.set_write_timeout(t).map_err(|e| e.to_string())?;
        Ok(Client(s))
    }

    pub fn call(&mut self, req: &Request) -> Result<Response, String> {
        let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        line.push('\n');
        self.0.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        let mut reply = String::new();
        let n = BufReader::new((&self.0).take(MAX_LINE))
            .read_line(&mut reply)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the service closed the connection".into());
        }
        serde_json::from_str(&reply).map_err(|e| format!("bad reply from service: {e}"))
    }
}

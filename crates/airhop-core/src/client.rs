//! Blocking client for the daemon's local socket (Unix) or named pipe (Windows), shared by the CLI and the GUI.

#[cfg(unix)]
use crate::ipc::LINUX_SOCKET_PATH;
#[cfg(windows)]
use crate::ipc::WINDOWS_PIPE_PATH;
use crate::ipc::{Request, Response, MAX_LINE};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::{os::unix::net::UnixStream, time::Duration};

#[cfg(unix)]
pub fn default_socket() -> String {
    std::env::var("AIRHOP_SOCKET").unwrap_or_else(|_| LINUX_SOCKET_PATH.to_string())
}

#[cfg(windows)]
pub fn default_socket() -> String {
    std::env::var("AIRHOP_SOCKET").unwrap_or_else(|_| WINDOWS_PIPE_PATH.to_string())
}

#[cfg(unix)]
type Stream = UnixStream;
/// A named pipe opens like a file.
#[cfg(windows)]
type Stream = std::fs::File;

pub struct Client(Stream);

impl Client {
    #[cfg(unix)]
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

    #[cfg(windows)]
    pub fn connect(path: &str) -> Result<Self, String> {
        const ERROR_PIPE_BUSY: i32 = 231;
        let mut last = None;
        // All pipe instances can be busy for a moment while the service prepares the next one.
        for _ in 0..40 {
            match std::fs::OpenOptions::new().read(true).write(true).open(path) {
                Ok(f) => return Ok(Client(f)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    last = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    last = Some(e);
                    break;
                }
            }
        }
        let e = last.map(|e| e.to_string()).unwrap_or_default();
        Err(format!("cannot reach the Airhop service: {e}\n(is it running? In an administrator terminal: `sc start AirhopService`)"))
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

//! The control channel on Windows: a named pipe, `\\.\pipe\airhop`. The same JSON lines as the Unix socket.
//! Only signed-in local users (and SYSTEM / Administrators) can open it, and remote clients are rejected.

use crate::{
    auth::Peer,
    service::{serve_connection, Authorizer, Service},
};
use airhop_core::ipc::WINDOWS_PIPE_PATH;
use std::{
    fs::File,
    io,
    os::windows::io::{FromRawHandle, RawHandle},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
};
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::{GetLastError, LocalFree, ERROR_PIPE_CONNECTED, HLOCAL},
        Security::{
            Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
            PIPE_WAIT,
        },
    },
};

/// SYSTEM and Administrators: everything. Signed-in users: read and write (to talk to the service).
/// Nobody else (guests, anonymous, the network).
const PIPE_SDDL: windows::core::PCWSTR = w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)");

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new() -> io::Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PIPE_SDDL, SDDL_REVISION_1, &mut sd, None) }
            .map_err(|e| io::Error::other(format!("pipe permissions: {e}")))?;
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

fn create_instance(sd: &Descriptor, first: bool) -> io::Result<File> {
    let attrs = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
    // The first instance must really be the first: nobody else may already own this pipe name.
    let open_mode = if first { PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE } else { PIPE_ACCESS_DUPLEX };
    let name = HSTRING::from(WINDOWS_PIPE_PATH);
    let h = unsafe {
        CreateNamedPipeW(
            &name,
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&attrs),
        )
    };
    if h.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(h.0 as RawHandle) })
}

/// Opens the pipe once, so a server blocked waiting for a client notices that it should stop.
pub fn wake() {
    let _ = std::fs::OpenOptions::new().read(true).write(true).open(WINDOWS_PIPE_PATH);
}

/// Accept loop. Returns when `stop` is set (call [`wake`] after setting it).
pub fn serve(svc: Service, authz: Authorizer, stop: &AtomicBool, ready: impl FnOnce()) -> io::Result<()> {
    let sd = Descriptor::new()?;
    let active = Arc::new(AtomicUsize::new(0));
    let mut ready = Some(ready);
    let mut first = true;
    while !stop.load(Ordering::Relaxed) {
        let pipe = create_instance(&sd, first)?;
        first = false;
        if let Some(r) = ready.take() {
            r(); // the pipe exists: tell the service manager we are running
        }
        // blocks until a client connects; a client that connected in the meantime reports "already connected"
        let h = windows::Win32::Foundation::HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&pipe) as _);
        let connected = unsafe { ConnectNamedPipe(h, None) };
        if connected.is_err() && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            continue; // dropping `pipe` closes this instance; make a fresh one
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if active.load(Ordering::Relaxed) >= 16 {
            continue; // drop: too many clients
        }
        let Ok(reader) = pipe.try_clone() else { continue };
        active.fetch_add(1, Ordering::Relaxed);
        let (svc, authz, active) = (svc.clone(), authz.clone(), active.clone());
        thread::spawn(move || {
            let _ = serve_connection(&svc, reader, pipe, Peer, &authz);
            active.fetch_sub(1, Ordering::Relaxed);
        });
    }
    Ok(())
}

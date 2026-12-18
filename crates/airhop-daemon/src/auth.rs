//! Who is talking to the daemon, and may they start/stop the hotspot?
//! Read-only requests are open to everyone; Start/Stop go through polkit
//! (`pkcheck`) against the caller's process. Root is always allowed.

#[cfg(unix)]
use airhop_core::ipc::POLKIT_ACTION;
#[cfg(unix)]
use std::{io, mem, os::fd::AsRawFd, os::unix::net::UnixStream, process::Command};

#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
}

/// On Windows the named pipe itself is the access control (only signed-in local users can open it,
/// remote clients are rejected), so there is nothing more to know about the caller.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct Peer;

#[cfg(windows)]
pub fn windows_authorize_peer(_: &Peer) -> bool {
    true
}

/// Kernel-verified credentials of the process that connected (SO_PEERCRED).
#[cfg(unix)]
pub fn peer_of(stream: &UnixStream) -> io::Result<Peer> {
    let mut cred: libc::ucred = unsafe { mem::zeroed() };
    let mut len = mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Peer { pid: cred.pid, uid: cred.uid })
}

/// Field 22 of /proc/<pid>/stat (process start time), needed by pkcheck to
/// make sure the pid was not recycled. The command name may contain spaces
/// and parentheses, so parse after the *last* ')'.
#[cfg(unix)]
pub fn start_time(stat: &str) -> Option<u64> {
    let after = &stat[stat.rfind(')')? + 1..];
    // after ')' the fields start at #3 (state); starttime is #22 => index 19.
    after.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(unix)]
pub fn polkit_authorize_peer(peer: &Peer) -> bool {
    polkit_authorize(peer)
}

#[cfg(unix)]
pub fn polkit_authorize(peer: &Peer) -> bool {
    if peer.uid == 0 {
        return true;
    }
    let Some(start) = std::fs::read_to_string(format!("/proc/{}/stat", peer.pid))
        .ok()
        .and_then(|s| start_time(&s))
    else {
        return false;
    };
    Command::new("pkcheck")
        .args(["--action-id", POLKIT_ACTION, "--process"])
        .arg(format!("{},{},{}", peer.pid, start, peer.uid))
        .arg("--allow-user-interaction")
        .status()
        .map(|s| s.success())
        .unwrap_or(false) // pkcheck missing or failed => deny
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn parses_start_time_with_awkward_comm() {
        let stat = "123 (my (weird) proc) S 1 123 123 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 100 18446744073709551615";
        assert_eq!(start_time(stat), Some(987654));
        assert_eq!(start_time("garbage"), None);
    }

    #[test]
    fn reads_own_start_time_and_creds() {
        let me = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert!(start_time(&me).is_some());
        let (a, _b) = UnixStream::pair().unwrap();
        let p = peer_of(&a).unwrap();
        assert_eq!(p.pid as u32, std::process::id());
    }
}

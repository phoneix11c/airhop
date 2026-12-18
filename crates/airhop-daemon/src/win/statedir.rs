//! The service's state folder, `%ProgramData%\Airhop`: device history and the remembered start-at-boot
//! hotspot, which includes its password.
//!
//! `%ProgramData%` lets any local user create folders in it. So a user could create `Airhop` *before* the
//! service first runs and then own it, or plant a link in its place, and later read the password or trick
//! the service into writing somewhere else. The service therefore never adopts a folder it did not make:
//! it must be a real folder (not a link) owned by SYSTEM or the Administrators group. Anything else is
//! moved aside (not deleted: it may hold someone's data) and a fresh folder is created by the service
//! itself, then locked to SYSTEM and Administrators. If any step fails, nothing is kept on disk.

use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::{
            Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
            OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        },
    },
};

/// SYSTEM and the Administrators group: the only owners we accept.
const TRUSTED_OWNERS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

/// `FILE_ATTRIBUTE_REPARSE_POINT`: symbolic links and junctions.
const REPARSE_POINT: u32 = 0x400;

pub fn is_trusted_owner(sid: &str) -> bool {
    TRUSTED_OWNERS.contains(&sid)
}

pub fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into())).join("Airhop")
}

/// The owner of a file or folder as a SID string such as `S-1-5-32-544`.
pub fn owner_sid(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // `owner` points into `descriptor`, so the descriptor must outlive the conversion below
    let rc = unsafe {
        GetNamedSecurityInfoW(PCWSTR(wide.as_ptr()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, &mut descriptor)
    };
    if rc.0 != 0 {
        return None;
    }
    let mut text = PWSTR::null();
    let sid = unsafe { ConvertSidToStringSidW(owner, &mut text) }.ok().map(|_| {
        let s = unsafe { text.to_string() }.unwrap_or_default();
        unsafe { LocalFree(Some(HLOCAL(text.0 as _))) };
        s
    });
    unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    sid
}

#[derive(Debug, PartialEq, Eq)]
pub enum Trust {
    /// Nothing there yet.
    Missing,
    /// A real folder owned by SYSTEM or Administrators.
    Trusted,
    /// Anything else, with the reason.
    Untrusted(String),
}

pub fn check_dir(dir: &Path) -> Trust {
    // symlink_metadata: look at the entry itself, never follow a link
    let md = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Trust::Missing,
        Err(e) => return Trust::Untrusted(format!("it cannot be inspected: {e}")),
    };
    if md.file_attributes() & REPARSE_POINT != 0 {
        return Trust::Untrusted("it is a link to somewhere else".into());
    }
    if !md.is_dir() {
        return Trust::Untrusted("it is not a folder".into());
    }
    match owner_sid(dir) {
        Some(sid) if is_trusted_owner(&sid) => Trust::Trusted,
        Some(sid) => Trust::Untrusted(format!("it is owned by {sid}")),
        None => Trust::Untrusted("its owner cannot be read".into()),
    }
}

/// Moves an untrusted entry out of the way (a link is moved as the link, never what it points to).
/// Returns where it went.
pub fn quarantine(dir: &Path) -> io::Result<PathBuf> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Airhop".into());
    let aside = dir.with_file_name(format!("{name}.untrusted-{secs}"));
    fs::rename(dir, &aside)?;
    Ok(aside)
}

/// Makes sure the state folder is ours and locked to SYSTEM and Administrators, and returns it.
/// `None` means "keep nothing on disk": the password must never go into a folder we could not vouch for.
pub fn prepare_state_dir() -> Option<PathBuf> {
    prepare(&state_dir())
}

fn prepare(dir: &Path) -> Option<PathBuf> {
    if let Trust::Untrusted(why) = check_dir(dir) {
        eprintln!("airhop-daemon: {} is not safe to use ({why}); moving it aside and starting a fresh folder", dir.display());
        quarantine(dir).ok()?;
    }
    if check_dir(dir) != Trust::Trusted {
        // Not there (or just moved aside): create it ourselves. This fails if somebody made it in between.
        fs::create_dir(dir).ok()?;
        if check_dir(dir) != Trust::Trusted {
            return None;
        }
    }
    let locked = Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    // and make sure it is still the folder we made
    (locked && check_dir(dir) == Trust::Trusted).then(|| dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("airhop-statedir-{}-{name}", std::process::id()))
    }

    #[test]
    fn only_system_and_administrators_are_trusted_owners() {
        assert!(is_trusted_owner("S-1-5-18"));
        assert!(is_trusted_owner("S-1-5-32-544"));
        assert!(!is_trusted_owner("S-1-5-32-545")); // Users
        assert!(!is_trusted_owner("S-1-1-0")); // Everyone
        assert!(!is_trusted_owner("S-1-5-21-1-2-3-1001")); // an ordinary user
        assert!(!is_trusted_owner(""));
    }

    #[test]
    fn a_missing_path_is_missing() {
        assert_eq!(check_dir(&temp("does-not-exist")), Trust::Missing);
    }

    #[test]
    fn the_owner_of_a_real_folder_can_be_read() {
        let d = temp("owner");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        let sid = owner_sid(&d).expect("owner");
        assert!(sid.starts_with("S-1-"), "{sid}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_plain_file_is_not_a_state_folder() {
        let f = temp("file");
        fs::write(&f, "x").unwrap();
        assert!(matches!(check_dir(&f), Trust::Untrusted(w) if w.contains("not a folder")));
        let _ = fs::remove_file(&f);
    }

    #[test]
    fn a_junction_is_never_followed_and_is_moved_aside_as_a_link() {
        let target = temp("junction-target");
        let link = temp("junction");
        let _ = fs::remove_dir_all(&target);
        let _ = fs::remove_dir(&link);
        fs::create_dir(&target).unwrap();
        fs::write(target.join("precious.txt"), "keep me").unwrap();
        let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&target).output().map(|o| o.status.success()).unwrap_or(false);
        assert!(made, "could not create a junction for the test");

        assert!(matches!(check_dir(&link), Trust::Untrusted(w) if w.contains("link")));
        let aside = quarantine(&link).unwrap();
        assert!(!link.exists(), "the link must be gone from its old place");
        assert!(target.join("precious.txt").exists(), "what the link pointed to must be untouched");

        let _ = fs::remove_dir(&aside); // removes the link only
        let _ = fs::remove_dir_all(&target);
    }

    #[test]
    fn quarantine_moves_a_folder_aside_without_deleting_it() {
        let d = temp("aside");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("note.txt"), "someone's data").unwrap();
        let aside = quarantine(&d).unwrap();
        assert!(!d.exists());
        assert_eq!(fs::read_to_string(aside.join("note.txt")).unwrap(), "someone's data");
        let _ = fs::remove_dir_all(&aside);
    }
}

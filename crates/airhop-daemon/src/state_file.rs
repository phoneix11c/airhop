//! Writes small JSON state files for the service: private directory, private file, atomic replace.
//! On Unix the privacy comes from file modes. On Windows the service's state directory
//! (`%ProgramData%\Airhop`) is locked to SYSTEM and Administrators when the service starts.

use serde::Serialize;
use std::{fs, io, io::Write, path::Path};

pub fn write_json_atomic<T: Serialize>(path: &Path, data: &T) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no parent directory"))?;
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    // write to a temp file and rename, so a crash never leaves half a file
    let tmp = path.with_extension("json.tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(serde_json::to_string_pretty(data).map_err(io::Error::other)?.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

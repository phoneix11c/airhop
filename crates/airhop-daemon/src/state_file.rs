//! Writes small JSON state files for the service: private directory, private file, atomic replace.

use serde::Serialize;
use std::{
    fs, io,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub fn write_json_atomic<T: Serialize>(path: &Path, data: &T) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no parent directory"))?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    // write to a temp file and rename, so a crash never leaves half a file
    let tmp = path.with_extension("json.tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(serde_json::to_string_pretty(data).map_err(io::Error::other)?.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

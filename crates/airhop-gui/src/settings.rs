//! Remembers the form between runs: `~/.config/airhop/settings.json` (Windows: `%APPDATA%\Airhop\settings.json`), readable only by the user
//! (it includes the hotspot password, like NetworkManager's stored Wi-Fi secrets).

use serde::{Deserialize, Serialize};
use std::{fs, io, io::Write, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub ssid: String,
    pub password: String,
    /// Name of the chosen internet source adapter.
    pub source: Option<String>,
    pub security_index: i32,
    pub band_index: i32,
    pub channel: String,
    pub hidden: bool,
    pub max_clients: String,
    pub dns_index: i32,
    pub custom_dns: String,
    pub advanced_open: bool,
    /// Wi-Fi adapter that hosts the hotspot; `None` = automatic.
    pub ap_adapter: Option<String>,
    pub autostart: bool,
}

#[cfg(windows)]
pub fn default_path() -> Option<PathBuf> {
    // %APPDATA% is inside the user's profile, which other (non-administrator) users cannot read
    let base = std::env::var_os("APPDATA").map(PathBuf::from).filter(|p| p.is_absolute())?;
    Some(base.join("Airhop").join("settings.json"))
}

#[cfg(not(windows))]
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("airhop").join("settings.json"))
}

/// `None` if there is no usable settings file (first run, or unreadable/corrupt).
pub fn load_from(path: &PathBuf) -> Option<Settings> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub fn save_to(path: &PathBuf, s: &Settings) -> io::Result<()> {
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
    f.write_all(serde_json::to_string_pretty(s).map_err(io::Error::other)?.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

pub fn load() -> Option<Settings> {
    load_from(&default_path()?)
}

pub fn save(s: &Settings) -> io::Result<()> {
    save_to(&default_path().ok_or_else(|| io::Error::other("no home directory"))?, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("airhop-test-{}-{name}", std::process::id())).join("settings.json")
    }

    #[test]
    fn round_trip_is_private() {
        let p = tmp("rt");
        let s = Settings { ssid: "n".into(), password: "secret-pass".into(), source: Some("tun0".into()), hidden: true, dns_index: 3, ..Default::default() };
        save_to(&p, &s).unwrap();
        assert_eq!(load_from(&p), Some(s));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn missing_or_corrupt_file_is_none_and_old_files_still_load() {
        let p = tmp("bad");
        assert_eq!(load_from(&p), None);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "{ not json").unwrap();
        assert_eq!(load_from(&p), None);
        // a file written by an older version (fewer fields) still loads
        fs::write(&p, r#"{"ssid":"old"}"#).unwrap();
        assert_eq!(load_from(&p).unwrap().ssid, "old");
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }
}

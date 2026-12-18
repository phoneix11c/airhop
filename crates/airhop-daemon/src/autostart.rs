//! "Start the hotspot when the computer starts". The service remembers the settings of the hotspot
//! that was started with `autostart` set, in a root-only file (like NetworkManager does for Wi-Fi
//! passwords), and enables its own systemd unit so it runs at boot. Turning it off removes both.

use crate::state_file::write_json_atomic;
use airhop_core::config::HotspotConfig;
use std::{fs, io, path::PathBuf};
#[cfg(unix)]
use std::process::Command;

const UNIT: &str = "airhop.service";

type Runner = Box<dyn Fn(&[&str]) -> io::Result<()> + Send + Sync>;

pub struct Autostart {
    path: Option<PathBuf>,
    run: Runner,
}

/// Windows: the service itself is always set to start with the computer (the installer does that), so
/// "start at boot" only needs the remembered settings file; there is no unit to enable or disable.
#[cfg(windows)]
fn systemctl(_: &[&str]) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn systemctl(args: &[&str]) -> io::Result<()> {
    let out = Command::new("systemctl").args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("systemctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())))
    }
}

impl Autostart {
    /// `path = None`: not available (unprivileged development runs).
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path, run: Box::new(systemctl) }
    }

    #[cfg(test)]
    pub fn with_runner(path: Option<PathBuf>, run: Runner) -> Self {
        Self { path, run }
    }

    /// The remembered hotspot, if starting at boot is on.
    pub fn load(&self) -> Option<HotspotConfig> {
        let cfg: HotspotConfig = serde_json::from_str(&fs::read_to_string(self.path.as_ref()?).ok()?).ok()?;
        (cfg.autostart && cfg.validate().is_ok()).then_some(cfg)
    }

    /// Makes the stored state match `cfg.autostart`: remember the settings and enable the unit, or
    /// forget them and disable it. Nothing is touched when nothing changed.
    pub fn apply(&self, cfg: &HotspotConfig) -> Result<(), String> {
        if !cfg.autostart {
            return self.disable();
        }
        let Some(path) = &self.path else {
            return Err("starting at boot isn't available in this mode".into());
        };
        if self.load().as_ref() == Some(cfg) {
            return Ok(());
        }
        write_json_atomic(path, cfg).map_err(|e| format!("could not save the settings: {e}"))?;
        (self.run)(&["enable", UNIT]).map_err(|e| format!("could not enable the service at boot: {e}"))
    }

    pub fn disable(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        if !path.exists() {
            return Ok(());
        }
        fs::remove_file(path).map_err(|e| format!("could not remove the saved settings: {e}"))?;
        (self.run)(&["disable", UNIT]).map_err(|e| format!("could not disable the service at boot: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Mutex},
    };

    fn cfg(autostart: bool) -> HotspotConfig {
        HotspotConfig {
            ssid: "t".into(),
            password: "password1".into(),
            source_adapter: "tun0".into(),
            ap_adapter: "wlan0".into(),
            autostart,
            ..Default::default()
        }
    }

    fn setup(name: &str) -> (Autostart, Arc<Mutex<Vec<String>>>, PathBuf) {
        let path = std::env::temp_dir().join(format!("airhop-autostart-{}-{name}", std::process::id())).join("autostart.json");
        let calls = Arc::new(Mutex::new(vec![]));
        let c = calls.clone();
        let a = Autostart::with_runner(Some(path.clone()), Box::new(move |args| {
            c.lock().unwrap().push(args.join(" "));
            Ok(())
        }));
        (a, calls, path)
    }

    #[test]
    fn enabling_saves_privately_and_enables_the_unit_once() {
        let (a, calls, path) = setup("on");
        a.apply(&cfg(true)).unwrap();
        assert_eq!(calls.lock().unwrap().clone(), ["enable airhop.service"]);
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(a.load(), Some(cfg(true)));
        // starting the same hotspot again changes nothing
        a.apply(&cfg(true)).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
        // different settings are saved (and the unit enabled again: harmless)
        let mut changed = cfg(true);
        changed.ssid = "other".into();
        a.apply(&changed).unwrap();
        assert_eq!(a.load().unwrap().ssid, "other");
    }

    #[test]
    fn turning_it_off_forgets_the_settings_and_disables_the_unit() {
        let (a, calls, path) = setup("off");
        a.apply(&cfg(true)).unwrap();
        a.apply(&cfg(false)).unwrap();
        assert!(!path.exists());
        assert_eq!(a.load(), None);
        assert_eq!(calls.lock().unwrap().clone(), ["enable airhop.service", "disable airhop.service"]);
        // already off: nothing to do, nothing run
        a.apply(&cfg(false)).unwrap();
        a.disable().unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn unavailable_without_a_state_directory() {
        let a = Autostart::with_runner(None, Box::new(|_| Ok(())));
        assert!(a.apply(&cfg(true)).is_err());
        assert!(a.apply(&cfg(false)).is_ok());
        assert_eq!(a.load(), None);
    }

    #[test]
    fn a_failing_systemctl_is_reported_not_hidden() {
        let (_, _, path) = setup("fail");
        let a = Autostart::with_runner(Some(path), Box::new(|_| Err(io::Error::other("boom"))));
        assert!(a.apply(&cfg(true)).unwrap_err().contains("boom"));
    }

    #[test]
    fn corrupt_or_invalid_files_are_ignored() {
        let (a, _, path) = setup("bad");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ nope").unwrap();
        assert_eq!(a.load(), None);
        // a saved config that no longer validates is not started
        let mut bad = cfg(true);
        bad.password = "x".into();
        fs::write(&path, serde_json::to_string(&bad).unwrap()).unwrap();
        assert_eq!(a.load(), None);
    }
}

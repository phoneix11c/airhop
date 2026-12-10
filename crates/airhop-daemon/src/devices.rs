//! Device history. Remembers every device the hotspot has seen (name, last address, when it was
//! first and last connected, lifetime data use, and whether it is blocked) in a root-only file, so
//! it keeps working when the GUI is closed and survives restarts.

use airhop_core::device::{clean_name, is_private_mac, os_from_vendor_class, valid_mac, Device, LiveDevice};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// History is capped so the file can never grow without bound.
const MAX_RECORDS: usize = 500;
/// Counters change every poll; write them out at most this often.
const COUNTER_SAVE_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct Record {
    mac: String,
    custom_name: Option<String>,
    hostname: Option<String>,
    ip: Option<String>,
    vendor_class: Option<String>,
    first_seen: u64,
    last_seen: u64,
    total_rx: u64,
    total_tx: u64,
    blocked: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct FileData {
    version: u32,
    devices: Vec<Record>,
}

/// MAC prefix -> maker, from the IEEE registry shipped by hwdata (Fedora) or ieee-data (Debian).
/// Loaded the first time it is needed; if no file exists, makers are simply not shown.
pub struct Oui {
    paths: Vec<PathBuf>,
    map: Option<HashMap<[u8; 3], String>>,
    tried: bool,
}

impl Oui {
    pub fn system() -> Self {
        Self {
            paths: ["/usr/share/hwdata/oui.txt", "/usr/share/ieee-data/oui.txt", "/usr/share/misc/oui.txt"]
                .map(PathBuf::from)
                .to_vec(),
            map: None,
            tried: false,
        }
    }

    #[cfg(test)]
    pub fn from_text(t: &str) -> Self {
        Self { paths: vec![], map: Some(Self::parse(t)), tried: true }
    }

    #[cfg(test)]
    pub fn none() -> Self {
        Self { paths: vec![], map: None, tried: true }
    }

    /// Lines look like `E8-0A-B9   (hex)\t\tCisco Systems, Inc`.
    fn parse(text: &str) -> HashMap<[u8; 3], String> {
        let mut m = HashMap::new();
        for line in text.lines() {
            let Some((prefix, rest)) = line.split_once("(hex)") else { continue };
            let bytes: Vec<u8> = prefix.trim().split('-').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
            if bytes.len() == 3 {
                m.insert([bytes[0], bytes[1], bytes[2]], rest.trim().to_string());
            }
        }
        m
    }

    pub fn vendor(&mut self, mac: &str) -> Option<String> {
        if !self.tried {
            self.tried = true;
            self.map = self.paths.iter().find_map(|p| fs::read_to_string(p).ok()).map(|t| Self::parse(&t));
        }
        let b: Vec<u8> = mac.split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
        if b.len() != 6 {
            return None;
        }
        self.map.as_ref()?.get(&[b[0], b[1], b[2]]).cloned()
    }
}

pub struct DeviceStore {
    path: Option<PathBuf>,
    records: BTreeMap<String, Record>,
    /// Counters of the current connection, to turn them into increments of the lifetime totals.
    snapshots: HashMap<String, (u64, u64)>,
    oui: Oui,
    dirty_now: bool,
    dirty_counters: bool,
    last_save: Instant,
}

impl DeviceStore {
    /// `path = None` keeps everything in memory (tests, unprivileged development runs).
    pub fn new(path: Option<PathBuf>, oui: Oui) -> Self {
        let records = path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<FileData>(&t).ok())
            .map(|f| f.devices.into_iter().filter(|r| valid_mac(&r.mac)).map(|r| (r.mac.clone(), r)).collect())
            .unwrap_or_default();
        Self { path, records, snapshots: HashMap::new(), oui, dirty_now: false, dirty_counters: false, last_save: Instant::now() }
    }

    pub fn blocked_macs(&self) -> Vec<String> {
        self.records.values().filter(|r| r.blocked).map(|r| r.mac.clone()).collect()
    }

    pub fn is_blocked(&self, mac: &str) -> bool {
        self.records.get(mac).is_some_and(|r| r.blocked)
    }

    /// Remembers the block even for a device that is offline or has never connected.
    pub fn set_blocked(&mut self, mac: &str, blocked: bool, now: u64) {
        let r = self.records.entry(mac.to_string()).or_insert_with(|| Record { mac: mac.to_string(), first_seen: now, last_seen: now, ..Default::default() });
        if r.blocked != blocked {
            r.blocked = blocked;
            self.dirty_now = true;
        }
        self.save_if_due();
    }

    pub fn rename(&mut self, mac: &str, name: Option<&str>) -> Result<(), String> {
        let new = name.map(clean_name).transpose()?;
        let r = self.records.get_mut(mac).ok_or("unknown device")?;
        if r.custom_name != new {
            r.custom_name = new;
            self.dirty_now = true;
        }
        self.save_if_due();
        Ok(())
    }

    /// Removes a device from the history. A connected device cannot be forgotten.
    pub fn forget(&mut self, mac: &str) -> Result<(), String> {
        if self.snapshots.contains_key(mac) {
            return Err("this device is connected right now".into());
        }
        if self.records.remove(mac).is_some() {
            self.dirty_now = true;
        }
        self.save_if_due();
        Ok(())
    }

    /// Call when the hotspot stops: everything is offline from now on.
    pub fn all_disconnected(&mut self) {
        if !self.snapshots.is_empty() {
            self.snapshots.clear();
            self.dirty_now = true;
        }
        self.save_if_due();
    }

    /// Folds the devices connected right now into the history and returns the full list:
    /// connected devices first, then previously seen ones, most recent first.
    pub fn merge(&mut self, live: &[LiveDevice], now: u64) -> Vec<Device> {
        let mut live_by_mac: HashMap<&str, &LiveDevice> = HashMap::new();
        for d in live.iter().filter(|d| valid_mac(&d.mac)) {
            live_by_mac.insert(d.mac.as_str(), d);
        }
        for d in live_by_mac.values() {
            let was_online = self.snapshots.contains_key(&d.mac);
            let is_new = !self.records.contains_key(&d.mac);
            let r = self.records.entry(d.mac.clone()).or_insert_with(|| Record { mac: d.mac.clone(), first_seen: now, ..Default::default() });
            let mut changed = is_new || !was_online;
            for (field, value) in [(&mut r.hostname, &d.hostname), (&mut r.ip, &d.ip), (&mut r.vendor_class, &d.vendor_class)] {
                if value.is_some() && field != value {
                    *field = value.clone();
                    changed = true;
                }
            }
            r.last_seen = now;
            // Lifetime totals grow by what this connection added since the last look. A smaller
            // counter means the device reconnected and the kernel started over.
            let (dr, dt) = match self.snapshots.get(&d.mac) {
                Some(&(r0, t0)) if d.rx_bytes >= r0 && d.tx_bytes >= t0 => (d.rx_bytes - r0, d.tx_bytes - t0),
                _ => (d.rx_bytes, d.tx_bytes),
            };
            r.total_rx = r.total_rx.saturating_add(dr);
            r.total_tx = r.total_tx.saturating_add(dt);
            self.snapshots.insert(d.mac.clone(), (d.rx_bytes, d.tx_bytes));
            self.dirty_now |= changed;
            self.dirty_counters = true;
        }
        // devices that were connected and are gone: the connection ended
        let gone: Vec<String> = self.snapshots.keys().filter(|m| !live_by_mac.contains_key(m.as_str())).cloned().collect();
        for m in gone {
            self.snapshots.remove(&m);
            self.dirty_now = true;
        }
        self.evict_if_needed();

        let mut out: Vec<Device> = Vec::with_capacity(self.records.len());
        let macs: Vec<String> = self.records.keys().cloned().collect();
        for mac in macs {
            let r = &self.records[&mac];
            let l = live_by_mac.get(mac.as_str());
            let private = is_private_mac(&mac);
            let vendor = if private { None } else { self.oui.vendor(&mac) };
            out.push(Device {
                mac: mac.clone(),
                online: l.is_some(),
                ip: l.and_then(|l| l.ip.clone()).or_else(|| r.ip.clone()),
                hostname: l.and_then(|l| l.hostname.clone()).or_else(|| r.hostname.clone()),
                custom_name: r.custom_name.clone(),
                vendor,
                os_hint: r.vendor_class.as_deref().and_then(os_from_vendor_class).map(String::from),
                private_mac: private,
                signal_dbm: l.and_then(|l| l.signal_dbm),
                session_rx: l.map_or(0, |l| l.rx_bytes),
                session_tx: l.map_or(0, |l| l.tx_bytes),
                total_rx: r.total_rx,
                total_tx: r.total_tx,
                connected_secs: l.map_or(0, |l| l.connected_secs),
                first_seen: r.first_seen,
                last_seen: r.last_seen,
                blocked: r.blocked,
            });
        }
        out.sort_by(|a, b| b.online.cmp(&a.online).then(b.last_seen.cmp(&a.last_seen)).then(a.mac.cmp(&b.mac)));
        self.save_if_due();
        out
    }

    /// Drops the least interesting old entries once the history is full: offline, unnamed and
    /// not blocked first, oldest first.
    fn evict_if_needed(&mut self) {
        while self.records.len() > MAX_RECORDS {
            let victim = self
                .records
                .values()
                .filter(|r| !self.snapshots.contains_key(&r.mac))
                .min_by_key(|r| (r.blocked || r.custom_name.is_some(), r.last_seen))
                .map(|r| r.mac.clone());
            match victim {
                Some(m) => {
                    self.records.remove(&m);
                    self.dirty_now = true;
                }
                None => break,
            }
        }
    }

    fn save_if_due(&mut self) {
        if self.dirty_now || (self.dirty_counters && self.last_save.elapsed() >= COUNTER_SAVE_INTERVAL) {
            let _ = self.save(); // best effort: history is a convenience, never a reason to fail
        }
    }

    /// Writes any unsaved changes now (hotspot stop, service shutdown).
    pub fn flush(&mut self) {
        if self.dirty_now || self.dirty_counters {
            let _ = self.save();
        }
    }

    fn save(&mut self) -> io::Result<()> {
        self.dirty_now = false;
        self.dirty_counters = false;
        self.last_save = Instant::now();
        let Some(path) = &self.path else { return Ok(()) };
        write_atomic(path, &FileData { version: 1, devices: self.records.values().cloned().collect() })
    }
}

fn write_atomic(path: &Path, data: &FileData) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no parent directory"))?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let tmp = path.with_extension("json.tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(serde_json::to_string_pretty(data).map_err(io::Error::other)?.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(mac: &str, rx: u64, tx: u64) -> LiveDevice {
        LiveDevice { mac: mac.into(), ip: Some("10.77.0.20".into()), rx_bytes: rx, tx_bytes: tx, ..Default::default() }
    }

    const A: &str = "44:9b:c1:49:06:bc";
    const B: &str = "02:00:00:00:00:02";

    fn store() -> DeviceStore {
        DeviceStore::new(None, Oui::from_text("44-9B-C1   (hex)\t\tApple, Inc.\n"))
    }

    #[test]
    fn remembers_devices_after_they_leave() {
        let mut s = store();
        let d = s.merge(&[live(A, 100, 200)], 1000);
        assert_eq!(d.len(), 1);
        assert!(d[0].online && d[0].first_seen == 1000);
        assert_eq!(d[0].vendor.as_deref(), Some("Apple, Inc."));
        // it disconnects: still listed, as offline, with its history
        let d = s.merge(&[], 1060);
        assert_eq!(d.len(), 1);
        assert!(!d[0].online);
        assert_eq!((d[0].first_seen, d[0].last_seen), (1000, 1000));
        assert_eq!((d[0].total_rx, d[0].total_tx, d[0].session_rx), (100, 200, 0));
        assert_eq!(d[0].ip.as_deref(), Some("10.77.0.20"), "last known address is kept");
    }

    #[test]
    fn lifetime_totals_survive_reconnects() {
        let mut s = store();
        s.merge(&[live(A, 100, 1000)], 1);
        s.merge(&[live(A, 150, 1500)], 2); // +50 / +500 on the same connection
        s.merge(&[], 3); // leaves
        let d = s.merge(&[live(A, 10, 20)], 4); // reconnects, kernel counters restart at ~0
        assert_eq!((d[0].total_rx, d[0].total_tx), (160, 1520));
        assert_eq!((d[0].session_rx, d[0].session_tx), (10, 20));
        assert_eq!(d[0].first_seen, 1, "first seen does not move");
        assert_eq!(d[0].last_seen, 4);
    }

    #[test]
    fn online_devices_sort_first_then_most_recent() {
        let mut s = store();
        s.merge(&[live(A, 0, 0)], 10);
        s.merge(&[live(B, 0, 0)], 20);
        let d = s.merge(&[live(A, 0, 0)], 30);
        assert_eq!((d[0].mac.as_str(), d[0].online), (A, true));
        assert_eq!((d[1].mac.as_str(), d[1].online), (B, false));
    }

    #[test]
    fn block_is_remembered_even_for_unseen_devices() {
        let mut s = store();
        s.set_blocked(B, true, 5);
        assert_eq!(s.blocked_macs(), [B]);
        let d = s.merge(&[], 6);
        assert!(d[0].blocked && !d[0].online);
        s.set_blocked(B, false, 7);
        assert!(s.blocked_macs().is_empty());
    }

    #[test]
    fn rename_and_forget_rules() {
        let mut s = store();
        s.merge(&[live(A, 0, 0)], 1);
        s.rename(A, Some("  Dad's phone ")).unwrap();
        assert_eq!(s.merge(&[live(A, 0, 0)], 2)[0].custom_name.as_deref(), Some("Dad's phone"));
        assert!(s.rename(A, Some("   ")).is_err());
        assert!(s.rename("aa:aa:aa:aa:aa:aa", Some("x")).is_err(), "cannot name a device we never saw");
        assert!(s.forget(A).is_err(), "connected devices cannot be forgotten");
        s.rename(A, None).unwrap();
        assert_eq!(s.merge(&[live(A, 0, 0)], 3)[0].custom_name, None);
        s.merge(&[], 4);
        s.forget(A).unwrap();
        assert!(s.merge(&[], 5).is_empty());
    }

    #[test]
    fn private_addresses_get_no_vendor() {
        let mut s = DeviceStore::new(None, Oui::from_text("02-00-00   (hex)\t\tShould Not Appear\n"));
        let d = s.merge(&[live(B, 0, 0)], 1);
        assert!(d[0].private_mac && d[0].vendor.is_none());
        assert_eq!(d[0].display_name(), "Device with private address");
    }

    #[test]
    fn hostname_and_os_hint_are_kept() {
        let mut s = store();
        let mut l = live(A, 0, 0);
        l.hostname = Some("Pixel-8".into());
        l.vendor_class = Some("android-dhcp-14".into());
        s.merge(&[l], 1);
        // later sightings without the info keep what we learned
        let d = s.merge(&[live(A, 0, 0)], 2);
        assert_eq!((d[0].hostname.as_deref(), d[0].os_hint.as_deref()), (Some("Pixel-8"), Some("Android")));
    }

    #[test]
    fn history_is_capped_but_named_and_blocked_survive() {
        let mut s = store();
        s.set_blocked("02:00:00:00:ff:01", true, 1);
        s.merge(&[live("02:00:00:00:ff:02", 0, 0)], 2);
        s.rename("02:00:00:00:ff:02", Some("keep me")).unwrap();
        s.merge(&[], 3);
        for i in 0..(MAX_RECORDS as u64 + 20) {
            let mac = format!("02:00:00:{:02x}:{:02x}:00", (i >> 8) as u8, i as u8);
            s.merge(&[live(&mac, 0, 0)], 100 + i);
        }
        let all = s.merge(&[], 9999);
        assert!(all.len() <= MAX_RECORDS);
        assert!(all.iter().any(|d| d.mac == "02:00:00:00:ff:01"), "blocked device kept");
        assert!(all.iter().any(|d| d.mac == "02:00:00:00:ff:02"), "named device kept");
    }

    #[test]
    fn persistence_round_trip_and_privacy() {
        let dir = std::env::temp_dir().join(format!("airhop-devtest-{}", std::process::id()));
        let path = dir.join("devices.json");
        {
            let mut s = DeviceStore::new(Some(path.clone()), Oui::none());
            s.merge(&[live(A, 5, 6)], 50);
            s.rename(A, Some("Laptop")).unwrap();
            s.set_blocked(A, true, 51);
            s.flush();
        }
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let mut s = DeviceStore::new(Some(path.clone()), Oui::none());
        let d = s.merge(&[], 60);
        assert_eq!((d[0].custom_name.as_deref(), d[0].blocked, d[0].total_rx, d[0].first_seen), (Some("Laptop"), true, 5, 50));
        // corrupt or foreign files never crash the service
        fs::write(&path, "{ nope").unwrap();
        assert!(DeviceStore::new(Some(path), Oui::none()).merge(&[], 1).is_empty());
    }

    #[test]
    fn oui_parsing() {
        let mut o = Oui::from_text("E8-0A-B9   (hex)\t\tCisco Systems, Inc\nE80AB9     (base 16)\t\tCisco Systems, Inc\n\t\t\t\tAddress line\n");
        assert_eq!(o.vendor("e8:0a:b9:12:34:56").as_deref(), Some("Cisco Systems, Inc"));
        assert_eq!(o.vendor("00:00:00:00:00:00"), None);
        assert_eq!(o.vendor("garbage"), None);
    }
}

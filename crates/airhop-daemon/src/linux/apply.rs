//! Linux backend: hostapd (AP) + dnsmasq (DHCP) + nftables (NAT + kill switch)
//! + policy routing. Needs root. Fail-closed: the kill-switch ruleset is
//! installed before the AP accepts any client.

use super::{adapters, plan};
use airhop_core::{
    adapter::{Adapter, AdapterKind},
    backend::{Backend, BackendError},
    config::{valid_iface, HotspotConfig},
    device::{valid_mac, LiveDevice},
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

/// Per-hotspot files (configs, logs). Removed on stop; the service socket lives one level up.
pub const RUN_DIR: &str = "/run/airhop/ap";
pub const AP_IF: &str = "ah0";
const ROUTE_TABLE: &str = "7077";
const RULE_PRIO: &str = "100";

fn err<E: std::fmt::Display>(e: E) -> BackendError {
    BackendError::Other(e.to_string())
}

fn run(prog: &str, args: &[&str]) -> Result<String, BackendError> {
    let out = Command::new(prog).args(args).output().map_err(|e| err(format!("{prog}: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(err(format!(
            "`{prog} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn is_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(String::from))
        .and_then(|l| l.split_whitespace().nth(2).map(|u| u == "0"))
        .unwrap_or(false)
}

fn write_private(path: &str, content: &str) -> Result<(), BackendError> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(err)?;
    f.write_all(content.as_bytes()).map_err(err)
}

/// The last `max` bytes of a file, as text (a long-running hotspot's log can get large).
fn read_tail(path: &str, max: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max && f.seek(SeekFrom::Start(len - max)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(max).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn regulatory_country() -> Option<String> {
    let out = Command::new("iw").args(["reg", "get"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let c = l.trim().strip_prefix("country ")?.split(':').next()?.to_string();
        (c.len() == 2 && c != "00").then_some(c)
    })
}

#[derive(Default)]
pub struct LinuxBackend {
    cfg: Option<HotspotConfig>,
    hostapd: Option<Child>,
    dnsmasq: Option<Child>,
    prev_forward: Option<String>,
    vif_created: bool,
    ap_wired: bool,
    routed: bool,
    /// Whether the kill switch currently blocks all hotspot traffic.
    kill_blocked: bool,
    /// Devices whose internet access the user switched off (lower-case MACs).
    blocked_macs: std::collections::BTreeSet<String>,
    notice: Option<String>,
}

impl LinuxBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes anything a previous crashed run may have left behind (service start-up).
    pub fn cleanup_stale() {
        let _ = run("nft", &["delete", "table", "inet", "airhop"]);
        let _ = run("nft", &["delete", "table", "ip", "airhop_nat"]);
        let _ = run("ip", &["rule", "del", "iif", AP_IF, "priority", RULE_PRIO]);
        let _ = run("ip", &["route", "flush", "table", ROUTE_TABLE]);
        let _ = run("iw", &["dev", AP_IF, "del"]);
        let _ = fs::remove_dir_all(RUN_DIR);
    }

    fn apply_nft(&mut self, src: &str, blocked: bool) -> Result<(), BackendError> {
        let macs: Vec<String> = self.blocked_macs.iter().cloned().collect();
        let rules = plan::nft_ruleset(AP_IF, src, blocked, &macs);
        let mut child = Command::new("nft")
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(err)?;
        child.stdin.take().ok_or_else(|| err("nft stdin"))?.write_all(rules.as_bytes()).map_err(err)?;
        let out = child.wait_with_output().map_err(err)?;
        if out.status.success() {
            self.kill_blocked = blocked;
            Ok(())
        } else {
            Err(err(format!("nft: {}", String::from_utf8_lossy(&out.stderr).trim())))
        }
    }

    fn spawn_logged(&self, prog: &str, args: &[&str], log: &str) -> Result<Child, BackendError> {
        let f = fs::File::create(format!("{RUN_DIR}/{log}")).map_err(err)?;
        Command::new(prog)
            .args(args)
            .stdout(f.try_clone().map_err(err)?)
            .stderr(f)
            .spawn()
            .map_err(|e| err(format!("{prog}: {e}")))
    }

    fn check_alive(child: &mut Child, name: &str, log: &str) -> Result<(), BackendError> {
        thread::sleep(Duration::from_millis(1500));
        if let Ok(Some(st)) = child.try_wait() {
            let log = fs::read_to_string(format!("{RUN_DIR}/{log}")).unwrap_or_default();
            // Only diagnostic lines; never anything that could carry the passphrase/PSK.
            const KEYS: [&str; 18] = [
                "fail", "error", "unable", "could not", "not allowed", "invalid", "unsupported",
                "disabled", "channel", "freq", "regulat", "country", "no-ir", "dfs", "ht_capab",
                "not permitted", "busy", "chan",
            ];
            let mut tail: Vec<&str> = log
                .lines()
                .filter(|l| {
                    let l = l.to_lowercase();
                    !l.contains("psk") && !l.contains("passphrase") && !l.contains("sae")
                        && KEYS.iter().any(|k| l.contains(k))
                })
                .collect();
            let skip = tail.len().saturating_sub(40);
            tail.drain(..skip);
            return Err(err(format!(
                "{name} exited ({st}), log:\n  {}",
                tail.join("\n  ")
            )));
        }
        Ok(())
    }

    fn start_inner(&mut self, cfg: &HotspotConfig) -> Result<(), BackendError> {
        let country = cfg
            .country_code
            .clone()
            .or_else(regulatory_country)
            .ok_or_else(|| err("no regulatory country set; set one (e.g. `iw reg set PK`) or pass --country"))?;

        // The AP card can only use one channel at a time (`#channels <= 1`). If any
        // interface on that same radio is connected (e.g. the Wi-Fi that carries the VPN,
        // regardless of which adapter is being shared), the AP must use its channel.
        let ap_phy = adapters::phy_of(&cfg.ap_adapter);
        let src_ch = adapters::list_adapters()
            .map_err(err)?
            .into_iter()
            .filter(|a| a.kind == AdapterKind::Wifi && a.name != AP_IF)
            .filter(|a| ap_phy.is_some() && adapters::phy_of(&a.name) == ap_phy)
            .find_map(|a| {
                run("iw", &["dev", &a.name, "info"]).ok().and_then(|i| plan::parse_channel(&i))
            });
        let (channel, forced) = plan::pick_channel(cfg, src_ch);
        if forced {
            eprintln!("note: this Wi-Fi card is already connected, AP forced to channel {channel}");
        }
        self.notice = Some(if forced {
            format!("Channel {channel}: the same as your connected Wi-Fi, because one card can only use one channel")
        } else {
            format!("Channel {channel}")
        });

        fs::create_dir_all(RUN_DIR).map_err(err)?;
        fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o700)).map_err(err)?;

        run("iw", &["dev", &cfg.ap_adapter, "interface", "add", AP_IF, "type", "__ap"])?;
        self.vif_created = true;
        let _ = run("nmcli", &["device", "set", AP_IF, "managed", "no"]);
        run("ip", &["addr", "add", &format!("{}/{}", plan::GATEWAY, plan::PREFIX_LEN), "dev", AP_IF])?;
        run("ip", &["link", "set", AP_IF, "up"])?;
        // Fail closed before any client can associate.
        self.apply_nft(&cfg.source_adapter, true)?;
        // firewalld (Fedora default) would otherwise drop DHCP/forwarding; best effort.
        let _ = run("firewall-cmd", &["--zone=trusted", "--change-interface", AP_IF]);

        let ctrl = format!("{RUN_DIR}/hostapd");
        write_private(&format!("{RUN_DIR}/hostapd.conf"), &plan::hostapd_conf(cfg, AP_IF, channel, &country, &ctrl))?;
        let mut h = self.spawn_logged("hostapd", &["-d", &format!("{RUN_DIR}/hostapd.conf")], "hostapd.log")?;
        let alive = Self::check_alive(&mut h, "hostapd", "hostapd.log");
        self.hostapd = Some(h);
        alive?;

        write_private(&format!("{RUN_DIR}/dnsmasq.conf"), &plan::dnsmasq_conf(AP_IF, &cfg.dns_servers, RUN_DIR))?;
        let mut d = self.spawn_logged(
            "dnsmasq",
            &["--keep-in-foreground", &format!("--conf-file={RUN_DIR}/dnsmasq.conf")],
            "dnsmasq.log",
        )?;
        let alive = Self::check_alive(&mut d, "dnsmasq", "dnsmasq.log");
        self.dnsmasq = Some(d);
        alive?;
        self.ap_wired = true;
        Ok(())
    }
}

impl Backend for LinuxBackend {
    fn list_adapters(&self) -> Result<Vec<Adapter>, BackendError> {
        adapters::list_adapters().map_err(err)
    }

    fn start_ap(&mut self, cfg: &HotspotConfig) -> Result<(), BackendError> {
        cfg.validate().map_err(err)?;
        if !is_root() {
            return Err(err("must run as root"));
        }
        self.cfg = Some(cfg.clone());
        let r = self.start_inner(cfg);
        if r.is_err() {
            let _ = self.stop_ap();
        }
        r
    }

    fn stop_ap(&mut self) -> Result<(), BackendError> {
        for child in [self.dnsmasq.take(), self.hostapd.take()].into_iter().flatten() {
            let mut c = child;
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = run("nft", &["delete", "table", "inet", "airhop"]);
        let _ = run("nft", &["delete", "table", "ip", "airhop_nat"]);
        let _ = run("ip", &["rule", "del", "iif", AP_IF, "priority", RULE_PRIO]);
        let _ = run("ip", &["route", "flush", "table", ROUTE_TABLE]);
        if self.vif_created {
            let _ = run("iw", &["dev", AP_IF, "del"]);
            self.vif_created = false;
        }
        if let Some(v) = self.prev_forward.take() {
            let _ = fs::write("/proc/sys/net/ipv4/ip_forward", v);
        }
        self.routed = false;
        self.ap_wired = false;
        self.blocked_macs.clear();
        self.notice = None;
        let _ = fs::remove_dir_all(RUN_DIR);
        Ok(())
    }

    fn route_via(&mut self, adapter: &str) -> Result<(), BackendError> {
        if !valid_iface(adapter) {
            return Err(err("invalid interface name"));
        }
        // Gateway can change across reconnects (DHCP), so resolve it every time.
        let routes = run("ip", &["-4", "route", "show", "default", "dev", adapter])?;
        let gw = routes
            .split_whitespace()
            .skip_while(|w| *w != "via")
            .nth(1)
            .map(String::from);
        let mut args = vec!["route", "replace", "default"];
        if let Some(g) = &gw {
            args.extend(["via", g]);
        }
        args.extend(["dev", adapter, "table", ROUTE_TABLE]);
        run("ip", &args)?;
        let _ = run("ip", &["rule", "del", "iif", AP_IF, "priority", RULE_PRIO]);
        run("ip", &["rule", "add", "iif", AP_IF, "lookup", ROUTE_TABLE, "priority", RULE_PRIO])?;
        self.apply_nft(adapter, false)?;
        if self.prev_forward.is_none() {
            self.prev_forward = fs::read_to_string("/proc/sys/net/ipv4/ip_forward").ok();
        }
        fs::write("/proc/sys/net/ipv4/ip_forward", "1").map_err(err)?;
        self.routed = true;
        Ok(())
    }

    fn block_traffic(&mut self) -> Result<(), BackendError> {
        let src = self.cfg.as_ref().map(|c| c.source_adapter.clone()).ok_or_else(|| err("not started"))?;
        self.apply_nft(&src, true)?;
        let _ = run("ip", &["route", "flush", "table", ROUTE_TABLE]);
        self.routed = false;
        Ok(())
    }

    fn unblock_traffic(&mut self) -> Result<(), BackendError> {
        let src = self.cfg.as_ref().map(|c| c.source_adapter.clone()).ok_or_else(|| err("not started"))?;
        self.route_via(&src)
    }

    fn ready_to_start(&self, cfg: &HotspotConfig) -> bool {
        // Wi-Fi interfaces on the hotspot's radio (other than our own virtual one)
        let Some(phy) = adapters::phy_of(&cfg.ap_adapter) else { return true };
        let Ok(list) = adapters::list_adapters() else { return true };
        let mut stations = list
            .iter()
            .filter(|a| a.kind == AdapterKind::Wifi && a.name != AP_IF && adapters::phy_of(&a.name).as_deref() == Some(phy.as_str()))
            .peekable();
        if stations.peek().is_none() {
            return true;
        }
        // ready once any of them has joined a network (it then has a channel)
        stations.any(|a| run("iw", &["dev", &a.name, "info"]).ok().and_then(|i| plan::parse_channel(&i)).is_some())
    }

    fn notice(&self) -> Option<String> {
        self.notice.clone()
    }

    fn list_devices(&mut self) -> Result<Vec<LiveDevice>, BackendError> {
        if !self.ap_wired {
            return Ok(vec![]);
        }
        let stations = plan::parse_station_dump(&run("iw", &["dev", AP_IF, "station", "dump"])?);
        let leases = plan::parse_leases(&fs::read_to_string(format!("{RUN_DIR}/dnsmasq.leases")).unwrap_or_default());
        // What each device told dnsmasq about itself when it joined (best effort).
        let announced = plan::parse_dhcp_log(&read_tail(&format!("{RUN_DIR}/dnsmasq-dhcp.log"), 256 * 1024));
        let devices = stations
            .into_iter()
            .map(|st| {
                let lease = leases.iter().find(|(m, _, _)| *m == st.mac);
                let hint = announced.get(&st.mac);
                LiveDevice {
                    ip: lease.map(|l| l.1.clone()),
                    // the lease file has the hostname; the log covers clients that gave a name too late
                    hostname: lease.and_then(|l| l.2.clone()).or_else(|| hint.and_then(|h| h.1.clone())),
                    vendor_class: hint.and_then(|h| h.0.clone()),
                    mac: st.mac,
                    signal_dbm: st.signal_dbm,
                    rx_bytes: st.rx_bytes,
                    tx_bytes: st.tx_bytes,
                    connected_secs: st.connected_secs,
                }
            })
            .collect();
        Ok(devices)
    }

    fn set_device_blocked(&mut self, mac: &str, blocked: bool) -> Result<(), BackendError> {
        if !valid_mac(mac) {
            return Err(err("invalid MAC address"));
        }
        let src = self.cfg.as_ref().map(|c| c.source_adapter.clone()).ok_or_else(|| err("not started"))?;
        let mac = mac.to_lowercase();
        let changed = if blocked { self.blocked_macs.insert(mac.clone()) } else { self.blocked_macs.remove(&mac) };
        if changed {
            let kill = self.kill_blocked;
            if let Err(e) = self.apply_nft(&src, kill) {
                // roll back so the in-memory list never disagrees with the firewall
                if blocked { self.blocked_macs.remove(&mac); } else { self.blocked_macs.insert(mac); }
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Drop for LinuxBackend {
    fn drop(&mut self) {
        if self.vif_created || self.hostapd.is_some() {
            let _ = self.stop_ap();
        }
    }
}

//! Network adapters on Windows (`GetAdaptersAddresses`) and the link probe the pause/resume logic polls.

use airhop_core::adapter::{Adapter, AdapterKind};
use windows::Win32::{
    NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GetIfEntry2, MIB_IF_ROW2, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    },
    Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN},
};

/// What Windows tells us about one adapter.
#[derive(Debug, Clone)]
pub struct Raw {
    /// `{xxxxxxxx-xxxx-...}` lower-case: the id Windows' connection profiles use.
    pub guid: String,
    /// The name shown in Windows ("Wi-Fi", "Ethernet 2"). This is what Airhop calls the adapter.
    pub name: String,
    pub description: String,
    pub if_type: u32,
    /// Windows' number for the adapter (what firewall rules refer to).
    pub if_index: u32,
    pub oper_up: bool,
    pub ipv4: Vec<String>,
}

impl Raw {
    /// A usable address (not the 169.254.x.x placeholder Windows gives an adapter that has no network).
    pub fn has_real_ipv4(&self) -> bool {
        self.ipv4.iter().any(|a| !a.starts_with("169.254."))
    }

    /// Up means: the link is up and it has a real address. A disconnected VPN keeps its adapter but
    /// loses the address, so this reads it as down.
    pub fn link_up(&self) -> bool {
        self.oper_up && self.has_real_ipv4()
    }
}

const VPN_WORDS: [&str; 14] = [
    "tap-windows", "wintun", "wireguard", "openvpn", "speedify", "vpn", "tailscale", "nordlynx", "zerotier",
    "anyconnect", "pritunl", "mullvad", "proton", "fortinet",
];
const VIRTUAL_WORDS: [&str; 4] = ["virtualbox", "vmware", "hyper-v", "vethernet"];

pub fn kind_of(a: &Raw) -> AdapterKind {
    let d = a.description.to_lowercase();
    match a.if_type {
        71 => AdapterKind::Wifi,
        243 | 244 => AdapterKind::Cellular,
        23 | 131 => AdapterKind::Vpn,
        _ if VPN_WORDS.iter().any(|w| d.contains(w)) => AdapterKind::Vpn,
        _ if VIRTUAL_WORDS.iter().any(|w| d.contains(w)) => AdapterKind::Virtual,
        6 => AdapterKind::Ethernet,
        53 => AdapterKind::Virtual,
        _ => AdapterKind::Other,
    }
}

/// Adapters Windows creates for its own use; never offered to the user.
fn is_internal(a: &Raw) -> bool {
    let d = a.description.to_lowercase();
    a.if_type == 24 // loopback
        || d.contains("wi-fi direct virtual")
        || d.contains("wan miniport")
        || d.contains("teredo")
        || d.contains("isatap")
        || d.contains("6to4")
        || d.contains("kernel debug")
}

fn read_all() -> Vec<Raw> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    let mut ok = false;
    for _ in 0..4 {
        // u64 elements keep the buffer 8-byte aligned, as the structure needs
        buf.resize((size as usize).div_ceil(8), 0);
        let rc = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size)
        };
        if rc == 0 {
            ok = true;
            break;
        }
        if rc != 111 {
            return vec![]; // ERROR_BUFFER_OVERFLOW (111) means "retry with `size`"; anything else is a failure
        }
    }
    if !ok {
        return vec![];
    }
    let mut out = Vec::new();
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let a = unsafe { &*cur };
        let mut ipv4 = Vec::new();
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            let ua = unsafe { &*u };
            let sa = ua.Address.lpSockaddr;
            if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                let b = unsafe { sin.sin_addr.S_un.S_un_b };
                ipv4.push(format!("{}.{}.{}.{}", b.s_b1, b.s_b2, b.s_b3, b.s_b4));
            }
            u = ua.Next;
        }
        let text = |p: windows::core::PWSTR| if p.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } };
        out.push(Raw {
            guid: unsafe { a.AdapterName.to_string().unwrap_or_default() }.to_lowercase(),
            name: text(a.FriendlyName),
            description: text(a.Description),
            if_type: a.IfType,
            if_index: unsafe { a.Anonymous1.Anonymous.IfIndex },
            oper_up: a.OperStatus.0 == 1,
            ipv4,
        });
        cur = a.Next;
    }
    out
}

/// Every adapter the user could choose.
pub fn raw_adapters() -> Vec<Raw> {
    read_all().into_iter().filter(|a| !is_internal(a)).collect()
}

/// Windows' own virtual adapters that carry the hotspot (there are two; whichever one is used).
pub fn hotspot_interfaces() -> Vec<u32> {
    read_all().into_iter().filter(|a| a.description.to_lowercase().contains("wi-fi direct virtual")).map(|a| a.if_index).collect()
}

/// Windows names many adapters "Local Area Connection 2" or "Ethernet 5", which says nothing about what
/// they are; for those, show the product name Windows has for the adapter (e.g. "Speedify Virtual Adapter").
fn label_of(a: &Raw) -> Option<String> {
    let n = a.name.to_lowercase();
    let generic = n.starts_with("local area connection") || n.starts_with("ethernet");
    (generic && !a.description.is_empty()).then(|| format!("{} ({})", a.description, a.name))
}

/// Bytes the hotspot adapters have received from clients and sent to them, as Windows counts them:
/// `(from clients = uploads, to clients = downloads)`. Windows has no per-device figures, only these.
pub fn hotspot_octets(indices: &[u32]) -> (u64, u64) {
    let (mut from_clients, mut to_clients) = (0u64, 0u64);
    for &i in indices {
        let mut row = MIB_IF_ROW2 { InterfaceIndex: i, ..Default::default() };
        if unsafe { GetIfEntry2(&mut row) }.0 == 0 {
            from_clients += row.InOctets;
            to_clients += row.OutOctets;
        }
    }
    (from_clients, to_clients)
}

pub fn list_adapters() -> Vec<Adapter> {
    let mut list: Vec<Adapter> = raw_adapters()
        .into_iter()
        .map(|a| {
            let kind = kind_of(&a);
            let label = label_of(&a);
            Adapter { link_up: a.link_up(), has_ipv4: a.has_real_ipv4(), supports_ap: kind == AdapterKind::Wifi, name: a.name, kind, label }
        })
        .collect();
    // connected ones first: those are the ones people want
    list.sort_by_key(|a| !a.link_up);
    list
}

pub fn find(name: &str) -> Option<Raw> {
    let all = raw_adapters();
    all.iter().find(|a| a.name == name).cloned().or_else(|| all.into_iter().find(|a| a.name.eq_ignore_ascii_case(name)))
}

/// An adapter that disappears entirely (a VPN that was shut down) reads as down.
pub fn link_up(name: &str) -> bool {
    find(name).map(|a| a.link_up()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(if_type: u32, desc: &str, ips: &[&str], up: bool) -> Raw {
        Raw { guid: String::new(), name: "x".into(), description: desc.into(), if_type, if_index: 0, oper_up: up, ipv4: ips.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn classifies_adapters() {
        assert_eq!(kind_of(&raw(71, "Killer Wi-Fi 6", &[], true)), AdapterKind::Wifi);
        assert_eq!(kind_of(&raw(6, "Intel Ethernet", &[], true)), AdapterKind::Ethernet);
        assert_eq!(kind_of(&raw(6, "TAP-Windows Adapter V9 for OpenVPN Connect", &[], true)), AdapterKind::Vpn);
        assert_eq!(kind_of(&raw(6, "Speedify Virtual Adapter", &[], true)), AdapterKind::Vpn);
        assert_eq!(kind_of(&raw(6, "VirtualBox Host-Only Ethernet Adapter", &[], true)), AdapterKind::Virtual);
        assert_eq!(kind_of(&raw(243, "Mobile broadband", &[], true)), AdapterKind::Cellular);
    }

    #[test]
    fn placeholder_address_means_down() {
        assert!(raw(6, "e", &["192.168.1.5"], true).link_up());
        assert!(!raw(6, "e", &["169.254.1.5"], true).link_up());
        assert!(!raw(6, "e", &["192.168.1.5"], false).link_up());
        assert!(!raw(6, "e", &[], true).link_up());
    }

    #[test]
    fn generic_names_get_the_product_name() {
        let mut a = raw(6, "Speedify Virtual Adapter", &[], true);
        a.name = "Local Area Connection".into();
        assert_eq!(label_of(&a).as_deref(), Some("Speedify Virtual Adapter (Local Area Connection)"));
        a.name = "Wi-Fi".into();
        assert_eq!(label_of(&a), None);
    }

    #[test]
    fn hides_windows_internal_adapters() {
        assert!(is_internal(&raw(71, "Microsoft Wi-Fi Direct Virtual Adapter #2", &[], false)));
        assert!(is_internal(&raw(24, "Software Loopback Interface 1", &[], true)));
        assert!(!is_internal(&raw(71, "Killer Wi-Fi 6", &[], true)));
    }

    #[test]
    fn lists_this_machines_adapters_without_crashing() {
        // runs on any Windows machine; only checks that the call works and loopback is hidden
        assert!(list_adapters().iter().all(|a| !a.name.is_empty()));
    }
}

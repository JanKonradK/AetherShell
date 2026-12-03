//! Read-only Ethernet detail for the Control Center (adapter, IPv4, link speed) via
//! `GetAdaptersAddresses`. No `ms-settings:` exit.

use std::net::Ipv4Addr;

use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;

use crate::win;

/// The wired adapter in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EthernetInfo {
    /// Adapter friendly name (for example "Ethernet").
    pub adapter: Box<str>,
    pub ipv4: Option<Ipv4Addr>,
    /// Receive link speed in bits per second (0 = unknown).
    pub link_speed_bps: u64,
}

impl EthernetInfo {
    /// "1 Gbps", "2.5 Gbps", "100 Mbps"; `None` when unknown.
    pub fn speed_label(&self) -> Option<String> {
        speed_label(self.link_speed_bps)
    }
}

/// One candidate adapter (pure, for ranking).
#[derive(Debug, Clone)]
struct Candidate {
    info: EthernetInfo,
    has_gateway: bool,
}

/// Prefers an adapter with a default gateway, then one with an IPv4 address, then the fastest.
fn pick(mut c: Vec<Candidate>) -> Option<EthernetInfo> {
    c.sort_by(|a, b| {
        b.has_gateway
            .cmp(&a.has_gateway)
            .then(b.info.ipv4.is_some().cmp(&a.info.ipv4.is_some()))
            .then(b.info.link_speed_bps.cmp(&a.info.link_speed_bps))
    });
    c.into_iter().next().map(|c| c.info)
}

/// Human link speed. `u64::MAX` (unknown) and 0 read as `None`.
pub fn speed_label(bps: u64) -> Option<String> {
    if bps == 0 || bps == u64::MAX {
        return None;
    }
    let (value, unit) = if bps >= 1_000_000_000 { (bps as f64 / 1e9, "Gbps") } else { (bps as f64 / 1e6, "Mbps") };
    let rounded = (value * 10.0).round() / 10.0;
    Some(if rounded.fract() == 0.0 { format!("{} {unit}", rounded as u64) } else { format!("{rounded:.1} {unit}") })
}

/// The active physical Ethernet adapter (tunnels and VPN drivers excluded), if any.
pub fn details() -> Option<EthernetInfo> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut out = Vec::new();
    win::for_each_adapter(flags, |a| {
        if a.IfType != win::IF_TYPE_ETHERNET || a.OperStatus != IfOperStatusUp || a.PhysicalAddressLength == 0 {
            return;
        }
        // SAFETY: the strings are NUL-terminated inside the adapter record being visited.
        let (friendly, desc) = unsafe { (win::pwstr(a.FriendlyName), win::pwstr(a.Description)) };
        if win::is_tunnel_description(&desc) {
            return;
        }
        out.push(Candidate {
            info: EthernetInfo {
                adapter: friendly.into(),
                ipv4: win::ipv4_of(a).into_iter().find(|ip| !ip.is_link_local() && !ip.is_unspecified()),
                link_speed_bps: if a.ReceiveLinkSpeed == u64::MAX { 0 } else { a.ReceiveLinkSpeed },
            },
            has_gateway: !a.FirstGatewayAddress.is_null(),
        });
    });
    pick(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, ip: Option<[u8; 4]>, speed: u64, gw: bool) -> Candidate {
        Candidate {
            info: EthernetInfo { adapter: name.into(), ipv4: ip.map(Ipv4Addr::from), link_speed_bps: speed },
            has_gateway: gw,
        }
    }

    #[test]
    fn speed_labels() {
        assert_eq!(speed_label(1_000_000_000).as_deref(), Some("1 Gbps"));
        assert_eq!(speed_label(2_500_000_000).as_deref(), Some("2.5 Gbps"));
        assert_eq!(speed_label(100_000_000).as_deref(), Some("100 Mbps"));
        assert_eq!(speed_label(0), None);
        assert_eq!(speed_label(u64::MAX), None);
    }

    #[test]
    fn picks_gateway_then_ip_then_speed() {
        let v = vec![
            cand("Fast no gw", Some([10, 0, 0, 2]), 10_000_000_000, false),
            cand("Gateway", Some([192, 168, 1, 2]), 1_000_000_000, true),
            cand("No ip", None, 5_000_000_000, false),
        ];
        assert_eq!(&*pick(v).unwrap().adapter, "Gateway");
        let v = vec![cand("No ip", None, 5, false), cand("Ip", Some([10, 0, 0, 2]), 1, false)];
        assert_eq!(&*pick(v).unwrap().adapter, "Ip");
        assert!(pick(Vec::new()).is_none());
    }

    #[test]
    fn live_details_do_not_panic() {
        if let Some(d) = details() {
            assert!(!d.adapter.is_empty());
        }
    }
}

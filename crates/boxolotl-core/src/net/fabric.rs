//! A learning Ethernet switch with VLANs, guards, mirroring and rate limits.
//! It does no I/O, so every rule can be tested directly.

use crate::model::{Mirroring, PortPolicy};
use std::collections::{BTreeMap, HashMap};

pub type PortId = u32;
type Mac = [u8; 6];

const AGE_US: u64 = 300 * 1_000_000;
/// Keeps one VM from filling the address table for everybody else.
const MACS_PER_PORT: usize = 256;
const MACS_OUTSIDE: usize = 8192;

struct Port {
    mac: Mac,
    policy: PortPolicy,
    /// Leads out of the switch: to the physical network or to this computer.
    /// Frames of a VLAN carry their tag there, and only there.
    trunk: bool,
    tokens: f64,
    refilled_us: u64,
    learned: usize,
    stats: Stats,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub received: u64,
    pub sent: u64,
    pub dropped: u64,
}

#[derive(Default)]
pub struct Fabric {
    ports: BTreeMap<PortId, Port>,
    table: HashMap<(u16, Mac), (PortId, u64)>,
}

impl Fabric {
    pub fn attach(&mut self, id: PortId, mac: Mac, policy: PortPolicy, now_us: u64) {
        self.insert(id, mac, policy, false, now_us);
    }

    pub fn attach_trunk(&mut self, id: PortId) {
        let policy = PortPolicy { allow_mac_spoofing: true, ..PortPolicy::default() };
        self.insert(id, [0; 6], policy, true, 0);
    }

    /// New rules for a port that is in use.
    pub fn set_policy(&mut self, id: PortId, policy: PortPolicy, now_us: u64) {
        let Some(p) = self.ports.get_mut(&id) else { return };
        let moved = p.policy.vlan != policy.vlan;
        p.tokens = burst(&policy);
        p.refilled_us = now_us;
        p.policy = policy;
        if moved {
            p.learned = 0;
            self.table.retain(|_, (p, _)| *p != id);
        }
    }

    fn insert(&mut self, id: PortId, mac: Mac, policy: PortPolicy, trunk: bool, now_us: u64) {
        self.detach(id);
        let tokens = burst(&policy);
        self.ports.insert(
            id,
            Port { mac, policy, trunk, tokens, refilled_us: now_us, learned: 0, stats: Stats::default() },
        );
    }

    pub fn detach(&mut self, id: PortId) {
        self.ports.remove(&id);
        self.table.retain(|_, (p, _)| *p != id);
    }

    /// No machine is plugged in.
    pub fn is_unused(&self) -> bool {
        self.ports.values().all(|p| p.trunk)
    }

    pub fn is_trunk(&self, id: PortId) -> bool {
        self.ports.get(&id).is_some_and(|p| p.trunk)
    }

    pub fn stats(&self, id: PortId) -> Option<Stats> {
        self.ports.get(&id).map(|p| p.stats)
    }

    /// Takes one frame that arrived from `from` and fills `out` with the ports
    /// it must be delivered to. An empty `out` means the frame was dropped.
    /// Returns the frame's VLAN, see [`tagged`] and [`untagged`].
    pub fn forward(&mut self, from: PortId, frame: &[u8], now_us: u64, out: &mut Vec<PortId>) -> u16 {
        out.clear();
        // Some networks send everything back that is meant for all. Whoever believed
        // that would look for the machine outside from then on.
        let echo = self.is_trunk(from) && self.ports.values().any(|p| !p.trunk && frame.get(6..12) == Some(&p.mac));
        let Some(src) = self.ports.get_mut(&from) else { return 0 };
        src.stats.received += 1;
        if echo || !admit(src, frame, now_us) {
            src.stats.dropped += 1;
            return 0;
        }
        let vlan = if src.trunk { tag(frame).unwrap_or(0) } else { src.policy.vlan.unwrap_or(0) };
        let isolated = src.policy.protected;
        let mirrored = src.policy.mirroring == Mirroring::Source;
        let dst: Mac = frame[..6].try_into().unwrap();
        let sender: Mac = frame[6..12].try_into().unwrap();
        self.learn(vlan, sender, from, now_us);

        let known = (dst[0] & 1 == 0)
            .then(|| self.table.get(&(vlan, dst)))
            .flatten()
            .filter(|(_, seen)| now_us.saturating_sub(*seen) < AGE_US)
            .map(|(p, _)| *p);
        let reachable = |id: PortId, p: &Port| {
            id != from && (p.trunk || p.policy.vlan.unwrap_or(0) == vlan) && !(isolated && p.policy.protected)
        };
        match known {
            Some(p) => {
                if self.ports.get(&p).is_some_and(|port| reachable(p, port)) {
                    out.push(p);
                }
            }
            None => out.extend(self.ports.iter().filter(|(id, p)| reachable(**id, p)).map(|(id, _)| *id)),
        }

        let watched = mirrored
            || out.iter().any(|p| self.ports[p].policy.mirroring == Mirroring::Source);
        if watched {
            for (id, p) in &self.ports {
                let sniffer = p.policy.mirroring == Mirroring::Destination;
                if sniffer && *id != from && p.policy.vlan.unwrap_or(0) == vlan && !out.contains(id) {
                    out.push(*id);
                }
            }
        }
        for p in out.iter() {
            if let Some(p) = self.ports.get_mut(p) {
                p.stats.sent += 1;
            }
        }
        vlan
    }

    fn learn(&mut self, vlan: u16, mac: Mac, port: PortId, now_us: u64) {
        if mac[0] & 1 != 0 {
            return;
        }
        if let Some(e) = self.table.get_mut(&(vlan, mac)) {
            if e.0 != port {
                let old = std::mem::replace(&mut e.0, port);
                if let Some(p) = self.ports.get_mut(&old) {
                    p.learned = p.learned.saturating_sub(1);
                }
                if let Some(p) = self.ports.get_mut(&port) {
                    p.learned += 1;
                }
            }
            e.1 = now_us;
            return;
        }
        let room = if self.is_trunk(port) { MACS_OUTSIDE } else { MACS_PER_PORT };
        if self.ports.get(&port).is_some_and(|p| p.learned >= room) {
            self.table.retain(|_, (p, seen)| *p != port || now_us.saturating_sub(*seen) < AGE_US);
            let left = self.table.values().filter(|(p, _)| *p == port).count();
            self.ports.get_mut(&port).unwrap().learned = left;
            if left >= room {
                return;
            }
        }
        self.table.insert((vlan, mac), (port, now_us));
        self.ports.get_mut(&port).unwrap().learned += 1;
    }
}

/// The VLAN a frame says it belongs to.
fn tag(frame: &[u8]) -> Option<u16> {
    match frame.get(12..16)? {
        [0x81, 0x00, a, b] => Some(u16::from_be_bytes([*a, *b]) & 0x0fff),
        _ => None,
    }
}

/// The frame as it goes out to the physical network.
pub fn tagged(frame: &[u8], vlan: u16) -> Vec<u8> {
    [&frame[..12], &[0x81, 0x00], &vlan.to_be_bytes(), &frame[12..]].concat()
}

/// The frame as a machine in the VLAN sees it. `None`: it had no tag.
pub fn untagged(frame: &[u8]) -> Option<Vec<u8>> {
    tag(frame)?;
    let mut f = [&frame[..12], &frame[16..]].concat();
    // Taking the tag out can leave less than the smallest valid frame.
    f.resize(f.len().max(60), 0);
    Some(f)
}

/// Up to 100 ms of traffic may pass at once, and always a few full frames.
fn burst(p: &PortPolicy) -> f64 {
    p.max_mbps.map_or(0.0, |m| (f64::from(m) * 125_000.0 * 0.1).max(65_536.0 * 2.0))
}

fn admit(p: &mut Port, frame: &[u8], now_us: u64) -> bool {
    if frame.len() < 14 {
        return false;
    }
    if !p.policy.allow_mac_spoofing && frame[6..12] != p.mac {
        return false;
    }
    let tagged = matches!(frame[12..14], [0x81, 0x00] | [0x88, 0xa8]);
    if tagged && p.policy.vlan.is_some() {
        // An adapter that was put in a VLAN must not pick another one itself.
        return false;
    }
    if p.policy.dhcp_guard || p.policy.router_guard {
        let kind = classify(frame);
        if (p.policy.dhcp_guard && kind == Kind::DhcpServer)
            || (p.policy.router_guard && kind == Kind::RouterAdvert)
        {
            return false;
        }
    }
    if let Some(m) = p.policy.max_mbps {
        let rate = f64::from(m) * 125_000.0 / 1e6;
        let elapsed = now_us.saturating_sub(p.refilled_us) as f64;
        p.tokens = (p.tokens + elapsed * rate).min(burst(&p.policy));
        p.refilled_us = now_us;
        if p.tokens < frame.len() as f64 {
            return false;
        }
        p.tokens -= frame.len() as f64;
    }
    true
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Other,
    /// Asks for an address.
    DhcpClient,
    DhcpServer,
    RouterAdvert,
}

/// Recognises what only a DHCP server or a router would send, and who asks them.
pub(super) fn classify(frame: &[u8]) -> Kind {
    let mut at = 12;
    let u16_at = |o: usize| frame.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let mut ethertype = u16_at(at);
    while matches!(ethertype, Some(0x8100 | 0x88a8)) {
        at += 4;
        ethertype = u16_at(at);
    }
    let ip = at + 2;
    match ethertype {
        Some(0x0800) => {
            let (Some(&v), Some(&proto), Some(frag)) = (frame.get(ip), frame.get(ip + 9), u16_at(ip + 6))
            else {
                return Kind::Other;
            };
            if frag & 0x1fff != 0 {
                return Kind::Other;
            }
            let l4 = ip + usize::from(v & 0x0f) * 4;
            match proto {
                17 if u16_at(l4) == Some(67) => Kind::DhcpServer,
                17 if u16_at(l4 + 2) == Some(67) => Kind::DhcpClient,
                1 if matches!(frame.get(l4), Some(5 | 9)) => Kind::RouterAdvert,
                _ => Kind::Other,
            }
        }
        Some(0x86dd) => {
            let Some(&first) = frame.get(ip + 6) else { return Kind::Other };
            let (mut next, mut l4) = (first, ip + 40);
            // Walk past extension headers, which could be used to hide.
            for _ in 0..8 {
                match next {
                    0 | 43 | 60 => {
                        let (Some(&n), Some(&len)) = (frame.get(l4), frame.get(l4 + 1)) else {
                            return Kind::Other;
                        };
                        next = n;
                        l4 += (usize::from(len) + 1) * 8;
                    }
                    44 => {
                        let (Some(&n), Some(frag)) = (frame.get(l4), u16_at(l4 + 2)) else {
                            return Kind::Other;
                        };
                        if frag & 0xfff8 != 0 {
                            return Kind::Other;
                        }
                        next = n;
                        l4 += 8;
                    }
                    17 if u16_at(l4) == Some(547) => return Kind::DhcpServer,
                    58 if matches!(frame.get(l4), Some(134 | 137)) => return Kind::RouterAdvert,
                    _ => return Kind::Other,
                }
            }
            Kind::Other
        }
        _ => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Mac = [2, 0, 0, 0, 0, 1];
    const B: Mac = [2, 0, 0, 0, 0, 2];
    const C: Mac = [2, 0, 0, 0, 0, 3];
    const ALL: Mac = [0xff; 6];

    fn frame(dst: Mac, src: Mac, rest: &[u8]) -> Vec<u8> {
        let mut f = [dst, src].concat();
        f.extend(rest);
        f.resize(f.len().max(60), 0);
        f
    }
    fn plain(dst: Mac, src: Mac) -> Vec<u8> {
        frame(dst, src, &[0x08, 0x06])
    }
    fn three(f: impl Fn(PortId) -> PortPolicy) -> Fabric {
        let mut s = Fabric::default();
        for (i, m) in [(1, A), (2, B), (3, C)] {
            s.attach(i, m, f(i), 0);
        }
        s
    }
    fn go(s: &mut Fabric, from: PortId, f: &[u8]) -> Vec<PortId> {
        let mut out = Vec::new();
        s.forward(from, f, 1, &mut out);
        out
    }

    #[test]
    fn floods_then_learns() {
        let mut s = three(|_| PortPolicy::default());
        assert_eq!(go(&mut s, 1, &plain(B, A)), [2, 3]);
        assert_eq!(go(&mut s, 2, &plain(A, B)), [1]);
        assert_eq!(go(&mut s, 1, &plain(B, A)), [2]);
        assert_eq!(go(&mut s, 1, &plain(ALL, A)), [2, 3]);
        s.detach(2);
        assert_eq!(go(&mut s, 1, &plain(B, A)), [3]);
    }

    #[test]
    fn vlans_are_separate() {
        let mut s = three(|i| PortPolicy { vlan: (i < 3).then_some(10), ..Default::default() });
        assert_eq!(go(&mut s, 1, &plain(ALL, A)), [2]);
        assert!(go(&mut s, 3, &plain(ALL, C)).is_empty());
        // A guest cannot tag its way into another VLAN.
        assert!(go(&mut s, 1, &frame(ALL, A, &[0x81, 0, 0, 20, 8, 6])).is_empty());
    }

    #[test]
    fn vlans_reach_the_outside_with_their_tag() {
        let mut s = three(|i| PortPolicy { vlan: (i < 3).then_some(10), ..Default::default() });
        s.attach_trunk(0);
        assert!(!s.is_unused());
        let mut out = Vec::new();
        let f = plain(ALL, A);
        assert_eq!(s.forward(1, &f, 1, &mut out), 10);
        assert_eq!(out, [0, 2]);
        let t = tagged(&f, 10);
        assert_eq!(t[12..18], [0x81, 0, 0, 10, 8, 6]);
        assert_eq!(untagged(&t).unwrap(), f);
        assert_eq!(untagged(&f), None);
        // From outside, each VLAN only sees its own frames.
        let router = [2, 0, 0, 0, 0, 9];
        assert_eq!(s.forward(0, &tagged(&plain(ALL, router), 10), 2, &mut out), 10);
        assert_eq!(out, [1, 2]);
        assert_eq!(s.forward(0, &plain(ALL, router), 3, &mut out), 0);
        assert_eq!(out, [3]);
        // The answer goes straight out.
        assert_eq!(go(&mut s, 1, &plain(router, A)), [0]);
        (1..=3).for_each(|i| s.detach(i));
        assert!(s.is_unused());
    }

    #[test]
    fn rules_change_while_plugged_in() {
        let mut s = three(|_| PortPolicy::default());
        assert_eq!(go(&mut s, 2, &plain(ALL, B)), [1, 3]);
        s.set_policy(2, PortPolicy { vlan: Some(5), ..Default::default() }, 1);
        assert!(go(&mut s, 1, &plain(B, A)) == [3]);
        s.set_policy(2, PortPolicy::default(), 1);
        assert_eq!(go(&mut s, 1, &plain(ALL, A)), [2, 3]);
    }

    #[test]
    fn spoofed_senders_are_dropped() {
        let mut s = three(|i| PortPolicy { allow_mac_spoofing: i == 2, ..Default::default() });
        assert!(go(&mut s, 1, &plain(ALL, C)).is_empty());
        assert_eq!(go(&mut s, 2, &plain(ALL, C)), [1, 3]);
        assert_eq!(s.stats(1).unwrap().dropped, 1);
    }

    #[test]
    fn guards_stop_rogue_servers() {
        let mut ip4 = vec![0x08, 0x00, 0x45, 0, 0, 40, 0, 0, 0, 0, 64, 17, 0, 0];
        ip4.extend([10, 0, 0, 1, 255, 255, 255, 255, 0, 67, 0, 68]);
        // A router advertisement hidden behind a hop-by-hop header.
        let mut ra = vec![0x86, 0xdd, 0x60, 0, 0, 0, 0, 16, 0, 255];
        ra.extend([0; 32]);
        ra.extend([58, 0, 0, 0, 0, 0, 0, 0, 134, 0]);
        let mut s = three(|i| PortPolicy {
            dhcp_guard: i == 1,
            router_guard: i == 1,
            ..Default::default()
        });
        for f in [&ip4, &ra] {
            assert!(go(&mut s, 1, &frame(ALL, A, f)).is_empty());
            assert_eq!(go(&mut s, 2, &frame(ALL, B, f)), [1, 3]);
        }
        // A DHCP *client* is still fine.
        let n = ip4.len();
        ip4[n - 4..].copy_from_slice(&[0, 68, 0, 67]);
        assert_eq!(go(&mut s, 1, &frame(ALL, A, &ip4)), [2, 3]);
    }

    #[test]
    fn protected_adapters_only_see_unprotected_ones() {
        let mut s = three(|i| PortPolicy { protected: i != 3, ..Default::default() });
        assert_eq!(go(&mut s, 1, &plain(ALL, A)), [3]);
        assert_eq!(go(&mut s, 3, &plain(ALL, C)), [1, 2]);
        go(&mut s, 2, &plain(ALL, B));
        assert!(go(&mut s, 1, &plain(B, A)).is_empty());
    }

    #[test]
    fn mirroring_copies_both_directions() {
        let mut s = three(|i| PortPolicy {
            mirroring: match i {
                1 => Mirroring::Source,
                3 => Mirroring::Destination,
                _ => Mirroring::None,
            },
            ..Default::default()
        });
        go(&mut s, 1, &plain(ALL, A));
        go(&mut s, 2, &plain(ALL, B));
        assert_eq!(go(&mut s, 1, &plain(B, A)), [2, 3]);
        assert_eq!(go(&mut s, 2, &plain(A, B)), [1, 3]);
    }

    #[test]
    fn bandwidth_is_limited() {
        let mut s = three(|i| PortPolicy { max_mbps: (i == 1).then_some(8), ..Default::default() });
        let f = frame(ALL, A, &vec![0u8; 1486]);
        let mut out = Vec::new();
        let mut passed = 0u64;
        // Offer 100 Mbps for two seconds.
        for i in 0..16_666u64 {
            s.forward(1, &f, i * 120, &mut out);
            if !out.is_empty() {
                passed += f.len() as u64;
            }
        }
        let mbps = passed as f64 * 8.0 / 2.0 / 1e6;
        assert!((7.5..9.0).contains(&mbps), "{mbps}");
    }

    #[test]
    fn a_network_that_sends_everything_back_does_not_steal_a_machine() {
        let mut s = three(|_| PortPolicy::default());
        s.attach_trunk(0);
        assert_eq!(go(&mut s, 1, &plain(ALL, A)), [0, 2, 3]);
        assert!(go(&mut s, 0, &plain(ALL, A)).is_empty());
        let outside = [2, 0, 0, 0, 0, 9];
        assert_eq!(go(&mut s, 0, &plain(A, outside)), [1]);
        assert_eq!(go(&mut s, 1, &plain(outside, A)), [0]);
    }

    #[test]
    fn one_port_cannot_fill_the_table() {
        let mut s = three(|_| PortPolicy { allow_mac_spoofing: true, ..Default::default() });
        for i in 0..5000u32 {
            let b = i.to_be_bytes();
            go(&mut s, 1, &plain(ALL, [2, 1, b[0], b[1], b[2], b[3]]));
        }
        assert!(s.table.len() <= MACS_PER_PORT);
        go(&mut s, 2, &plain(ALL, B));
        assert_eq!(go(&mut s, 3, &plain(B, C)), [2]);
    }
}

//! Finds the address of a machine behind Apple's NAT from this Mac's side, for
//! machines without a guest agent.

use crate::model::parse_mac;
use std::net::Ipv4Addr;

/// What macOS's DHCP server gave away. Everybody may read it.
pub const LEASES: &str = "/var/db/dhcpd_leases";

/// macOS writes `2:0:a` for `02:00:0a`.
fn bytes(s: &str) -> Option<Vec<u8>> {
    s.trim().split(':').map(|p| u8::from_str_radix(p, 16).ok()).collect()
}

struct Lease {
    ip: Ipv4Addr,
    owner: Vec<u8>,
    /// Seconds since 1970, when it ends.
    until: u64,
}

fn leases(text: &str) -> Vec<Lease> {
    text.split('{')
        .filter_map(|entry| {
            let entry = entry.split('}').next()?;
            let get = |key: &str| entry.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='));
            Some(Lease {
                ip: get("ip_address")?.trim().parse().ok()?,
                // "1," is Ethernet. "ff," is a name that the guest made up. Two
                // of the three kinds of such names end with the MAC address.
                owner: bytes(get("hw_address")?.split_once(',')?.1)?,
                until: get("lease").and_then(|l| u64::from_str_radix(l.trim().trim_start_matches("0x"), 16).ok()).unwrap_or(0),
            })
        })
        .collect()
}

/// The addresses that this adapter got, the newest first.
pub fn from_leases(text: &str, mac: &str) -> Vec<Ipv4Addr> {
    let Ok(mac) = parse_mac(mac) else { return Vec::new() };
    let mut all = leases(text);
    all.sort_by_key(|l| std::cmp::Reverse(l.until));
    let mut seen = Vec::new();
    let mut mine = Vec::new();
    for l in all {
        // Someone else may have it by now.
        if !seen.contains(&l.ip) {
            seen.push(l.ip);
            if l.owner.ends_with(&mac) {
                mine.push(l.ip);
            }
        }
    }
    mine
}

/// The same from the neighbours that this Mac knows, as `arp -an` prints them.
pub fn from_neighbours(text: &str, mac: &str) -> Vec<Ipv4Addr> {
    let Ok(mac) = parse_mac(mac) else { return Vec::new() };
    text.lines()
        .filter_map(|l| {
            let (ip, rest) = l.split_once('(')?.1.split_once(") at ")?;
            (bytes(rest.split(' ').next()?)? == mac).then(|| ip.parse().ok())?
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "02:00:0a:0b:00:01";

    #[test]
    fn the_newest_lease_of_an_adapter_counts() {
        let text = "{\n\tname=old\n\tip_address=192.168.64.3\n\thw_address=1,2:0:a:b:0:1\n\tidentifier=1,2:0:a:b:0:1\n\tlease=0x100\n}\n\
                    {\n\tname=web\n\tip_address=192.168.64.9\n\thw_address=1,2:0:a:b:0:1\n\tidentifier=1,2:0:a:b:0:1\n\tlease=0x300\n}\n\
                    {\n\tname=other\n\tip_address=192.168.64.4\n\thw_address=1,2:0:a:b:0:2\n\tlease=0x400\n}\n";
        let ip = |last| Ipv4Addr::new(192, 168, 64, last);
        assert_eq!(from_leases(text, MAC), [ip(9), ip(3)]);
        assert_eq!(from_leases(text, "02-00-0A-0B-00-02"), [ip(4)]);
        assert!(from_leases(text, "02:00:0a:0b:00:03").is_empty());
        // The address was given to another machine later.
        let later = format!("{text}{{\n\tip_address=192.168.64.9\n\thw_address=1,2:0:a:b:0:7\n\tlease=0x500\n}}\n");
        assert_eq!(from_leases(&later, MAC), [ip(3)]);
    }

    #[test]
    fn a_guest_may_call_itself_something_else() {
        let entry = |hw: &str| format!("{{\n\tname=u\n\tip_address=192.168.64.5\n\thw_address={hw}\n\tlease=0x1\n}}\n");
        let found = |hw: &str| !from_leases(&entry(hw), MAC).is_empty();
        assert!(found("ff,a:b:0:1:0:3:0:1:2:0:a:b:0:1"), "the kind that is made of the MAC address");
        assert!(!found("ff,f1:f5:dd:7f:0:2:0:0:ab:11:cb:fb:30:b0:97:b6:3a:67"), "the kind that says nothing");
        for broken in ["", "1", "1,", "1,zz", "x,2:0:a:b:0"] {
            assert!(!found(broken), "{broken}");
        }
        assert!(from_leases("{{{ip_address=\n}", MAC).is_empty());
    }

    #[test]
    fn neighbours_are_found_too() {
        let text = "? (192.168.1.1) at 0:11:22:33:44:55 on en0 ifscope [ethernet]\n\
                    ? (192.168.64.7) at 2:0:a:b:0:1 on bridge100 ifscope [bridge]\n\
                    ? (192.168.64.8) at (incomplete) on bridge100 ifscope [bridge]\n";
        assert_eq!(from_neighbours(text, MAC), [Ipv4Addr::new(192, 168, 64, 7)]);
        assert!(from_neighbours("", MAC).is_empty());
    }
}

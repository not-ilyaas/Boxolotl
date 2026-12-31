//! What this computer is and what it can run.

use crate::Result;
use crate::model::GuestOs;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Interface {
    pub id: String,
    pub label: String,
    /// This Mac has an address there at the moment.
    #[serde(default)]
    pub in_use: bool,
}

/// One address of a network connection.
#[cfg_attr(not(unix), allow(dead_code))]
struct Link {
    name: String,
    ip: IpAddr,
    /// It leads to a network with several devices, and not into a tunnel.
    shared: bool,
}

/// Those that are plugged in, and that reach further than the next cable.
#[cfg(unix)]
fn links() -> Vec<Link> {
    let mut all = Vec::new();
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: on success, the list is valid until it is freed at the end. Its
    // names and addresses are read as what the system says they are.
    unsafe {
        if libc::getifaddrs(&raw mut first) != 0 {
            return all;
        }
        let mut next = first;
        while let Some(i) = next.as_ref() {
            next = i.ifa_next;
            let has = |flag| i.ifa_flags as libc::c_int & flag != 0;
            let Some(family) = i.ifa_addr.as_ref().map(|a| libc::c_int::from(a.sa_family)) else { continue };
            let ip: IpAddr = match family {
                libc::AF_INET => {
                    let a = (*i.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                    Ipv4Addr::from(u32::from_be(a)).into()
                }
                libc::AF_INET6 => {
                    let a = (*i.ifa_addr.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr;
                    std::net::Ipv6Addr::from(a).into()
                }
                _ => continue,
            };
            let near = match ip {
                IpAddr::V4(a) => a.is_link_local(),
                IpAddr::V6(a) => a.is_unicast_link_local(),
            };
            if has(libc::IFF_RUNNING) && !near {
                let name = std::ffi::CStr::from_ptr(i.ifa_name).to_string_lossy().into_owned();
                all.push(Link { name, ip, shared: has(libc::IFF_BROADCAST) && !has(libc::IFF_LOOPBACK) });
            }
        }
        libc::freeifaddrs(first);
    }
    all
}
#[cfg(not(unix))]
fn links() -> Vec<Link> {
    Vec::new()
}

/// The connections that have an address.
pub fn connected() -> Vec<String> {
    let mut all: Vec<String> = links().into_iter().map(|l| l.name).collect();
    let mut seen = std::collections::HashSet::new();
    all.retain(|n| seen.insert(n.clone()));
    all
}

/// Where other devices in the network find this Mac.
pub fn address() -> Option<Ipv4Addr> {
    // Only looks up the way to the internet. Nothing is sent, and this address,
    // which is meant for documentation, belongs to nobody.
    let main = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|u| u.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).and_then(|()| u.local_addr()))
        .map(|a| a.ip())
        .ok();
    choose(links(), main)
}

/// A VPN's address leads nowhere for them, and neither do those of the bridges
/// that macOS makes for machines.
fn choose(links: Vec<Link>, main: Option<IpAddr>) -> Option<Ipv4Addr> {
    let v4 = |l: &Link| match l.ip {
        IpAddr::V4(ip) if l.shared && !l.name.starts_with("bridge") => Some(ip),
        _ => None,
    };
    links.iter().find(|l| Some(l.ip) == main).and_then(v4).or_else(|| links.iter().find_map(v4))
}

/// Facts only the worker can find out, because it links Apple's framework.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    /// Real machines cannot run here; workers simulate them instead.
    pub preview: bool,
    pub apple: bool,
    pub apple_reason: Option<String>,
    pub macos_guests: bool,
    pub save_state: bool,
    pub nested: bool,
    /// "installed", "available" or "unsupported".
    pub rosetta: String,
    /// External and internal switches need macOS 26, or a build with Apple's
    /// networking entitlement for the external ones.
    pub external_switch: bool,
    pub internal_switch: bool,
    pub interfaces: Vec<Interface>,
    pub max_processors: u32,
    pub max_memory_mib: u64,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            preview: false,
            apple: false,
            apple_reason: None,
            macos_guests: false,
            save_state: false,
            nested: false,
            rosetta: "unsupported".into(),
            external_switch: false,
            internal_switch: false,
            interfaces: Vec::new(),
            max_processors: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            max_memory_mib: 0,
        }
    }
}

impl Probe {
    pub fn run(worker: &Path) -> Self {
        let mut c = Command::new(worker);
        c.arg("probe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let failed = |why: String| Self { apple_reason: Some(why), ..Self::default() };
        match c.output() {
            Ok(o) => serde_json::from_slice(&o.stdout)
                .unwrap_or_else(|_| failed("The machine worker did not start correctly.".into())),
            Err(e) => failed(format!("The machine worker is missing: {e}")),
        }
    }
}

/// Memory that always stays with macOS.
pub const RESERVE_MIB: u64 = 4096;

/// What a new machine gets when nobody says otherwise: its share of this Mac.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Share {
    pub processors: u32,
    pub memory_mib: u64,
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Shares {
    pub linux: Share,
    /// A ready-made Linux that installs a desktop.
    pub desktop: Share,
    pub mac_os: Share,
    pub windows: Share,
    pub other: Share,
}
impl Shares {
    /// Zero as a maximum means that there is none.
    pub fn of(processors: u32, memory_mib: u64, max_processors: u32, max_memory_mib: u64) -> Self {
        let most = |max: u64| if max == 0 { u64::MAX } else { max };
        let gib = memory_mib / 1024;
        let share = |cores: u32, memory: u64| Share {
            processors: cores.min(processors).min(most(max_processors.into()).try_into().unwrap_or(u32::MAX)).max(1),
            memory_mib: (memory.min(gib.saturating_sub(RESERVE_MIB / 1024)).max(1) * 1024).min(most(max_memory_mib)),
        };
        let half = (processors / 2).clamp(2, 8);
        // Linux is content with a quarter, unless it has a desktop. The others
        // want half to run well.
        let large = share(half, (gib / 2).clamp(4, 8));
        Self {
            linux: share(half, (gib / 4).clamp(2, 8)),
            desktop: large,
            mac_os: large,
            windows: large,
            other: share((processors / 4).clamp(1, 4), (gib / 8).clamp(1, 4)),
        }
    }
    pub fn get(&self, guest: GuestOs) -> Share {
        match guest {
            GuestOs::Linux => self.linux,
            GuestOs::MacOs => self.mac_os,
            GuestOs::Windows => self.windows,
            GuestOs::Other => self.other,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HostInfo {
    pub name: String,
    /// Where other devices in the network find this Mac.
    pub address: Option<Ipv4Addr>,
    pub system: String,
    pub arch: &'static str,
    pub processors: u32,
    pub cpu: f32,
    pub memory_total_mib: u64,
    pub memory_used_mib: u64,
    /// Memory that machines should leave to macOS.
    pub memory_reserve_mib: u64,
    /// What new machines get unless told otherwise.
    pub shares: Shares,
    pub qemu: Option<String>,
    /// Is swtpm there?
    pub tpm: bool,
    /// Does QEMU have a TPM that works for ARM machines?
    pub arm_tpm: bool,
    #[serde(flatten)]
    pub probe: Probe,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_devices_are_sent_to_the_right_address() {
        let link = |name: &str, ip: &str, shared| Link { name: name.into(), ip: ip.parse().unwrap(), shared };
        let all = || {
            vec![
                link("lo0", "127.0.0.1", false),
                link("bridge100", "192.168.64.1", true),
                link("en0", "2001:db8::5", true),
                link("en0", "10.0.0.5", true),
                link("en5", "10.0.1.5", true),
                link("utun3", "10.9.9.9", false),
            ]
        };
        let to = |main: &str| choose(all(), main.parse().ok()).map(|ip| ip.to_string());
        assert_eq!(to("10.0.1.5").as_deref(), Some("10.0.1.5"));
        for elsewhere in ["10.9.9.9", "192.168.64.1", "-"] {
            assert_eq!(to(elsewhere).as_deref(), Some("10.0.0.5"), "{elsewhere}");
        }
        assert_eq!(choose(vec![link("lo0", "127.0.0.1", false)], None), None);
    }

    #[test]
    fn new_machines_get_a_share_of_the_mac() {
        let all = |cores, gib: u64| {
            let s = Shares::of(cores, gib * 1024, 0, 0);
            [s.linux, s.windows, s.other].map(|x| (x.processors, x.memory_mib / 1024))
        };
        assert_eq!(all(8, 8), [(4, 2), (4, 4), (2, 1)]);
        assert_eq!(all(10, 16), [(5, 4), (5, 8), (2, 2)]);
        assert_eq!(all(10, 32), [(5, 8), (5, 8), (2, 4)]);
        assert_eq!(all(1, 4), [(1, 1), (1, 1), (1, 1)]);
        assert_eq!(Shares::of(10, 16384, 0, 0).desktop, Share { processors: 5, memory_mib: 8192 });
        for gib in 5..128 {
            assert!(all(8, gib).iter().all(|x| x.1 + 4 <= gib), "{gib} GB");
        }
        let limited = Shares::of(10, 16384, 4, 3072);
        assert_eq!(limited.windows, Share { processors: 4, memory_mib: 3072 });
    }
}

/// Starts Boxolotl's automatic VMs at login through a LaunchAgent.
#[cfg(target_os = "macos")]
pub mod login {
    use super::*;
    use crate::Error;
    use std::path::PathBuf;

    const LABEL: &str = "app.boxolotl.autostart";

    fn plist() -> Result<PathBuf> {
        let home = std::env::home_dir().ok_or_else(|| Error::new("no_home", "Could not find your home folder."))?;
        Ok(home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
    }

    pub fn enabled() -> bool {
        plist().is_ok_and(|p| p.is_file())
    }

    pub fn set(on: bool, tool: &Path) -> Result<()> {
        let p = plist()?;
        if !on {
            return match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        let tool = tool
            .to_str()
            .ok_or_else(|| Error::invalid("The path of the boxolotl tool is not valid text."))?
            .replace('&', "&amp;")
            .replace('<', "&lt;");
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(
            &p,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>Label</key><string>{LABEL}</string>\n\
                 <key>ProgramArguments</key><array><string>{tool}</string><string>autostart</string></array>\n\
                 <key>RunAtLoad</key><true/>\n\
                 <key>AbandonProcessGroup</key><true/>\n\
                 </dict></plist>\n"
            ),
        )?;
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
pub mod login {
    use super::*;
    pub fn enabled() -> bool {
        false
    }
    pub fn set(_: bool, _: &Path) -> Result<()> {
        Err(crate::Error::unsupported("Starting VMs at login works on macOS only."))
    }
}

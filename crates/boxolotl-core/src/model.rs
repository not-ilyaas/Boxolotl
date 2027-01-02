//! The persisted description of virtual machines, switches and host settings.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuestOs {
    Linux,
    MacOs,
    Windows,
    Other,
}

/// Which virtualization stack runs the VM.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    /// Apple's Virtualization framework: fastest, for Linux and macOS guests.
    Apple,
    /// QEMU: for Windows guests, a TPM, and guests of another CPU type.
    Qemu,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuestArch {
    Arm64,
    X86_64,
}

impl GuestArch {
    pub const fn host() -> Self {
        if cfg!(target_arch = "aarch64") { Self::Arm64 } else { Self::X86_64 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Boot {
    /// UEFI firmware. The first bootable drive in `drives` order wins.
    Efi,
    /// A PC BIOS, for systems from before UEFI (Hyper-V's generation 1).
    /// QEMU engine only.
    Bios,
    /// Boot a Linux kernel directly, without firmware.
    Linux { kernel: PathBuf, initrd: Option<PathBuf>, command_line: String },
    /// Apple's boot loader for macOS guests (Apple silicon only).
    MacOs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Processor {
    pub count: u32,
    /// Let the guest run its own virtual machines.
    pub nested: bool,
    /// 1-10000, normally 100. macOS lets a machine step back, but not push
    /// ahead, so only weights below 100 make a difference.
    pub weight: u32,
}
impl Processor {
    /// The weight in the terms of Unix, where every step is about a quarter.
    pub fn niceness(&self) -> i32 {
        ((100.0 / f64::from(self.weight.max(1))).ln() / 1.25f64.ln()).round().clamp(0.0, 19.0) as i32
    }
}
impl Default for Processor {
    fn default() -> Self {
        Self { count: 2, nested: false, weight: 100 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Memory {
    pub startup_mib: u64,
    /// Give memory back to the Mac when it is short, and take it again later.
    pub dynamic: bool,
    pub minimum_mib: u64,
    pub maximum_mib: u64,
    /// 0-100. VMs with a higher weight keep their memory longer.
    pub weight: u8,
}
impl Default for Memory {
    fn default() -> Self {
        Self { startup_mib: 4096, dynamic: false, minimum_mib: 1024, maximum_mib: 8192, weight: 50 }
    }
}
impl Memory {
    /// The amount of memory the guest is configured to see.
    pub fn ceiling_mib(&self) -> u64 {
        if self.dynamic { self.maximum_mib.max(self.startup_mib) } else { self.startup_mib }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Hard,
    Dvd,
    /// Only machines with a BIOS have one.
    Floppy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Bus {
    Virtio,
    Nvme,
    Usb,
    /// IDE with a BIOS, SATA with UEFI. For systems without other drivers.
    /// Intel guests in QEMU only.
    Ide,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Durability {
    /// Flush to the physical disk when the guest asks. Safe on power loss with
    /// Apple's engine. QEMU cannot do it on a Mac, so there it is like `Fsync`.
    #[default]
    Full,
    /// Flush to the drive cache only. Faster, may lose recent writes on power loss.
    Fsync,
    /// Never flush. For scratch disks only.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Drive {
    pub id: Uuid,
    pub kind: DriveKind,
    pub bus: Bus,
    /// Relative paths are inside the VM's own folder. `None` is an empty DVD or
    /// floppy drive.
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub durability: Durability,
    /// Operations per second at most. Like Hyper-V, every started 8 KB counts
    /// as one. QEMU engine only.
    #[serde(default)]
    pub max_iops: Option<u32>,
}

impl Drive {
    pub fn new(kind: DriveKind, bus: Bus, path: Option<PathBuf>) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
            bus,
            path,
            read_only: kind == DriveKind::Dvd,
            durability: Durability::Full,
            max_iops: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mirroring {
    #[default]
    None,
    Source,
    Destination,
}

/// Per-adapter rules. Boxolotl's own switch enforces them, so they work on
/// every kind of switch except NAT.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct PortPolicy {
    pub vlan: Option<u16>,
    pub max_mbps: Option<u32>,
    pub allow_mac_spoofing: bool,
    pub dhcp_guard: bool,
    pub router_guard: bool,
    /// Protected adapters cannot talk to other protected adapters.
    pub protected: bool,
    pub mirroring: Mirroring,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[default]
    Tcp,
    Udp,
}
impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

/// A port of this Mac that leads to one of the machine's.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Forward {
    #[serde(default)]
    pub protocol: Protocol,
    pub mac_port: u16,
    pub port: u16,
    /// Only programs on this Mac can use it, but no other device.
    #[serde(default)]
    pub local_only: bool,
}
impl Forward {
    /// Only one of them can be open at a time.
    pub fn collides(&self, other: &Self) -> bool {
        (self.protocol, self.mac_port) == (other.protocol, other.mac_port)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Nic {
    pub id: Uuid,
    pub name: String,
    /// `None` means the cable is unplugged.
    pub switch: Option<Uuid>,
    pub mac: String,
    /// An Intel network card that old systems have a driver for. QEMU only.
    #[serde(default)]
    pub legacy: bool,
    #[serde(default)]
    pub policy: PortPolicy,
    /// On a NAT switch. Everywhere else, others reach the machine directly.
    #[serde(default)]
    pub forwards: Vec<Forward>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SerialPort {
    /// Append everything the guest prints to a file.
    File { path: PathBuf },
    /// A Unix socket another program can connect to (Hyper-V's named pipe).
    Socket { path: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub ppi: u32,
    /// Resize the guest's screen with the window.
    pub auto_resize: bool,
    /// How large the guest's picture is in its window, in percent. At 100, text
    /// is as large as in other windows. 0 is a machine from before this setting.
    #[serde(default)]
    pub zoom: u32,
    /// Windows in QEMU has the driver for virtio graphics, so it can have a
    /// screen of any size. Without the driver that screen stays black.
    pub virtio: bool,
}
impl Default for Display {
    fn default() -> Self {
        Self { width: 1280, height: 800, ppi: 110, auto_resize: true, zoom: 100, virtio: false }
    }
}
impl Display {
    pub const ZOOMS: [u32; 7] = [50, 75, 100, 125, 150, 175, 200];

    /// macOS guests draw for Retina screens by themselves.
    pub fn retina() -> Self {
        Self { width: 1920, height: 1200, ..Self::default() }
    }

    pub fn percent(&self) -> u32 {
        if self.zoom == 0 { 100 } else { self.zoom }
    }

    /// The next larger or smaller zoom.
    pub fn next_zoom(&self, larger: bool) -> u32 {
        let now = self.percent();
        let next = if larger {
            Self::ZOOMS.into_iter().find(|z| *z > now)
        } else {
            Self::ZOOMS.into_iter().rev().find(|z| *z < now)
        };
        next.unwrap_or(now)
    }

    /// The guest's screen in pixels for a window of this size in points. Linux
    /// knows nothing of Retina screens: with a pixel for each of theirs, its
    /// text would be half as large as everywhere else on the Mac.
    pub fn guest_size(&self, width: f64, height: f64) -> (u32, u32) {
        if width < 1.0 || height < 1.0 {
            return (self.width, self.height);
        }
        let z = f64::from(self.percent()) / 100.0;
        let (w, h) = (width / z, height / z);
        // Smaller than this, installers lose their buttons.
        let grow = (640.0 / w).max(400.0 / h).max(1.0);
        // Linux only has widths that are a multiple of eight.
        ((w * grow).round() as u32 & !7, (h * grow).round() as u32 & !1)
    }

    /// Replaces the screen that machines had before there was a zoom.
    pub fn modernize(&mut self, guest: GuestOs) {
        if self.zoom == 0 {
            if guest != GuestOs::MacOs && (self.width, self.height) == (1920, 1200) {
                (self.width, self.height) = (1280, 800);
            }
            self.zoom = 100;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Share {
    pub tag: String,
    pub path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

/// Services that need the QEMU guest agent inside the VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Integration {
    pub shutdown: bool,
    pub time_sync: bool,
    pub heartbeat: bool,
    pub data_exchange: bool,
    pub backup: bool,
    pub guest_files: bool,
}
impl Default for Integration {
    fn default() -> Self {
        Self {
            shutdown: true,
            time_sync: true,
            heartbeat: true,
            data_exchange: true,
            backup: true,
            guest_files: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointKind {
    /// Disks only, with the guest's file systems frozen when the agent is there.
    Production,
    /// Disks and memory: the VM continues exactly where it was.
    Standard,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CheckpointPolicy {
    pub enabled: bool,
    pub kind: CheckpointKind,
    /// Take one each time the VM starts, and keep only the latest of these.
    pub automatic: bool,
}
impl Default for CheckpointPolicy {
    fn default() -> Self {
        Self { enabled: true, kind: CheckpointKind::Production, automatic: false }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StartAction {
    Nothing,
    IfWasRunning,
    Always,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopAction {
    Save,
    TurnOff,
    ShutDown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Automation {
    pub start: StartAction,
    pub start_delay_s: u32,
    pub stop: StopAction,
}
impl Default for Automation {
    fn default() -> Self {
        Self { start: StartAction::IfWasRunning, start_delay_s: 0, stop: StopAction::Save }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Security {
    /// QEMU engine only.
    pub secure_boot: bool,
    /// QEMU engine only; needs `swtpm`.
    pub tpm: bool,
    /// Windows only: lets Setup install Windows 11 without what this machine
    /// lacks. See [`crate::windows`].
    pub skip_windows_check: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VmConfig {
    pub version: u32,
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    pub created_ms: u64,
    pub guest: GuestOs,
    pub engine: EngineKind,
    pub arch: GuestArch,
    pub boot: Boot,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub processor: Processor,
    #[serde(default)]
    pub memory: Memory,
    #[serde(default)]
    pub drives: Vec<Drive>,
    #[serde(default)]
    pub nics: Vec<Nic>,
    #[serde(default)]
    pub serial: Option<SerialPort>,
    #[serde(default)]
    pub display: Display,
    #[serde(default = "yes")]
    pub audio: bool,
    #[serde(default = "yes")]
    pub clipboard: bool,
    /// macOS guests: whether the machine was last started with the devices for
    /// the shared clipboard. Saved memory only fits the same devices, so this is
    /// kept with it, and only a fresh start changes it.
    #[serde(default)]
    pub clipboard_devices: bool,
    /// Apple's engine: gives the machine a port for USB drives at its next start.
    /// Off in machines from before there was one, because another device can
    /// change what Linux calls its network adapter.
    #[serde(default)]
    pub usb_drives: bool,
    /// Whether it was last started with that port, kept like `clipboard_devices`.
    #[serde(default)]
    pub usb_port: bool,
    #[serde(default)]
    pub shares: Vec<Share>,
    /// Run Intel Linux programs inside an Apple silicon Linux VM.
    #[serde(default)]
    pub rosetta: bool,
    #[serde(default)]
    pub integration: Integration,
    #[serde(default)]
    pub checkpoints: CheckpointPolicy,
    #[serde(default)]
    pub automation: Automation,
    /// The checkpoint the current state descends from.
    #[serde(default)]
    pub parent_checkpoint: Option<Uuid>,
    /// macOS guests: the installer image still has to be applied to the disk.
    #[serde(default)]
    pub pending_restore_image: Option<PathBuf>,
}

fn yes() -> bool {
    true
}

pub fn check_name(name: &str) -> Result<()> {
    let n = name.trim();
    if n.is_empty() {
        return Err(Error::invalid("Give it a name."));
    }
    if n.chars().count() > 100 {
        return Err(Error::invalid("The name is longer than 100 characters."));
    }
    if n.chars().any(char::is_control) {
        return Err(Error::invalid("The name contains control characters."));
    }
    Ok(())
}

impl VmConfig {
    /// Whether it gets our disc with things for Windows.
    pub fn windows_disc(&self) -> bool {
        self.guest == GuestOs::Windows && self.engine == EngineKind::Qemu && self.boot == Boot::Efi
    }

    /// Whether it shares its clipboard through a helper of ours in the guest.
    /// Memory that QEMU has saved only fits the same devices, but it cannot save
    /// a machine with UEFI. One with a BIOS is left as it is.
    pub fn clipboard_helper(&self) -> bool {
        self.clipboard && (self.guest == GuestOs::MacOs || self.windows_disc())
    }

    /// Checks everything that can be checked without touching the disk.
    pub fn validate(&self) -> Result<()> {
        check_name(&self.name)?;
        if self.version > CONFIG_VERSION {
            return Err(Error::unsupported(format!(
                "\"{}\" was made by a newer version of Boxolotl.",
                self.name
            )));
        }
        if self.processor.count == 0 || self.processor.count > 256 {
            return Err(Error::invalid("Use between 1 and 256 virtual processors."));
        }
        if !(1..=10_000).contains(&self.processor.weight) {
            return Err(Error::invalid("Processor weight goes from 1 to 10000."));
        }
        if !(50..=200).contains(&self.display.percent()) {
            return Err(Error::invalid("The zoom goes from 50 to 200 percent."));
        }
        if !(640..=7680).contains(&self.display.width) || !(480..=4320).contains(&self.display.height) {
            return Err(Error::invalid("The screen can have from 640 × 480 to 7680 × 4320 pixels."));
        }
        // The driver in Windows draws other widths slanted.
        let slanted = self.display.width % 8;
        if self.guest == GuestOs::Windows && self.resizes() && slanted != 0 {
            let near = self.display.width - slanted;
            return Err(Error::invalid(format!(
                "Windows can only draw widths that can be divided by 8. Try {near} or {}.",
                near + 8
            )));
        }
        let m = &self.memory;
        // Hyper-V's smallest machine.
        if m.startup_mib < 32 {
            return Err(Error::invalid("Startup memory must be at least 32 MB."));
        }
        if m.dynamic && !(m.minimum_mib <= m.startup_mib && m.startup_mib <= m.maximum_mib) {
            return Err(Error::invalid(
                "Dynamic memory needs minimum \u{2264} startup \u{2264} maximum.",
            ));
        }
        if m.dynamic && m.minimum_mib < 32 {
            return Err(Error::invalid("Minimum memory must be at least 32 MB."));
        }
        if m.weight > 100 {
            return Err(Error::invalid("Memory weight goes from 0 to 100."));
        }
        for n in &self.nics {
            let mac = parse_mac(&n.mac)?;
            if mac[0] & 1 != 0 {
                return Err(Error::invalid(format!("{} is a multicast MAC address.", n.mac)));
            }
            if let Some(v) = n.policy.vlan
                && !(1..=4094).contains(&v)
            {
                return Err(Error::invalid("A VLAN ID goes from 1 to 4094."));
            }
            if n.policy.max_mbps == Some(0) {
                return Err(Error::invalid("A bandwidth limit must be at least 1 Mbps."));
            }
        }
        for (i, a) in self.nics.iter().enumerate() {
            if self.nics[..i].iter().any(|b| b.mac.eq_ignore_ascii_case(&a.mac)) {
                return Err(Error::invalid(format!("Two adapters use the MAC address {}.", a.mac)));
            }
        }
        let forwards: Vec<&Forward> = self.nics.iter().flat_map(|n| &n.forwards).collect();
        if forwards.len() > 64 {
            return Err(Error::invalid("A machine can have 64 forwarded ports at most."));
        }
        for (i, a) in forwards.iter().enumerate() {
            if a.mac_port == 0 || a.port == 0 {
                return Err(Error::invalid("A port goes from 1 to 65535."));
            }
            if forwards[..i].iter().any(|b| a.collides(b)) {
                return Err(Error::invalid(format!(
                    "Port {} of this Mac ({}) can only lead to one port of the machine.",
                    a.mac_port,
                    a.protocol.name()
                )));
            }
        }
        for (i, a) in self.shares.iter().enumerate() {
            let ok = !a.tag.is_empty()
                && a.tag.len() <= 36
                && a.tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            if !ok {
                return Err(Error::invalid(
                    "A shared folder name can use letters, digits, dots, dashes and underscores.",
                ));
            }
            if self.shares[..i].iter().any(|b| b.tag == a.tag) {
                return Err(Error::invalid(format!("Two shared folders are called {}.", a.tag)));
            }
        }
        for d in &self.drives {
            if d.kind == DriveKind::Hard && d.path.is_none() {
                return Err(Error::invalid("A hard drive has no disk file."));
            }
            if d.max_iops == Some(0) {
                return Err(Error::invalid("A drive's limit must be at least 1 operation per second."));
            }
        }
        self.validate_old_hardware()?;
        if self.security.skip_windows_check && (self.guest != GuestOs::Windows || self.boot != Boot::Efi) {
            return Err(Error::unsupported("Only Windows machines with UEFI have a hardware check to skip."));
        }
        if self.engine == EngineKind::Apple {
            if self.guest == GuestOs::Windows {
                return Err(Error::unsupported(
                    "Apple's engine cannot run Windows. Use the QEMU engine for this VM.",
                ));
            }
            if self.arch != GuestArch::host() {
                return Err(Error::unsupported(
                    "Apple's engine only runs guests with the same CPU type as this Mac. Use the QEMU engine.",
                ));
            }
            if self.security.tpm || self.security.secure_boot {
                return Err(Error::unsupported(
                    "Secure Boot and the TPM are only available with the QEMU engine.",
                ));
            }
            if self.drives.iter().any(|d| d.max_iops.is_some()) {
                return Err(Error::unsupported("Apple's engine cannot limit drives. Use the QEMU engine for that."));
            }
        }
        if self.engine == EngineKind::Qemu && self.guest == GuestOs::MacOs {
            return Err(Error::unsupported("macOS guests need Apple's engine."));
        }
        if (self.guest == GuestOs::MacOs) != (self.boot == Boot::MacOs) {
            return Err(Error::invalid("The boot method does not match the guest system."));
        }
        Ok(())
    }

    fn validate_old_hardware(&self) -> Result<()> {
        let pc = self.engine == EngineKind::Qemu && self.arch == GuestArch::X86_64;
        let bios = self.boot == Boot::Bios;
        if bios && !pc {
            return Err(Error::unsupported("A machine with a BIOS needs the QEMU engine and an Intel processor."));
        }
        if bios && (self.security.secure_boot || self.security.tpm) {
            return Err(Error::unsupported("Secure Boot and the TPM need UEFI, not a BIOS."));
        }
        let floppies = self.drives.iter().filter(|d| d.kind == DriveKind::Floppy).count();
        if floppies > usize::from(bios) {
            return Err(Error::unsupported("Only a machine with a BIOS can have a floppy drive, and just one."));
        }
        let ide = self.drives.iter().filter(|d| d.kind != DriveKind::Floppy && d.bus == Bus::Ide).count();
        if ide > 0 && !pc {
            return Err(Error::unsupported("IDE drives need the QEMU engine and an Intel processor."));
        }
        let room = if bios { 4 } else { 6 };
        if ide > room {
            return Err(Error::unsupported(format!("This machine has room for {room} IDE drives.")));
        }
        if self.nics.iter().any(|n| n.legacy) && !pc {
            return Err(Error::unsupported("Legacy network adapters need the QEMU engine and an Intel processor."));
        }
        Ok(())
    }

    /// True when the screen can get another size from here while the VM runs.
    /// Screens of Apple's engine follow their window instead.
    pub fn resizes(&self) -> bool {
        self.engine == EngineKind::Qemu
            && self.boot != Boot::Bios
            && (self.guest != GuestOs::Windows || self.display.virtio)
    }

    /// True when `other` differs only in settings that can change while the VM runs.
    pub fn same_hardware(&self, other: &Self) -> bool {
        let neutral = |c: &Self| Self {
            // Only the next start looks at it.
            usb_drives: false,
            name: String::new(),
            notes: String::new(),
            integration: Integration::default(),
            checkpoints: CheckpointPolicy::default(),
            automation: Automation::default(),
            memory: Memory {
                minimum_mib: 0,
                weight: 0,
                ..c.memory.clone()
            },
            processor: Processor { weight: 0, ..c.processor.clone() },
            display: Display {
                zoom: 0,
                width: if c.resizes() { 0 } else { c.display.width },
                height: if c.resizes() { 0 } else { c.display.height },
                ..c.display.clone()
            },
            drives: c.drives.iter().map(|d| Drive { max_iops: None, ..d.clone() }).collect(),
            nics: c.nics.iter().map(|n| Nic { policy: PortPolicy::default(), forwards: Vec::new(), ..n.clone() }).collect(),
            ..c.clone()
        };
        neutral(self) == neutral(other)
    }
}

pub fn parse_mac(s: &str) -> Result<[u8; 6]> {
    let bad = || Error::invalid(format!("\"{s}\" is not a MAC address like 52:54:00:12:34:56."));
    let mut out = [0u8; 6];
    let mut parts = s.split([':', '-']);
    for b in &mut out {
        let p = parts.next().ok_or_else(bad)?;
        if p.len() != 2 {
            return Err(bad());
        }
        *b = u8::from_str_radix(p, 16).map_err(|_| bad())?;
    }
    if parts.next().is_some() { Err(bad()) } else { Ok(out) }
}

/// A random, locally administered unicast address.
pub fn random_mac() -> String {
    let r = Uuid::new_v4().into_bytes();
    let first = (r[0] & 0xfc) | 0x02;
    format!("{first:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", r[1], r[2], r[3], r[4], r[5])
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwitchKind {
    /// Shares the Mac's connection. VMs, the Mac and the internet can be reached.
    Nat,
    /// VMs appear on the physical network.
    External,
    /// The VMs and this Mac can reach each other, and nobody else.
    Internal,
    /// Only the VMs on the switch can reach each other.
    Private,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Switch {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    pub kind: SwitchKind,
    /// The Mac's interface for an external switch, such as `en0`.
    #[serde(default)]
    pub interface: Option<String>,
}

/// The built-in NAT switch every install starts with.
pub const DEFAULT_SWITCH: Uuid = Uuid::from_u128(0xb0c0_1071_0000_4000_8000_0000_0000_0001);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HostSettings {
    pub vm_folder: Option<PathBuf>,
    pub disk_folder: Option<PathBuf>,
    pub confirm_turn_off: bool,
    /// Send system shortcuts such as Command-Tab to the VM's window.
    pub capture_system_keys: bool,
    /// No idle sleep while a machine works.
    pub keep_awake: bool,
    /// Ask GitHub once a day whether a newer Boxolotl is out.
    pub check_updates: bool,
    /// Also hear of versions that are still being tested. Without a choice, only
    /// those do who have such a version.
    pub beta_updates: Option<bool>,
    pub qemu_path: Option<PathBuf>,
}
impl Default for HostSettings {
    fn default() -> Self {
        Self {
            vm_folder: None,
            disk_folder: None,
            confirm_turn_off: true,
            capture_system_keys: false,
            keep_awake: true,
            check_updates: true,
            beta_updates: None,
            qemu_path: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VmState {
    Off,
    Starting,
    Running,
    Pausing,
    Paused,
    Resuming,
    Saving,
    Saved,
    Stopping,
    Installing,
    /// The worker is alive but does not answer.
    NotResponding,
}

impl VmState {
    /// A worker process owns the VM's files.
    pub fn is_live(self) -> bool {
        !matches!(self, Self::Off | Self::Saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_the_first_version_still_load() {
        let old = r#"{"version":1,"id":"7e1e2b8a-0000-4000-8000-000000000001","name":"Old","created_ms":1,
            "guest":"linux","engine":"apple","arch":"arm64","boot":{"kind":"efi"},"processor":{"count":4,"nested":true},
            "drives":[{"id":"7e1e2b8a-0000-4000-8000-000000000002","kind":"hard","bus":"virtio","path":"Disks/a.img"}],
            "nics":[{"id":"7e1e2b8a-0000-4000-8000-000000000003","name":"n","switch":null,"mac":"52:54:00:12:34:56"}]}"#;
        let c: VmConfig = serde_json::from_str(old).unwrap();
        assert_eq!((c.processor.weight, c.drives[0].max_iops, c.nics[0].legacy), (100, None, false));
        assert!(c.nics[0].forwards.is_empty());
    }

    #[test]
    fn a_port_of_this_mac_leads_to_one_place() {
        let mut c: VmConfig = serde_json::from_value(serde_json::json!({
            "version": 1, "id": Uuid::new_v4(), "name": "Web", "created_ms": 1, "guest": "linux", "engine": "qemu",
            "arch": "arm64", "boot": {"kind": "efi"},
            "nics": [{"id": Uuid::new_v4(), "name": "n", "switch": null, "mac": "52:54:00:12:34:56",
                "forwards": [{"mac_port": 8080, "port": 80}, {"protocol": "udp", "mac_port": 8080, "port": 53}]}],
        }))
        .unwrap();
        c.validate().unwrap();
        let before = c.clone();
        c.nics[0].forwards.push(Forward { protocol: Protocol::Tcp, mac_port: 8080, port: 81, local_only: true });
        assert!(c.validate().unwrap_err().message.contains("Port 8080 of this Mac (TCP)"));
        assert!(c.same_hardware(&before), "ports can change while the machine runs");
        c.nics[0].forwards[2].mac_port = 0;
        assert!(c.validate().unwrap_err().message.contains("from 1 to 65535"));
    }

    #[test]
    fn the_guests_screen_fits_the_window() {
        let at = |zoom| Display { zoom, ..Display::default() };
        // The same number of pixels as points, so text has its usual size.
        assert_eq!(at(100).guest_size(1710.0, 1074.0), (1704, 1074));
        assert_eq!(at(0).guest_size(1280.0, 800.0), (1280, 800));
        assert_eq!(at(50).guest_size(1280.0, 800.0), (2560, 1600));
        assert_eq!(at(200).guest_size(1710.0, 1074.0), (848, 536));
        // Never too small, and still the shape of the window.
        assert_eq!(at(200).guest_size(640.0, 400.0), (640, 400));
        assert_eq!(at(100).guest_size(320.0, 400.0), (640, 800));
        assert_eq!(at(100).guest_size(0.0, 0.0), (1280, 800));

        assert_eq!((at(0).next_zoom(true), at(100).next_zoom(false)), (125, 75));
        assert_eq!((at(200).next_zoom(true), at(50).next_zoom(false)), (200, 50));
        assert_eq!(at(110).next_zoom(false), 100);
    }

    #[test]
    fn screens_from_before_the_zoom_change_once() {
        let old = r#"{"width":1920,"height":1200,"ppi":110,"auto_resize":true}"#;
        let new = |guest, json: &str| {
            let mut d: Display = serde_json::from_str(json).unwrap();
            assert_eq!(d.zoom, 0);
            d.modernize(guest);
            (d.width, d.height, d.zoom)
        };
        assert_eq!(new(GuestOs::Linux, old), (1280, 800, 100));
        assert_eq!(new(GuestOs::MacOs, old), (1920, 1200, 100));
        assert_eq!(new(GuestOs::Linux, r#"{"width":1024,"height":768}"#), (1024, 768, 100));
        // Chosen by the user since then.
        let mut d = Display { width: 1920, height: 1200, ..Display::default() };
        d.modernize(GuestOs::Linux);
        assert_eq!(d.width, 1920);
    }

    #[test]
    fn only_a_virtio_screen_changes_its_size_while_it_runs() {
        let make = |guest: GuestOs, engine: &str, boot: &str, virtio: bool| {
            let c: VmConfig = serde_json::from_value(serde_json::json!({
                "version": 1, "id": Uuid::new_v4(), "name": "a", "created_ms": 1, "guest": guest,
                "engine": engine, "arch": "x86_64", "boot": {"kind": boot}, "display": {"virtio": virtio},
            }))
            .unwrap();
            let mut other = c.clone();
            (other.display.width, other.display.height) = (1600, 1000);
            assert_eq!(c.resizes(), c.same_hardware(&other));
            c.resizes()
        };
        assert!(make(GuestOs::Windows, "qemu", "efi", true) && make(GuestOs::Linux, "qemu", "efi", false));
        assert!(!make(GuestOs::Windows, "qemu", "efi", false) && !make(GuestOs::Windows, "qemu", "bios", true));
        assert!(!make(GuestOs::Linux, "apple", "efi", false));
    }

    #[test]
    fn windows_gets_only_widths_its_driver_can_draw() {
        let check = |guest: &str, virtio: bool, width: u32| {
            let c: VmConfig = serde_json::from_value(serde_json::json!({
                "version": 1, "id": Uuid::new_v4(), "name": "a", "created_ms": 1, "guest": guest,
                "engine": "qemu", "arch": "x86_64", "boot": {"kind": "efi"},
                "display": {"virtio": virtio, "width": width, "height": 1000},
            }))
            .unwrap();
            c.validate().map_err(|e| e.to_string())
        };
        for width in [1280, 1600, 1704, 1728] {
            check("windows", true, width).unwrap();
        }
        let e = check("windows", true, 1710).unwrap_err();
        assert!(e.contains("1704") && e.contains("1712"), "{e}");
        check("windows", false, 1710).unwrap();
        check("linux", false, 1710).unwrap();
    }

    #[test]
    fn random_macs_are_local_unicast() {
        for _ in 0..200 {
            let m = parse_mac(&random_mac()).unwrap();
            assert_eq!(m[0] & 3, 2);
        }
    }

    #[test]
    fn mac_parsing_rejects_junk() {
        for s in ["", "52:54:00:12:34", "52:54:00:12:34:56:78", "5:54:00:12:34:56", "zz:54:00:12:34:56"] {
            assert!(parse_mac(s).is_err(), "{s}");
        }
        assert_eq!(parse_mac("52-54-00-12-34-56").unwrap(), [0x52, 0x54, 0, 0x12, 0x34, 0x56]);
    }
}

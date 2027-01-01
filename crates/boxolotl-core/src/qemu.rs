//! The QEMU engine: used for Windows guests, for Secure Boot and a TPM, and for
//! guests of another processor type.
//!
//! This file builds the command line and speaks QEMU's control protocol. The
//! worker process starts QEMU and watches over it.

use crate::model::{Boot, Bus, DriveKind, Durability, Forward, GuestArch, GuestOs, SerialPort, VmConfig};
use crate::store::VmDir;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::{
    fd::BorrowedFd,
    unix::net::UnixStream,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;
use uuid::uuid;

/// A QEMU installation, usually from Homebrew.
#[derive(Debug, Clone)]
pub struct Install {
    pub bin: PathBuf,
    pub share: PathBuf,
}

impl Install {
    /// Looks in the configured folder first, then where Homebrew and MacPorts install.
    pub fn find(configured: Option<&Path>) -> Option<Self> {
        let mut places: Vec<PathBuf> = configured.map(Path::to_path_buf).into_iter().collect();
        places.extend(["/opt/homebrew", "/usr/local", "/opt/local"].map(PathBuf::from));
        places.into_iter().find_map(|p| {
            let bin = if p.ends_with("bin") { p.clone() } else { p.join("bin") };
            let share = bin.parent()?.join("share/qemu");
            ["qemu-system-aarch64", "qemu-system-x86_64"]
                .iter()
                .any(|b| bin.join(b).is_file())
                .then_some(Self { bin, share })
        })
    }

    pub fn program(&self, arch: GuestArch) -> PathBuf {
        self.bin.join(match arch {
            GuestArch::Arm64 => "qemu-system-aarch64",
            GuestArch::X86_64 => "qemu-system-x86_64",
        })
    }

    pub fn swtpm(&self) -> Option<PathBuf> {
        Some(self.bin.join("swtpm")).filter(|p| p.is_file())
    }

    pub fn firmware(&self, arch: GuestArch, secure: bool) -> Result<Firmware> {
        // QEMU 11.2 renamed ARM's template and left out the one for PCs, which
        // is made here for every version.
        let (code, templates) = match (arch, secure) {
            (GuestArch::X86_64, true) => ("edk2-x86_64-secure-code.fd", &[][..]),
            (GuestArch::X86_64, false) => ("edk2-x86_64-code.fd", &[][..]),
            (GuestArch::Arm64, false) => ("edk2-aarch64-code.fd", &["edk2-aarch64-vars.fd", "edk2-arm-vars.fd"][..]),
            (GuestArch::Arm64, true) => {
                return Err(Error::unsupported(
                    "QEMU has no Secure Boot firmware for ARM guests. Turn Secure Boot off for this VM.",
                ));
            }
        };
        let code = self.share.join(code);
        let template = templates.iter().map(|t| self.share.join(t)).find(|t| t.is_file());
        if !code.is_file() || (template.is_none() && arch == GuestArch::Arm64) {
            return Err(Error::not_found(format!(
                "QEMU's firmware is missing from {}. Run \"brew reinstall qemu\" in Terminal.",
                self.share.display()
            )));
        }
        Ok(Firmware { code, template })
    }
}

/// UEFI for a guest.
#[derive(Debug)]
pub struct Firmware {
    pub code: PathBuf,
    /// An empty store of variables, for ARM.
    template: Option<PathBuf>,
}

impl Firmware {
    /// Makes the file where one machine's firmware keeps its variables, unless
    /// it has a good one.
    pub fn prepare_variables(&self, to: &Path) -> Result<()> {
        if to.is_file() && (self.template.is_some() || !is_blank(&std::fs::read(to)?)) {
            return Ok(());
        }
        // A stop halfway must not leave a file that looks finished.
        let new = to.with_extension("new");
        if let Some(t) = &self.template {
            std::fs::copy(t, &new)?;
        } else {
            // QEMU puts both files right next to each other below 4 GB, and the
            // firmware expects its variables at the start of a full 2 or 4 MB.
            let code = std::fs::metadata(&self.code)?.len();
            let room = code.next_power_of_two() - code;
            if room != 0x2_0000 && room != 0x8_4000 {
                return Err(Error::unsupported(format!("{} has an unknown size.", self.code.display())));
            }
            std::fs::write(&new, empty_variables(room as usize))?;
        }
        Ok(std::fs::rename(&new, to)?)
    }
}

/// The header in front of the store of variables.
const VOLUME_HEADER: usize = 0x48;

/// Where the variables of a PC's firmware end. The second half of the file is
/// for rewriting the first, which ends with 4 KB each for a log and for notes
/// about such a rewrite.
fn variables_end(file: usize) -> usize {
    (file / 2).saturating_sub(0x2000)
}

/// Versions before 0.2.0 made a file without any header. The firmware adds only
/// the first one and then stops for good, so nothing was ever stored in it.
fn is_blank(file: &[u8]) -> bool {
    file.get(VOLUME_HEADER..variables_end(file.len())).is_some_and(|b| b.iter().all(|b| *b == 0xFF))
}

/// What the firmware for PCs wants to find at its first start: three headers,
/// and nothing else. They are described in the specification of UEFI's Platform
/// Initialization, and in EDK II's VariableFormat.h and WorkingBlockHeader.h.
fn empty_variables(size: usize) -> Vec<u8> {
    let end = variables_end(size);
    let mut b = vec![0xFF; size];
    let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);

    let mut volume = [0; VOLUME_HEADER];
    volume[0x10..0x20].copy_from_slice(&uuid!("fff12b8d-7696-4c8b-a985-2747075b4f50").to_bytes_le());
    volume[0x20..0x28].copy_from_slice(&(size as u64).to_le_bytes());
    volume[0x28..0x2C].copy_from_slice(b"_FVH");
    // It can be read and written, and an erased bit is a 1.
    volume[0x2C..0x30].copy_from_slice(&0x0004_FEFF_u32.to_le_bytes());
    volume[0x30..0x32].copy_from_slice(&(VOLUME_HEADER as u16).to_le_bytes());
    volume[0x37] = 2;
    volume[0x38..0x3C].copy_from_slice(&(size as u32 / 4096).to_le_bytes());
    volume[0x3C..0x40].copy_from_slice(&4096_u32.to_le_bytes());
    let sum = volume.chunks(2).fold(0_u16, |n, w| n.wrapping_add(u16::from_le_bytes([w[0], w[1]])));
    volume[0x32..0x34].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    put(0, &volume);

    put(VOLUME_HEADER, &uuid!("aaf32c78-947b-439a-a180-2e144ec37792").to_bytes_le());
    put(VOLUME_HEADER + 0x10, &((end - VOLUME_HEADER) as u32).to_le_bytes());
    // Formatted and healthy.
    put(VOLUME_HEADER + 0x14, &[0x5A, 0xFE, 0, 0, 0, 0, 0, 0]);

    let notes = end + 0x1000;
    put(notes, &uuid!("9e58292b-7c68-497d-a0ce-6500fd9f1b95").to_bytes_le());
    // The checksum of this header, which is the same for every size.
    put(notes + 0x10, &0x642C_AF2C_u32.to_le_bytes());
    put(notes + 0x14, &[0xFE]);
    put(notes + 0x18, &0xFE0_u64.to_le_bytes());
    b
}

/// The sockets and values the worker chose for this run.
pub struct Runtime<'a> {
    /// UEFI's code and variables. A BIOS comes with QEMU.
    pub firmware: Option<(&'a Path, &'a Path)>,
    pub qmp: &'a Path,
    pub agent: &'a Path,
    /// For machines with [`VmConfig::clipboard_helper`].
    pub clipboard: Option<&'a Path>,
    /// For machines whose serial port is a socket.
    pub serial: Option<&'a Path>,
    /// The TPM's socket, and the device from [`tpm_device`].
    pub tpm: Option<(&'a Path, &'a str)>,
    /// From [`crate::windows`].
    pub setup_disc: Option<&'a Path>,
    pub vnc_display: u16,
    /// Can the host's processor run the guest directly?
    pub accelerated: bool,
    /// What each adapter is plugged into, in order.
    pub nets: &'a [Net],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Net {
    Unplugged,
    Nat,
    /// The number of an open datagram socket that leads to our own switch.
    Switch(i32),
}

/// The adapters without a switch, by the names that QEMU's `set_link` takes.
/// Until their link is down, QEMU keeps what they send for an other end that
/// never comes, and the guest's driver waits for it.
pub fn unplugged(c: &VmConfig) -> impl Iterator<Item = String> + '_ {
    c.nics.iter().enumerate().filter(|(_, n)| n.switch.is_none()).map(|(i, _)| format!("net{i}"))
}

/// Hyper-V counts every started 8 KB as one operation, and so do we.
const COUNTED_BYTES: u32 = 8192;

/// The command that opens a port of this Mac for the adapter at this place, or
/// closes it. It leads to the address that QEMU gives to the guest.
pub fn forward(place: usize, f: &Forward, open: bool) -> String {
    let protocol = f.protocol.name().to_lowercase();
    let here = if f.local_only { "127.0.0.1" } else { "" };
    let from = format!("net{place} {protocol}:{here}:{}", f.mac_port);
    if open { format!("hostfwd_add {from}-:{}", f.port) } else { format!("hostfwd_remove {from}") }
}

/// The arguments of `block_set_io_throttle` for a machine that is running.
pub fn throttle(drive: usize, max_iops: Option<u32>) -> Value {
    let mut v = json!({
        "device": format!("drive{drive}"),
        "bps": 0, "bps_rd": 0, "bps_wr": 0,
        "iops": max_iops.unwrap_or(0), "iops_rd": 0, "iops_wr": 0,
    });
    if max_iops.is_some() {
        v["iops_size"] = COUNTED_BYTES.into();
    }
    v
}

/// The TPM that works for a guest, if this QEMU has one.
///
/// ARM guests need the CRB kind, which UTM's QEMU has. The TIS kind of the
/// standard QEMU ends the whole program at the start on Apple silicon, and
/// Windows does not accept what is left of it with `ppi=off` (QEMU issue 4663).
pub fn tpm_device(program: &Path, arch: GuestArch) -> Option<&'static str> {
    const CRB: &str = "tpm-crb-device";
    if arch == GuestArch::X86_64 {
        return Some("tpm-crb");
    }
    // Asking takes a moment, and the answer stays the same until an update.
    static KNOWN: Mutex<Option<(PathBuf, SystemTime, bool)>> = Mutex::new(None);
    let made = std::fs::metadata(program).and_then(|m| m.modified()).ok()?;
    let mut known = KNOWN.lock().unwrap();
    if let Some((p, t, has)) = &*known
        && p == program
        && *t == made
    {
        return has.then_some(CRB);
    }
    let help = std::process::Command::new(program).args(["-machine", "virt", "-device", "help"]).output();
    let has = help.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{CRB}\"")));
    *known = Some((program.to_owned(), made, has));
    has.then_some(CRB)
}

/// How much was read from a drive, out of the answer to `query-blockstats`.
pub fn bytes_read(stats: &Value, drive: usize) -> Option<u64> {
    let name = format!("drive{drive}");
    stats.as_array()?.iter().find(|d| d["device"] == name)?["stats"]["rd_bytes"].as_u64()
}

/// QEMU splits option values at commas; a doubled comma is a literal one.
fn esc(p: &Path) -> Result<String> {
    let s = p.to_str().ok_or_else(|| Error::invalid(format!("QEMU cannot use the path {}.", p.display())))?;
    Ok(s.replace(',', ",,"))
}

pub fn arguments(c: &VmConfig, dir: &VmDir, r: &Runtime) -> Result<Vec<OsString>> {
    let mut a: Vec<String> = Vec::new();
    let mut add = |k: &str, v: String| a.extend([k.to_owned(), v]);
    let arm = c.arch == GuestArch::Arm64;
    let bios = c.boot == Boot::Bios;
    let accel = if !r.accelerated {
        "tcg"
    } else if cfg!(target_os = "macos") {
        "hvf"
    } else {
        "kvm"
    };
    add("-name", c.name.replace(',', ",,"));
    add("-uuid", c.id.to_string());
    // Version 3 of ARM's interrupt controller is needed for more than 8
    // processors. The HPET only slows PC guests down. (Both learned from UTM.)
    let machine = match (arm, r.accelerated) {
        _ if bios => "pc,hpet=off",
        (true, true) => "virt,gic-version=3",
        (true, false) => "virt,gic-version=3,virtualization=on",
        (false, _) => "q35,hpet=off",
    };
    let smm = if c.security.secure_boot && !arm { ",smm=on" } else { "" };
    add("-machine", format!("{machine}{smm},accel={accel}"));
    // The standard pointer authentication is very slow to emulate.
    let cpu = match (r.accelerated, arm) {
        (true, _) => "host",
        (false, true) => "max,pauth-impdef=on",
        (false, false) => "max",
    };
    add("-cpu", cpu.into());
    if !arm {
        // Guests that go to sleep this way rarely wake up again.
        add("-global", if bios { "PIIX4_PM.disable_s3=1" } else { "ICH9-LPC.disable_s3=1" }.into());
    }
    add("-smp", c.processor.count.to_string());
    add("-m", format!("{}M", c.memory.ceiling_mib()));
    add("-rtc", if c.guest == GuestOs::Windows { "base=localtime" } else { "base=utc" }.into());
    if let Some((code, vars)) = r.firmware {
        add("-drive", format!("if=pflash,unit=0,format=raw,readonly=on,file={}", esc(code)?));
        add("-drive", format!("if=pflash,unit=1,format=raw,file={}", esc(vars)?));
    }

    if bios {
        // Systems of that time do not know USB 3. The keyboard is a PS/2 one.
        add("-device", "piix3-usb-uhci,id=usb".into());
    } else {
        // Without more ports, the fifth device moves behind a hub from the time
        // of USB 1, which makes a disc there very slow.
        add("-device", "qemu-xhci,id=usb,p2=8,p3=8".into());
        add("-device", "usb-kbd,bus=usb.0".into());
    }
    add("-device", "usb-tablet,bus=usb.0".into());
    // Windows has no driver for virtio graphics of its own. It would see two
    // monitors if it had both kinds of screen.
    let size = format!("xres={},yres={}", c.display.width, c.display.height);
    let mut late_gpu = None;
    match c.guest {
        _ if bios => add("-device", "VGA,vgamem_mb=64".into()),
        GuestOs::Windows if c.display.virtio && arm => late_gpu = Some(format!("virtio-gpu-pci,{size}")),
        // This one also works without the driver, only smaller.
        GuestOs::Windows if c.display.virtio => add("-device", format!("virtio-vga,{size}")),
        GuestOs::Windows if arm => add("-device", "ramfb".into()),
        GuestOs::Windows => add("-device", "VGA,vgamem_mb=64".into()),
        _ if arm => add("-device", format!("virtio-gpu-pci,{size}")),
        // The plain one stays dark until the system has loaded its driver. That
        // takes minutes when the processor is emulated.
        _ => add("-device", format!("virtio-vga,{size}")),
    }
    // A viewer that wants the screen for itself must not get in the way of the
    // second connection that changes the size of the screen.
    add("-display", format!("vnc=127.0.0.1:{},password=on,share=ignore", r.vnc_display));

    let mut slot = 0;
    for (i, d) in c.drives.iter().enumerate() {
        let id = format!("drive{i}");
        let dvd = d.kind == DriveKind::Dvd;
        let ro = dvd || d.read_only;
        let media = if dvd { ",media=cdrom" } else { "" };
        if let Some(p) = &d.path {
            let p = dir.resolve(p)?;
            // On a Mac, QEMU only ever calls `fsync`. The drive may still keep
            // what was written in its own memory.
            let cache = match d.durability {
                Durability::Full | Durability::Fsync => "writeback",
                Durability::None => "unsafe",
            };
            let format = match crate::disk::inspect(&p)?.format {
                crate::disk::Format::Qcow2 => "qcow2",
                crate::disk::Format::Vhdx => "vhdx",
                // Otherwise the size comes from the old cylinder numbers, which
                // is only right for disks that Microsoft's programs made.
                crate::disk::Format::Vhd => "vpc,force_size_calc=current_size",
                _ => "raw",
            };
            let ro = if ro { ",readonly=on" } else { "" };
            let limit = d.max_iops.map_or_else(String::new, |n| {
                format!(",throttling.iops-total={n},throttling.iops-size={COUNTED_BYTES}")
            });
            add(
                "-drive",
                format!("if=none,id={id}{media},format={format},cache={cache},discard=unmap{ro}{limit},file={}", esc(&p)?),
            );
        } else if dvd {
            add("-drive", format!("if=none,id={id}{media}"));
        } else {
            continue;
        }
        let boot = i + 1;
        let place = if bios { format!("ide.{},unit={}", slot / 2, slot % 2) } else { format!("ide.{slot}") };
        if d.bus == Bus::Ide && d.kind != DriveKind::Floppy {
            slot += 1;
        }
        if d.kind == DriveKind::Floppy {
            // Its place in the order belongs to the controller, which every old
            // PC in QEMU has.
            add("-global", format!("isa-fdc.bootindexA={boot}"));
        }
        add(
            "-device",
            match (dvd, d.bus) {
                _ if d.kind == DriveKind::Floppy => format!("floppy,drive={id}"),
                (true, Bus::Ide) => format!("ide-cd,bus={place},drive={id},bootindex={boot}"),
                (_, Bus::Ide) => format!("ide-hd,bus={place},drive={id},bootindex={boot}"),
                (true, _) => format!("usb-storage,bus=usb.0,drive={id},removable=on,bootindex={boot}"),
                (_, Bus::Usb) => format!("usb-storage,bus=usb.0,drive={id},bootindex={boot}"),
                (_, Bus::Nvme) => format!("nvme,serial={},drive={id},bootindex={boot}", &d.id.simple().to_string()[..20]),
                (_, Bus::Virtio) => format!("virtio-blk-pci,drive={id},bootindex={boot}"),
            },
        );
    }

    if let Some(d) = r.setup_disc {
        add("-drive", format!("if=none,id=setup,media=cdrom,format=raw,readonly=on,file={}", esc(d)?));
        add("-device", "usb-storage,bus=usb.0,drive=setup,removable=on".into());
    }

    for (i, n) in c.nics.iter().enumerate() {
        let back = match r.nets.get(i).unwrap_or(&Net::Unplugged) {
            // The guest keeps its adapter, but nothing is at the other end. The
            // worker also pulls its cable, see [`unplugged`].
            Net::Unplugged => format!("hubport,hubid={}", 100 + i),
            Net::Nat => "user".to_owned(),
            Net::Switch(fd) => format!("dgram,local.type=fd,local.str={fd}"),
        };
        add("-netdev", format!("{back},id=net{i}"));
        let card = match n.legacy {
            false => "virtio-net-pci",
            true if bios => "e1000",
            true => "e1000e",
        };
        add("-device", format!("{card},netdev=net{i},mac={}", n.mac));
    }

    add("-device", "virtio-serial-pci".into());
    add("-chardev", format!("socket,id=agent,server=on,wait=off,path={}", esc(r.agent)?));
    add("-device", format!("virtserialport,chardev=agent,name={}", crate::agent::PORT_NAME));
    if let Some(socket) = r.clipboard {
        add("-chardev", format!("socket,id=clipboard,server=on,wait=off,path={}", esc(socket)?));
        add("-device", format!("virtserialport,chardev=clipboard,name={}", crate::windows::CLIPBOARD_PORT));
    }
    add("-chardev", format!("socket,id=qmp,server=on,wait=off,path={}", esc(r.qmp)?));
    // Every version knows this form. `-mon` is deprecated since QEMU 11.1.
    add("-qmp", "chardev:qmp".into());
    add("-device", "virtio-balloon-pci,id=balloon".into());
    add("-device", "virtio-rng-pci".into());
    // QEMU numbers the slots in this order. What can come and go is at the end,
    // so that Windows finds its disk and its network adapter where they were.
    if let Some(gpu) = late_gpu {
        add("-device", gpu);
    }
    if c.audio {
        add("-audiodev", format!("{},id=sound", if cfg!(target_os = "macos") { "coreaudio" } else { "none" }));
        if bios {
            add("-device", "AC97,audiodev=sound".into());
        } else {
            // A sound card on USB would be simpler, but QEMU cannot save it.
            add("-device", "intel-hda,id=hda".into());
            add("-device", "hda-output,bus=hda.0,audiodev=sound".into());
        }
    }
    if let Some((t, device)) = r.tpm {
        add("-chardev", format!("socket,id=tpm,path={}", esc(t)?));
        add("-tpmdev", "emulator,id=tpm0,chardev=tpm".into());
        add("-device", format!("{device},tpmdev=tpm0"));
    }
    match (&c.serial, r.serial) {
        (Some(SerialPort::File { path }), _) => {
            // The short form, "file:", empties the file at every start.
            add("-chardev", format!("file,id=serial,append=on,path={}", esc(&dir.resolve(path)?)?));
            add("-serial", "chardev:serial".into());
        }
        (Some(SerialPort::Socket { .. }), Some(s)) => add("-serial", format!("unix:{},server=on,wait=off", esc(s)?)),
        _ => add("-serial", "none".into()),
    }
    a.push("-nodefaults".into());
    a.push("-no-user-config".into());
    Ok(a.into_iter().map(Into::into).collect())
}

/// QEMU's control channel. Errors say how far a command got: "qemu" is QEMU's own
/// answer, "not_sent" never arrived, and after anything else nobody knows.
pub struct Qmp<S> {
    reader: BufReader<S>,
    writer: S,
}

impl<S: Read + Write> Qmp<S> {
    /// `reader` and `writer` are two handles of the same socket.
    pub fn new(reader: S, writer: S) -> Result<Self> {
        let mut q = Self { reader: BufReader::new(reader), writer };
        q.line()?; // Greeting.
        q.execute("qmp_capabilities", Value::Null)?;
        Ok(q)
    }

    pub fn socket(&self) -> &S {
        &self.writer
    }

    fn line(&mut self) -> Result<Value> {
        let mut s = String::new();
        match self.reader.read_line(&mut s) {
            Ok(1..) => Ok(serde_json::from_str(&s)?),
            Ok(0) => Err(Error::new("closed", "QEMU ended its connection to Boxolotl before it answered.")),
            Err(e) => Err(Error::new("closed", format!("QEMU did not answer. {e}"))),
        }
    }

    pub fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let mut m = json!({"execute": command});
        if !arguments.is_null() {
            m["arguments"] = arguments;
        }
        let mut line = serde_json::to_vec(&m)?;
        line.push(b'\n');
        self.writer.write_all(&line).map_err(not_sent)?;
        self.answer()
    }

    fn answer(&mut self) -> Result<Value> {
        loop {
            // Events can arrive before the answer.
            let v = self.line()?;
            if let Some(r) = v.get("return") {
                return Ok(r.clone());
            }
            if let Some(e) = v.get("error") {
                return Err(Error::new("qemu", format!("QEMU: {}", e["desc"].as_str().unwrap_or("error"))));
            }
        }
    }
}

fn not_sent(e: std::io::Error) -> Error {
    Error::new("not_sent", format!("Boxolotl has no connection to QEMU. {e}"))
}

/// A USB drive of this Mac that Boxolotl serves to QEMU: how QEMU gets to it, and
/// the device in the machine.
pub fn usb_drive(id: &str, socket: &Path, read_only: bool, sector: u32) -> (Value, Value) {
    let source = json!({
        "driver": "nbd", "node-name": format!("usb-{id}"), "server": {"type": "unix", "path": socket},
        "read-only": read_only,
    });
    let device = json!({
        "driver": "usb-storage", "id": format!("usb-{id}-device"), "bus": "usb.0", "drive": format!("usb-{id}"),
        "removable": true, "logical_block_size": sector, "physical_block_size": sector,
    });
    (source, device)
}

#[cfg(unix)]
impl Qmp<UnixStream> {
    /// Hands QEMU one end of a connection. Other commands then know it by this name.
    pub fn give(&mut self, name: &str, end: BorrowedFd) -> Result<()> {
        self.execute_with(json!({"execute": "getfd", "arguments": {"fdname": name}}), end).map(drop)
    }

    fn execute_with(&mut self, command: Value, file: BorrowedFd) -> Result<Value> {
        let mut line = serde_json::to_vec(&command)?;
        line.push(b'\n');
        let sent = crate::fds::send(&self.writer, &line, file).map_err(not_sent)?;
        self.writer.write_all(&line[sent..]).map_err(not_sent)?;
        self.answer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use sha2::{Digest, Sha256};

    fn build(change: impl FnOnce(&mut VmConfig, &VmDir), nets: &[Net], uefi: bool) -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = VmDir(std::env::temp_dir().join(format!("boxolotl-args-{}-{n}", std::process::id())));
        std::fs::create_dir_all(dir.disks()).unwrap();
        std::fs::write(dir.disks().join("a.img"), vec![0; 4096]).unwrap();
        let mut c: VmConfig = serde_json::from_value(json!({
            "version": 1, "id": uuid::Uuid::new_v4(), "name": "a, b", "created_ms": 1, "guest": "windows",
            "engine": "qemu", "arch": "x86_64", "boot": {"kind": "efi"},
        }))
        .unwrap();
        change(&mut c, &dir);
        c.validate().unwrap();
        let p = Path::new("/run/x");
        let r = Runtime {
            firmware: uefi.then_some((p, p)),
            qmp: p,
            agent: p,
            clipboard: c.clipboard_helper().then_some(p),
            serial: Some(p),
            tpm: uefi.then_some((p, "tpm-crb")),
            setup_disc: c.security.skip_windows_check.then_some(p),
            vnc_display: 10,
            accelerated: false,
            nets,
        };
        let a = arguments(&c, &dir, &r).unwrap();
        let _ = std::fs::remove_dir_all(&dir.0);
        a.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }
    fn nic(last: u8, legacy: bool) -> Nic {
        Nic {
            id: uuid::Uuid::new_v4(),
            name: "n".into(),
            switch: None,
            mac: format!("52:54:00:00:00:{last:02x}"),
            legacy,
            policy: PortPolicy::default(),
            forwards: Vec::new(),
        }
    }

    #[test]
    fn linux_on_intel_has_a_picture_before_its_driver() {
        let screen = |arch| {
            build(|c, _| (c.guest, c.arch, c.security.skip_windows_check) = (GuestOs::Linux, arch, false), &[], true)
        };
        let (intel, arm) = (screen(GuestArch::X86_64), screen(GuestArch::Arm64));
        assert!(intel.contains("virtio-vga,xres=1280,yres=800") && !intel.contains("virtio-gpu-pci"), "{intel}");
        assert!(arm.contains("virtio-gpu-pci,xres=1280,yres=800") && !arm.contains("virtio-vga"), "{arm}");
    }

    #[test]
    fn ports_are_opened_the_way_qemu_wants_it() {
        let f = |protocol, local_only| Forward { protocol, mac_port: 8080, port: 80, local_only };
        assert_eq!(forward(0, &f(Protocol::Tcp, false), true), "hostfwd_add net0 tcp::8080-:80");
        assert_eq!(forward(2, &f(Protocol::Udp, true), true), "hostfwd_add net2 udp:127.0.0.1:8080-:80");
        assert_eq!(forward(2, &f(Protocol::Udp, true), false), "hostfwd_remove net2 udp:127.0.0.1:8080");
    }

    #[test]
    fn a_generation_1_machine_gets_old_hardware() {
        let a = build(
            |c, _| {
                c.boot = Boot::Bios;
                let mut hard = Drive::new(DriveKind::Hard, Bus::Ide, Some("Disks/a.img".into()));
                hard.max_iops = Some(300);
                c.drives = vec![
                    hard,
                    Drive::new(DriveKind::Floppy, Bus::Ide, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Hard, Bus::Ide, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Dvd, Bus::Ide, None),
                ];
                c.nics = vec![nic(1, true), nic(2, false)];
            },
            &[Net::Switch(7), Net::Unplugged],
            false,
        );
        for part in [
            "-name a,, b ",
            "-machine pc,hpet=off,accel=tcg",
            "throttling.iops-total=300,throttling.iops-size=8192",
            "ide-hd,bus=ide.0,unit=0,drive=drive0,bootindex=1",
            "-global isa-fdc.bootindexA=2 -device floppy,drive=drive1 -",
            "ide-hd,bus=ide.0,unit=1,drive=drive2",
            "if=none,id=drive3,media=cdrom -device ide-cd,bus=ide.1,unit=0,drive=drive3",
            "dgram,local.type=fd,local.str=7,id=net0 -device e1000,netdev=net0,mac=52:54:00:00:00:01",
            "hubport,hubid=101,id=net1 -device virtio-net-pci,netdev=net1",
        ] {
            assert!(a.contains(part), "{part} is missing in {a}");
        }
        assert!(!a.contains("pflash") && !a.contains("xhci"), "{a}");
        assert!(a.contains("-device VGA") && a.contains("-device AC97,audiodev=sound"), "{a}");
    }

    #[test]
    fn a_generation_2_machine_gets_uefi() {
        let a = build(
            |c, _| {
                c.drives = vec![
                    Drive::new(DriveKind::Hard, Bus::Ide, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Hard, Bus::Ide, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Dvd, Bus::Usb, Some("Disks/a.img".into())),
                ];
                c.nics = vec![nic(1, true)];
                c.security.skip_windows_check = true;
            },
            &[Net::Nat],
            true,
        );
        for part in [
            "-machine q35,hpet=off",
            "socket,id=qmp,server=on,wait=off,path=/run/x -qmp chardev:qmp",
            "if=pflash,unit=0",
            "qemu-xhci,id=usb,p2=8,p3=8",
            "ide-hd,bus=ide.0,drive=drive0",
            "ide-hd,bus=ide.1,drive=drive1",
            "usb-storage,bus=usb.0,drive=drive2",
            "user,id=net0 -device e1000e",
            "socket,id=tpm,path=/run/x -tpmdev emulator,id=tpm0,chardev=tpm -device tpm-crb,tpmdev=tpm0",
            "id=setup,media=cdrom,format=raw,readonly=on,file=/run/x -device usb-storage,bus=usb.0,drive=setup",
        ] {
            assert!(a.contains(part), "{part} is missing in {a}");
        }
        assert!(!a.contains("drive=setup,removable=on,bootindex"), "nothing starts from the setup disc: {a}");
        assert_eq!(throttle(1, None)["iops"], 0);
        assert_eq!(throttle(1, Some(5))["iops_size"], 8192);
        let stats = json!([{"device": "drive0", "stats": {"rd_bytes": 1}}, {"device": "drive1", "stats": {"rd_bytes": 7}}]);
        assert_eq!([0, 1, 2].map(|d| bytes_read(&stats, d)), [Some(1), Some(7), None]);
    }

    #[test]
    fn windows_gets_the_large_screen_only_with_its_driver() {
        let screen = |arch: GuestArch, virtio: bool, audio: bool| {
            let a = build(
                |c, _| {
                    c.arch = arch;
                    c.display = Display { width: 1600, height: 1000, virtio, ..Display::default() };
                    c.nics = vec![nic(1, false)];
                    c.audio = audio;
                },
                &[Net::Nat],
                false,
            );
            let all: Vec<String> = a.split(" -").filter_map(|x| x.strip_prefix("device ")).map(Into::into).collect();
            all.into_iter().filter(|d| !d.starts_with("usb-") && !d.starts_with("qemu-xhci")).collect::<Vec<_>>()
        };
        let has = |all: &[String], what: &str| all.iter().any(|d| d == what || d.starts_with(&format!("{what},")));

        let (small, large) = (screen(GuestArch::Arm64, false, true), screen(GuestArch::Arm64, true, true));
        assert!(has(&small, "ramfb") && !has(&small, "virtio-gpu-pci"), "{small:?}");
        assert!(!has(&large, "ramfb") && large.contains(&"virtio-gpu-pci,xres=1600,yres=1000".to_owned()), "{large:?}");
        // Everything else keeps its slot, whatever is turned on or off.
        let without = |all: &[String], what: &[&str]| -> Vec<String> {
            all.iter().filter(|d| !what.iter().any(|w| d.starts_with(w))).cloned().collect()
        };
        let extra = ["ramfb", "virtio-gpu-pci", "intel-hda", "hda-output"];
        let silent = screen(GuestArch::Arm64, true, false);
        let rest = without(&small, &extra);
        assert!(rest.iter().any(|d| d.starts_with("virtio-net-pci")));
        assert_eq!(large[..rest.len()], rest[..]);
        assert_eq!(silent[..rest.len()], rest[..]);
        assert!(!has(&silent, "intel-hda") && has(&small, "intel-hda") && has(&small, "hda-output"));

        let (small, large) = (screen(GuestArch::X86_64, false, true), screen(GuestArch::X86_64, true, true));
        assert!(has(&small, "VGA") && has(&large, "virtio-vga") && !has(&large, "VGA"), "{large:?}");
        assert_eq!(small.iter().position(|d| d.starts_with("VGA")), large.iter().position(|d| d.starts_with("virtio-vga")));
    }

    #[test]
    fn old_and_new_versions_of_qemu_have_other_firmware_files() {
        let share = std::env::temp_dir().join(format!("boxolotl-firmware-{}", std::process::id()));
        std::fs::create_dir_all(&share).unwrap();
        let q = Install { bin: share.clone(), share: share.clone() };
        let put = |name: &str, size: usize| std::fs::write(share.join(name), vec![7; size]).unwrap();
        let vars = share.join("efi-vars.fd");
        let made = |f: Firmware| {
            let _ = std::fs::remove_file(&vars);
            f.prepare_variables(&vars).unwrap();
            std::fs::read(&vars).unwrap()
        };

        put("edk2-aarch64-code.fd", 64);
        let e = q.firmware(GuestArch::Arm64, false).unwrap_err();
        assert!(e.message.contains("missing"), "{}", e.message);
        put("edk2-arm-vars.fd", 10);
        assert_eq!(made(q.firmware(GuestArch::Arm64, false).unwrap()), vec![7; 10], "before 11.2");
        put("edk2-aarch64-vars.fd", 20);
        assert_eq!(made(q.firmware(GuestArch::Arm64, false).unwrap()), vec![7; 20], "since 11.2");

        // The sizes of the firmware for PCs: 4 MB, of which 528 KB are variables.
        put("edk2-x86_64-code.fd", 0x37_C000);
        let pc = || q.firmware(GuestArch::X86_64, false).unwrap();
        let good = made(pc());
        assert_eq!(good.len(), 0x8_4000);

        // The firmware adds its first header to a file without any, and stops.
        let mut blank = vec![0xFF; 0x8_4000];
        for headers in [0, VOLUME_HEADER] {
            blank[..headers].copy_from_slice(&good[..headers]);
            std::fs::write(&vars, &blank).unwrap();
            pc().prepare_variables(&vars).unwrap();
            assert!(std::fs::read(&vars).unwrap() == good, "{headers}");
        }
        // What a machine has stored stays.
        let mut used = good;
        used[0x64] = 0xAA;
        std::fs::write(&vars, &used).unwrap();
        pc().prepare_variables(&vars).unwrap();
        assert!(std::fs::read(&vars).unwrap() == used);

        put("edk2-x86_64-code.fd", 0x37_D000);
        std::fs::remove_file(&vars).unwrap();
        assert!(pc().prepare_variables(&vars).unwrap_err().message.contains("unknown size"));
        std::fs::remove_dir_all(&share).unwrap();
    }

    /// Compared with the file that came with QEMU up to 11.1.
    #[test]
    fn an_empty_store_has_what_the_firmware_checks() {
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        // The size, the firmware's checksum, and the length of the variables.
        for (size, sum, length) in [(0x2_0000, 0xF919, 0xDFB8), (0x8_4000, 0xB8AF, 0x3_FFB8)] {
            let b = empty_variables(size);
            assert_eq!((b.len(), word(&b, 0x20) as usize), (size, size));
            assert_eq!(word(&b, 0x30), sum << 16 | 0x48);
            assert_eq!(word(&b, 0x58), length);
            let notes = length as usize + 0x1048;
            assert_eq!((word(&b, notes), word(&b, notes + 0x14)), (0x9E58_292B, 0xFFFF_FFFE));
            assert!(b[0x64..notes].iter().chain(&b[notes + 0x20..]).all(|b| *b == 0xFF));
            assert!(!is_blank(&b));
        }
        let sum: String = Sha256::digest(empty_variables(0x8_4000)).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(sum, "5d2ac383371b408398accee7ec27c8c09ea5b74a0de0ceea6513388b15be5d1e", "edk2-i386-vars.fd");
    }
}

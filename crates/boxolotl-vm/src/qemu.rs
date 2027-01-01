//! Starts QEMU and looks after it.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use crate::engine::{Engine, KEY_PACE, Link, Notify, Patience, Stopped, Usage, serial_socket};
use crate::nbd::{self, Disk, Served};
use crate::picture::{Picture, thumbnail};
use crate::rfb;
use boxolotl_core::disk::Format;
use boxolotl_core::drives::UsbDrive;
use boxolotl_core::ipc::{Clipboard, DrivePort};
use boxolotl_core::manager::boot;
use boxolotl_core::model::*;
use boxolotl_core::net::daemon::{Port, plug};
use boxolotl_core::qemu::{self, Install, Net, Qmp, Runtime};
use boxolotl_core::store::{Paths, VmDir};
use boxolotl_core::typing::{Layout, qcode};
use boxolotl_core::{Error, Result, windows};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Measures one process.
#[derive(Default)]
pub struct Meter(Option<System>);

impl Meter {
    pub fn read(&mut self, pid: u32, processors: u32) -> Usage {
        if self.0.is_none() {
            self.0 = System::new().ok();
        }
        let Some(s) = &mut self.0 else { return Usage::default() };
        let id = Pid::from_u32(pid);
        s.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[id]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        s.process(id).map_or_else(Usage::default, |p| Usage {
            cpu: Some((p.cpu_usage() / processors.max(1) as f32).min(100.0)),
            memory_mib: Some(p.memory() >> 20),
        })
    }

    pub fn named(name: &str) -> Vec<u32> {
        let Ok(mut s) = System::new() else { return Vec::new() };
        s.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        s.processes().values().filter(|p| p.name().to_string_lossy().starts_with(name)).map(|p| p.pid().as_u32()).collect()
    }
}

/// Lets a machine step back when this Mac has a lot to do. Going back up is not
/// possible for a normal user, so a higher weight waits for the next start.
pub fn set_weight(pid: u32, p: &Processor) -> Result<()> {
    // SAFETY: takes any number.
    let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as _, p.niceness()) };
    if r == 0 { Ok(()) } else { Err(Error::io("The processor weight was not changed", std::io::Error::last_os_error())) }
}

/// Changes the rules of adapters that are plugged into our own switches.
pub fn apply_policies(ports: &HashMap<uuid::Uuid, Port>, old: &VmConfig, new: &VmConfig) -> Result<()> {
    for n in &new.nics {
        let before = old.nics.iter().find(|o| o.id == n.id).map(|o| &o.policy);
        if let Some(p) = ports.get(&n.id)
            && before != Some(&n.policy)
        {
            p.set_policy(&n.policy)?;
        }
    }
    Ok(())
}

/// QEMU's control channel while it runs.
type Control = Arc<Mutex<Option<Line>>>;

/// QEMU hangs up when something is wrong with what it got, and then waits for the
/// next call. Without one, nobody could even shut the machine down.
struct Line {
    socket: PathBuf,
    qmp: Option<Qmp<UnixStream>>,
}

/// Whether the other end has hung up. macOS does not always say so to somebody who
/// writes, and then a command would seem to have arrived.
fn has_ended(link: &UnixStream) -> bool {
    let mut b = 0u8;
    // SAFETY: there is room for the one byte, which stays in the socket.
    let n = unsafe { libc::recv(link.as_raw_fd(), (&raw mut b).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    n == 0 || n < 0 && !matches!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

impl Line {
    fn open(&mut self) -> Result<&mut Qmp<UnixStream>> {
        if self.qmp.as_ref().is_some_and(|q| has_ended(q.socket())) {
            eprintln!("QEMU has hung up, so there is a new connection.");
            self.qmp = None;
        }
        if self.qmp.is_none() {
            let link = UnixStream::connect(&self.socket)
                .map_err(|e| Error::new("qemu", format!("Boxolotl lost its connection to QEMU and cannot get it back. {e}")))?;
            self.qmp = Some(Qmp::new(link.try_clone()?, link)?);
        }
        Ok(self.qmp.as_mut().expect("made above"))
    }

    fn run<T>(&mut self, f: impl Fn(&mut Qmp<UnixStream>) -> Result<T>) -> Result<T> {
        let mut r = f(self.open()?);
        if r.as_ref().is_err_and(|e| e.code == "not_sent") {
            eprintln!("The connection to QEMU was gone, so there is a new one.");
            self.qmp = None;
            r = f(self.open()?);
        }
        // Nobody knows whether an answer is still to come, which the next command
        // would take for its own.
        if r.as_ref().is_err_and(|e| e.code != "qemu") {
            self.qmp = None;
        }
        r
    }
}

fn run<T>(qmp: &Control, f: impl Fn(&mut Qmp<UnixStream>) -> Result<T>) -> Result<T> {
    qmp.lock().unwrap().as_mut().ok_or_else(|| Error::state("The machine is not running."))?.run(f)
}

fn ask(qmp: &Control, name: &str, arguments: Value) -> Result<Value> {
    run(qmp, |q| q.execute(name, arguments.clone()))
}

/// Asks QEMU for a connection to the machine's screen. It takes our end of a pair
/// as another viewer, and needs no password, because only this program can pass
/// it on.
fn dial(qmp: &Control) -> Result<UnixStream> {
    let (ours, theirs) = UnixStream::pair()?;
    rfb::make_room([&ours, &theirs]);
    run(qmp, |q| {
        q.give("screen", theirs.as_fd())?;
        q.execute("add_client", json!({"protocol": "vnc", "fdname": "screen", "skipauth": true}))
    })?;
    // Our copy of QEMU's end goes now. With it, a connection that QEMU closes
    // would seem alive.
    Ok(ours)
}

/// Windows' installer waits five seconds for a key and gives up otherwise,
/// usually before the machine's screen is open. So this presses Enter until the
/// installer loads, which reads far more than all that comes before it.
fn start_installer(qmp: Control, ended: Arc<AtomicBool>, drive: usize) {
    const LOADING: u64 = 16 << 20;
    std::thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(60);
        let mut before = None;
        while Instant::now() < limit && !ended.load(Ordering::Acquire) {
            let Ok(stats) = ask(&qmp, "query-blockstats", Value::Null) else { return };
            let read = qemu::bytes_read(&stats, drive).unwrap_or(0);
            if read.saturating_sub(*before.get_or_insert(read)) > LOADING {
                return;
            }
            let enter = json!({"keys": [{"type": "qcode", "data": "ret"}]});
            if ask(&qmp, "send-key", enter).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

pub struct Qemu {
    config: VmConfig,
    dir: VmDir,
    paths: Paths,
    install: Install,
    notify: Notify,
    qmp: Control,
    pid: AtomicU32,
    /// QEMU is gone and its exit was collected.
    ended: Arc<AtomicBool>,
    /// Set before we end QEMU ourselves.
    leaving: Arc<AtomicBool>,
    vnc: AtomicU32,
    meter: Mutex<Meter>,
    /// Adapters plugged into our own switches. Dropping one unplugs it.
    ports: Mutex<HashMap<uuid::Uuid, Port>>,
    /// The USB drives of this Mac that the machine has.
    drives: Arc<Mutex<HashMap<String, Served>>>,
}

impl Qemu {
    pub fn new(c: &VmConfig, dir: &VmDir, paths: &Paths, notify: Notify) -> Result<Self> {
        let install = Install::find(paths.settings()?.qemu_path.as_deref()).ok_or_else(|| {
            Error::not_found("This machine needs QEMU, which is not installed. Run \"brew install qemu\" in Terminal.")
        })?;
        let program = install.program(c.arch);
        if !program.is_file() {
            return Err(Error::not_found(format!("{} is missing. Install QEMU again.", program.display())));
        }
        Ok(Self {
            config: c.clone(),
            dir: dir.clone(),
            paths: paths.clone(),
            install,
            notify,
            qmp: Control::default(),
            pid: AtomicU32::new(0),
            ended: Arc::default(),
            leaving: Arc::default(),
            vnc: AtomicU32::new(0),
            meter: Mutex::default(),
            ports: Mutex::default(),
            drives: Arc::default(),
        })
    }

    fn socket(&self, kind: char) -> PathBuf {
        self.paths.run_dir().join(format!("{kind}-{}.sock", &self.config.id.simple().to_string()[..12]))
    }

    fn command(&self, name: &str, arguments: Value) -> Result<Value> {
        ask(&self.qmp, name, arguments)
    }

    /// Lets QEMU, but not the guest yet, have a drive of this Mac. Also gives the
    /// device for the guest.
    fn offer(&self, d: &UsbDrive, file: File, read_only: bool) -> Result<(Served, Value)> {
        let socket = self.socket('u').with_extension(&d.id);
        let (source, device) = qemu::usb_drive(&d.id, &socket, read_only, d.sector);
        let disk = Disk { file, size: d.size, sector: d.sector, read_only };
        let served = nbd::serve(&socket, self.pid.load(Ordering::Relaxed), disk)?;
        self.command("blockdev-add", source)?;
        Ok((served, device))
    }

    /// Tells the guest that its monitor now has this size.
    fn resize(&self, d: &Display) -> Result<()> {
        let size = |n: u32| u16::try_from(n).map_err(|_| Error::invalid("The screen is too large."));
        let (width, height) = (size(d.width)?, size(d.height)?);
        let link = dial(&self.qmp)?;
        link.set_read_timeout(Some(Duration::from_secs(5)))?;
        link.set_write_timeout(Some(Duration::from_secs(5)))?;
        rfb::resize(&link, width, height)
    }

    /// Helps Windows' installer over its first question, if one starts now.
    fn press_any_key(&self) {
        if self.config.guest == GuestOs::Windows
            && self.config.boot == Boot::Efi
            && let Some(drive) = boot::installer_drive(&self.dir, &self.config)
        {
            start_installer(self.qmp.clone(), self.ended.clone(), drive);
        }
    }

    /// The disc from [`boxolotl_core::windows`], made again for every start.
    fn setup_disc(&self) -> Result<Option<PathBuf>> {
        let c = &self.config;
        if !c.windows_disc() {
            return Ok(None);
        }
        let disc = self.dir.firmware().join("windows-setup.iso");
        std::fs::write(&disc, windows::disc(c.arch, c.security.skip_windows_check))?;
        Ok(Some(disc))
    }

    fn start_tpm(&self) -> Result<Option<(PathBuf, &'static str)>> {
        if !self.config.security.tpm {
            return Ok(None);
        }
        let arch = self.config.arch;
        let device = qemu::tpm_device(&self.install.program(arch), arch).ok_or_else(|| {
            Error::unsupported(
                "This version of QEMU has no TPM that works for ARM machines. Turn off the TPM in the machine's \
                 settings under Security.",
            )
        })?;
        let program = self.install.swtpm().ok_or_else(|| {
            Error::not_found("This machine has a TPM, which needs swtpm. Run \"brew install swtpm\" in Terminal.")
        })?;
        let state = self.dir.firmware().join("tpm");
        std::fs::create_dir_all(&state)?;
        let sock = self.socket('t');
        let _ = std::fs::remove_file(&sock);
        let arg = |k: &str, p: &Path| {
            let s = p.to_string_lossy();
            // swtpm has no way to write a comma in a path.
            if s.contains(',') { Err(Error::invalid("A machine with a TPM cannot have a comma in its folder name.")) } else { Ok(format!("{k}{s}")) }
        };
        let mut c = Command::new(program)
            .args(["socket", "--tpm2", "--terminate", "--tpmstate"])
            .arg(arg("dir=", &state)?)
            .arg("--ctrl")
            .arg(arg("type=unixio,path=", &sock)?)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| Error::io("The TPM did not start", e))?;
        std::thread::spawn(move || c.wait());
        if !wait_until(Duration::from_secs(5), || sock.exists()) {
            return Err(Error::new("tpm", "The TPM did not start."));
        }
        Ok(Some((sock, device)))
    }

    /// A worker that crashed leaves its QEMU behind. That one still writes to the
    /// machine's disks, so it has to go before another one starts.
    fn end_left_over(&self) -> Result<()> {
        let s = self.socket('q');
        let Ok(link) = UnixStream::connect(&s) else { return Ok(()) };
        link.set_read_timeout(Some(Duration::from_secs(5)))?;
        eprintln!("QEMU still runs from before, so it is turned off first.");
        let _ = Qmp::new(link.try_clone()?, link).and_then(|mut q| q.execute("quit", Value::Null));
        if wait_until(Duration::from_secs(10), || UnixStream::connect(&s).is_err()) {
            return Ok(());
        }
        Err(Error::new("qemu", "QEMU still runs from before and does not end. Restart this Mac, then start the machine again."))
    }

    fn launch(&self, incoming: Option<&Path>) -> Result<()> {
        self.end_left_over()?;
        let c = &self.config;
        std::fs::create_dir_all(self.dir.firmware())?;
        let firmware = if c.boot == Boot::Bios {
            None
        } else {
            let firmware = self.install.firmware(c.arch, c.security.secure_boot)?;
            let vars = self.dir.firmware().join("efi-vars.fd");
            firmware.prepare_variables(&vars)?;
            Some((firmware.code, vars))
        };
        let nets = self.plug()?;
        let (qmp, agent) = (self.socket('q'), self.socket('a'));
        let clipboard = c.clipboard_helper().then(|| self.socket('c'));
        for s in [&qmp, &agent].into_iter().chain(&clipboard) {
            let _ = std::fs::remove_file(s);
        }
        let serial = serial_socket(&self.paths, &self.dir, c)?;
        let tpm = self.start_tpm()?;
        let setup_disc = self.setup_disc()?;
        let vnc = (10..1000u16)
            .find(|n| TcpListener::bind(("127.0.0.1", 5900 + n)).is_ok())
            .ok_or_else(|| Error::new("vnc", "No port is free for the machine's screen."))?;
        self.vnc.store(vnc.into(), Ordering::Relaxed);
        let program = self.install.program(c.arch);
        let args = qemu::arguments(
            c,
            &self.dir,
            &Runtime {
                firmware: firmware.as_ref().map(|(c, v)| (c.as_path(), v.as_path())),
                qmp: &qmp,
                agent: &agent,
                clipboard: clipboard.as_deref(),
                serial: serial.as_deref(),
                tpm: tpm.as_ref().map(|(socket, device)| (socket.as_path(), *device)),
                setup_disc: setup_disc.as_deref(),
                vnc_display: vnc,
                accelerated: c.arch == GuestArch::host(),
                nets: &nets,
            },
        )?;
        let log = self.dir.0.join("qemu.log");
        let out = File::create(&log)?;
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
        if let Some(f) = incoming {
            cmd.arg("-incoming").arg(format!("file:{}", f.display()));
        }
        let sockets: Vec<i32> = nets.iter().filter_map(|n| if let Net::Switch(fd) = n { Some(*fd) } else { None }).collect();
        // SAFETY: only fcntl runs in the new process, which is allowed there. It
        // lets QEMU, and nobody else, keep the sockets.
        unsafe {
            cmd.pre_exec(move || {
                for fd in &sockets {
                    if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| Error::io("QEMU did not start", e))?;
        self.pid.store(child.id(), Ordering::Relaxed);
        if c.processor.niceness() > 0 {
            let _ = set_weight(child.id(), &c.processor);
        }
        self.leaving.store(false, Ordering::Relaxed);
        self.watch(child, log.clone());

        let mut link = None;
        wait_until(Duration::from_secs(15), || {
            link = UnixStream::connect(&qmp).ok();
            link.is_some() || self.ended.load(Ordering::Acquire)
        });
        let link = link.ok_or_else(|| Error::new("qemu", format!("QEMU did not start. {}", last_line(&log))))?;
        let first = Qmp::new(link.try_clone()?, link).map_err(|_| Error::new("qemu", format!("QEMU did not start. {}", last_line(&log))))?;
        *self.qmp.lock().unwrap() = Some(Line { socket: qmp, qmp: Some(first) });
        #[cfg(target_os = "macos")]
        if let Some(s) = clipboard
            && let Err(e) = crate::apple::share_clipboard(&s)
        {
            // The machine is fine without it.
            eprintln!("The clipboard is not shared: {e}");
        }
        if incoming.is_none() {
            self.press_any_key();
        }
        Ok(())
    }

    fn plug(&self) -> Result<Vec<Net>> {
        let all = self.paths.switches()?;
        let worker = boxolotl_core::ipc::worker()?;
        let mut ports = self.ports.lock().unwrap();
        ports.clear();
        self.config
            .nics
            .iter()
            .map(|n| {
                let Some(id) = n.switch else { return Ok(Net::Unplugged) };
                let s = all
                    .iter()
                    .find(|s| s.id == id)
                    .ok_or_else(|| Error::not_found(format!("The switch of \"{}\" no longer exists.", n.name)))?;
                if s.kind == SwitchKind::Nat {
                    return Ok(Net::Nat);
                }
                let port = plug(&self.paths, &worker, s, n.id, &n.mac, &n.policy)?;
                let fd = port.socket.as_raw_fd();
                ports.insert(n.id, port);
                Ok(Net::Switch(fd))
            })
            .collect()
    }

    /// Adapters without a switch have no cable.
    fn pull_cables(&self) {
        for name in qemu::unplugged(&self.config) {
            if let Err(e) = self.command("set_link", json!({"name": name, "up": false})) {
                // The machine is fine, only its driver may complain.
                eprintln!("The cable of {name} is still plugged in: {e}");
            }
        }
    }

    /// Collects QEMU's end and tells the supervisor about it.
    fn watch(&self, mut child: Child, log: PathBuf) {
        self.ended.store(false, Ordering::Release);
        let (leaving, notify, ended) = (self.leaving.clone(), self.notify.clone(), self.ended.clone());
        let drives = self.drives.clone();
        std::thread::spawn(move || {
            let ok = child.wait().is_ok_and(|s| s.success());
            ended.store(true, Ordering::Release);
            // The Mac gets them back as soon as somebody hears of the end.
            drives.lock().unwrap().clear();
            if !leaving.load(Ordering::Relaxed) {
                notify(if ok { Stopped::ByGuest } else { Stopped::Failed(last_line(&log)) });
            }
        });
    }

    fn status(&self) -> Result<String> {
        Ok(self.command("query-status", Value::Null)?["status"].as_str().unwrap_or("").to_owned())
    }
}

fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    f()
}

fn last_line(log: &Path) -> String {
    let s = std::fs::read_to_string(log).unwrap_or_default();
    s.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("QEMU gave no reason.").to_owned()
}

impl Engine for Qemu {
    fn start(&self, saved: Option<&Path>) -> Result<()> {
        let r = self.launch(saved).and_then(|()| {
            if saved.is_some() {
                // Loading memory happens in the background.
                let mut s = String::new();
                wait_until(Duration::from_secs(600), || {
                    s = self.status().unwrap_or_default();
                    s != "inmigrate"
                });
                if s.is_empty() || s == "inmigrate" {
                    return Err(Error::new("qemu", "The saved state could not be restored."));
                }
                // QEMU takes the state of the cables from the saved memory.
                self.pull_cables();
                if s != "running" {
                    self.command("cont", Value::Null)?;
                }
            } else {
                self.pull_cables();
            }
            Ok(())
        });
        r.inspect_err(|_| {
            let _ = self.turn_off();
        })
    }
    fn pause(&self) -> Result<()> {
        self.command("stop", Value::Null).map(drop)
    }
    fn resume(&self) -> Result<()> {
        self.command("cont", Value::Null).map(drop)
    }
    fn power_button(&self) -> Result<()> {
        self.command("system_powerdown", Value::Null).map(drop)
    }
    fn turn_off(&self) -> Result<()> {
        self.leaving.store(true, Ordering::Relaxed);
        let pid = self.pid.swap(0, Ordering::Relaxed);
        let _ = self.command("quit", Value::Null);
        *self.qmp.lock().unwrap() = None;
        if pid != 0 && !wait_until(Duration::from_secs(5), || self.ended.load(Ordering::Acquire)) {
            // SAFETY: our own child. It was not collected yet, so the number
            // cannot belong to another process.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            wait_until(Duration::from_secs(5), || self.ended.load(Ordering::Acquire));
        }
        self.ports.lock().unwrap().clear();
        self.drives.lock().unwrap().clear();
        for k in ['q', 'a', 'c', 't', 'p'] {
            let _ = std::fs::remove_file(self.socket(k));
        }
        Ok(())
    }
    fn reset(&self) -> Result<()> {
        self.command("system_reset", Value::Null)?;
        // Resetting a paused machine leaves it paused.
        self.command("cont", Value::Null)?;
        self.press_any_key();
        Ok(())
    }
    fn can_save(&self) -> Result<()> {
        if self.config.drives.iter().any(|d| d.kind == DriveKind::Hard && d.bus == Bus::Nvme) {
            return Err(Error::unsupported(
                "QEMU cannot save the memory of a machine with an NVMe disk. Shut it down instead, \
                 or change the disk to virtio once the guest has the driver.",
            ));
        }
        for d in &self.config.drives {
            if let Some(p) = &d.path
                && matches!(boxolotl_core::disk::inspect(&self.dir.resolve(p)?)?.format, Format::Vhd | Format::Vhdx)
            {
                return Err(Error::unsupported(
                    "QEMU cannot save the memory of a machine with a VHD or VHDX disk. Shut it down instead, or \
                     convert the disk to a raw one.",
                ));
            }
        }
        Ok(())
    }
    fn save(&self, to: &Path) -> Result<()> {
        let _ = std::fs::remove_file(to);
        self.command("migrate", json!({"uri": format!("file:{}", to.display())}))?;
        loop {
            let m = self.command("query-migrate", Value::Null)?;
            match m["status"].as_str() {
                Some("completed") => return Ok(()),
                Some("failed" | "cancelled") => {
                    let why = m["error-desc"].as_str().unwrap_or("QEMU gave no reason.");
                    return Err(Error::new("qemu", format!("The machine's memory could not be saved. {why}")));
                }
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
    fn connect(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let c = self.dir.load().unwrap_or_else(|_| self.config.clone());
            let qmp = self.qmp.clone();
            match crate::apple::show_qemu(&c, Arc::new(move || dial(&qmp))) {
                // Better another window than none.
                Err(e) if e.code != "wrong_state" => eprintln!("Opening Screen Sharing instead. {}", e.message),
                r => return r,
            }
        }
        self.screen_sharing()
    }
    fn screen_sharing(&self) -> Result<()> {
        // One password per opening. It stops working after a minute, but an
        // open window stays connected.
        let pass = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        self.command("set_password", json!({"protocol": "vnc", "password": pass, "connected": "keep"}))?;
        self.command("expire_password", json!({"protocol": "vnc", "time": "+60"}))?;
        let port = 5900 + self.vnc.load(Ordering::Relaxed);
        let ok = Command::new("/usr/bin/open")
            .arg(format!("vnc://:{pass}@127.0.0.1:{port}"))
            .status()
            .is_ok_and(|s| s.success());
        if ok { Ok(()) } else { Err(Error::new("vnc", "Screen Sharing could not be opened.")) }
    }
    /// Presses keys by their place, so the guest has to be set to an American
    /// keyboard.
    fn type_text(&self, text: &str) -> Result<()> {
        let strokes = Layout::us().strokes(text, false)?;
        #[cfg(target_os = "macos")]
        let _typing = crate::apple::begin_typing(|| self.connect())?;
        for s in strokes {
            #[cfg(target_os = "macos")]
            crate::apple::hands_off()?;
            for k in s.keys() {
                let key = json!({"type": "qcode", "data": qcode(k.code)});
                let press = json!({"type": "key", "data": {"down": k.down, "key": key}});
                self.command("input-send-event", json!({"events": [press]}))?;
                std::thread::sleep(KEY_PACE);
            }
        }
        Ok(())
    }
    fn set_memory(&self, mib: u64) -> Result<()> {
        self.command("balloon", json!({"value": mib << 20})).map(drop)
    }
    fn apply(&self, old: &VmConfig, new: &VmConfig) -> Result<()> {
        for (i, (a, b)) in old.drives.iter().zip(&new.drives).enumerate() {
            if a.max_iops != b.max_iops && b.path.is_some() {
                self.command("block_set_io_throttle", qemu::throttle(i, b.max_iops))?;
            }
        }
        apply_policies(&self.ports.lock().unwrap(), old, new)?;
        if (old.display.width, old.display.height) != (new.display.width, new.display.height) {
            self.resize(&new.display)?;
            #[cfg(target_os = "macos")]
            crate::apple::size_chosen(&new.display);
        }
        #[cfg(target_os = "macos")]
        if old.display.zoom != new.display.zoom {
            crate::apple::zoom_chosen(new.display.zoom);
        }
        match self.pid.load(Ordering::Relaxed) {
            pid if pid != 0 && old.processor.weight != new.processor.weight => set_weight(pid, &new.processor),
            _ => Ok(()),
        }
    }
    /// QEMU's own network has no address that this Mac could reach. But QEMU can
    /// open ports, also while the machine runs.
    fn forward(&self, place: usize, rule: &Forward, open: bool) -> Option<Result<()>> {
        let r = || {
            if open {
                // QEMU only says that it did not work, but not why.
                boxolotl_core::net::relay::check(rule)?;
            }
            let answer = self.command("human-monitor-command", json!({"command-line": qemu::forward(place, rule, open)}))?;
            match answer.as_str().unwrap_or("").trim() {
                e if open && !e.is_empty() => {
                    Err(Error::new("qemu", format!("Port {} of this Mac is closed. QEMU says: {e}", rule.mac_port)))
                }
                _ => Ok(()),
            }
        };
        Some(r())
    }
    fn picture(&self) -> Result<Picture> {
        let file = self.socket('p').with_extension("png");
        self.command("screendump", json!({"filename": file, "format": "png"}))?;
        thumbnail(&file)
    }
    fn usage(&self) -> Usage {
        match self.pid.load(Ordering::Relaxed) {
            0 => Usage::default(),
            pid => self.meter.lock().unwrap().read(pid, self.config.processor.count),
        }
    }
    fn clipboard(&self) -> Option<Clipboard> {
        if !self.config.clipboard_helper() {
            return None;
        }
        #[cfg(target_os = "macos")]
        return Some(crate::apple::clipboard_state());
        #[cfg(not(target_os = "macos"))]
        Some(Clipboard::Waiting)
    }
    /// The disc is always in the machine.
    fn insert_clipboard_disc(&self) -> Result<()> {
        if !self.config.windows_disc() {
            return Err(Error::unsupported(
                "Only Windows machines with UEFI can share their clipboard in QEMU. Here, Paste in the Edit menu types the text.",
            ));
        }
        if self.config.clipboard { Ok(()) } else { Err(crate::engine::clipboard_is_off()) }
    }
    fn drive_port(&self, _: &VmConfig) -> DrivePort {
        DrivePort::Ready
    }
    fn plug_drive(&self, d: &UsbDrive, file: File, read_only: bool) -> Result<()> {
        let (served, device) = self.offer(d, file, read_only)?;
        self.command("device_add", device).inspect_err(|_| {
            let _ = self.command("blockdev-del", json!({"node-name": format!("usb-{}", d.id)}));
        })?;
        self.drives.lock().unwrap().insert(d.id.clone(), served);
        Ok(())
    }
    fn has_drive(&self, id: &str) -> bool {
        self.drives.lock().unwrap().get(id).is_some_and(|s| !s.is_over())
    }
    fn unplug_drive(&self, id: &str) -> Result<()> {
        // Someone may try again after the first half has worked.
        if let Err(e) = self.command("device_del", json!({"id": format!("usb-{id}-device")}))
            && !e.message.contains("not found")
        {
            return Err(e);
        }
        // QEMU still writes what the machine has sent before.
        let mut r = Ok(Value::Null);
        wait_until(Duration::from_secs(10), || {
            r = self.command("blockdev-del", json!({"node-name": format!("usb-{id}")}));
            r.is_ok()
        });
        r?;
        // This closes the drive, which the Mac can have again after that.
        let served = self.drives.lock().unwrap().remove(id);
        drop(served);
        Ok(())
    }
    fn agent(&self) -> Option<Box<dyn Link>> {
        let s = self.socket('a');
        let s = UnixStream::connect(s).ok()?;
        s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
        Some(Box::new(AgentLink { socket: s, patience: Patience::default() }))
    }
}

struct AgentLink {
    socket: UnixStream,
    patience: Patience,
}
impl Read for AgentLink {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.patience.limit()))?;
        let r = self.socket.read(b);
        self.patience.note(r)
    }
}
impl Write for AgentLink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.socket.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

/// These tests run the engine with this program itself in place of QEMU.
#[cfg(test)]
mod tests {
    use super::*;
    use boxolotl_core::disk::{Progress, convert};
    use std::cell::Cell;
    use std::io::{BufRead, BufReader};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    const NEEDED: &str = "BOXOLOTL_FAKE_QEMU";

    /// Reads like QEMU, which also takes the open files that come with the data.
    struct Taking<'a>(&'a UnixStream, &'a Cell<Option<OwnedFd>>);
    impl Read for Taking<'_> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let mut part = libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: b.len() };
            let mut space = [0u64; 8];
            // SAFETY: the buffers live until the call is over, and a file that
            // came along belongs to nobody else.
            let n = unsafe {
                let mut m: libc::msghdr = std::mem::zeroed();
                m.msg_iov = &raw mut part;
                m.msg_iovlen = 1;
                m.msg_control = space.as_mut_ptr().cast();
                m.msg_controllen = size_of_val(&space) as _;
                let n = libc::recvmsg(self.0.as_raw_fd(), &raw mut m, 0);
                let head = libc::CMSG_FIRSTHDR(&raw const m);
                if n > 0 && !head.is_null() {
                    assert_eq!(((*head).cmsg_level, (*head).cmsg_type), (libc::SOL_SOCKET, libc::SCM_RIGHTS));
                    let file = libc::CMSG_DATA(head).cast::<libc::c_int>().read_unaligned();
                    self.1.set(Some(OwnedFd::from_raw_fd(file)));
                }
                n
            };
            usize::try_from(n).map_err(|_| io::Error::last_os_error())
        }
    }

    /// Speaks QEMU's language: notes its arguments and every command, and starts
    /// to load the installer after the third key. Other viewers may ask for
    /// another size of the screen.
    #[test]
    #[ignore = "only the other tests start this"]
    fn fake_qemu() {
        let Ok(notes) = std::env::var(NEEDED) else { return };
        let args = std::env::var("BOXOLOTL_FAKE_ARGS").unwrap();
        let socket = args.lines().find(|a| a.contains("id=qmp")).unwrap().split_once("path=").unwrap().1;
        let mut notes = File::create(notes).unwrap();
        writeln!(notes, "{args}").unwrap();
        let door = UnixListener::bind(socket).unwrap();
        let mut link = door.accept().unwrap().0;
        writeln!(link, "{}", json!({"QMP": {}})).unwrap();
        let (mut keys, mut drive) = (0, None);
        let (mut input, came) = (link.try_clone().unwrap(), Cell::new(None));
        let mut lines = BufReader::new(Taking(&input, &came)).lines();
        let mut gone = false;
        loop {
            let line = if std::mem::take(&mut gone) { None } else { lines.next() };
            let Some(Ok(line)) = line else {
                // The next worker can come, like with QEMU.
                door.set_nonblocking(true).unwrap();
                let mut next = None;
                wait_until(Duration::from_secs(5), || {
                    next = door.accept().ok();
                    next.is_some()
                });
                let Some((l, _)) = next else { return };
                l.set_nonblocking(false).unwrap();
                writeln!(notes, "> another").unwrap();
                link = l;
                writeln!(link, "{}", json!({"QMP": {}})).unwrap();
                input = link.try_clone().unwrap();
                lines = BufReader::new(Taking(&input, &came)).lines();
                continue;
            };
            let v: Value = serde_json::from_str(&line).unwrap();
            let name = v["execute"].as_str().unwrap();
            writeln!(notes, "> {name}").unwrap();
            keys += u32::from(name == "send-key");
            let read = if keys < 3 { 2 << 20 } else { 300 << 20 };
            let answer = match name {
                "query-blockstats" => json!([{"device": "drive1", "stats": {"rd_bytes": read}}]),
                "human-monitor-command" => {
                    let line = v["arguments"]["command-line"].as_str().unwrap();
                    writeln!(notes, ": {line}").unwrap();
                    json!(if line.ends_with("-:666") { "Could not set up host forwarding rule\r\n" } else { "" })
                }
                "blockdev-add" => {
                    writeln!(notes, ": {}", v["arguments"]).unwrap();
                    let mut c = nbd::client::Client::connect(Path::new(v["arguments"]["server"]["path"].as_str().unwrap())).unwrap();
                    let mut sector = c.read(0, 512).unwrap();
                    sector[..7].copy_from_slice(b"by QEMU");
                    writeln!(notes, ": {}", json!([c.size, c.write(0, &sector, false).unwrap()])).unwrap();
                    drive = Some(c);
                    json!({})
                }
                "query-status" => json!({"status": "running"}),
                "blockdev-del" | "device_add" | "device_del" | "set_link" => {
                    writeln!(notes, ": {}", v["arguments"]).unwrap();
                    if name == "blockdev-del" {
                        drive = None;
                    }
                    json!({})
                }
                // Hangs up like QEMU when it does not like an open file.
                "hang-up" => {
                    link.shutdown(std::net::Shutdown::Both).unwrap();
                    continue;
                }
                _ => json!({}),
            };
            writeln!(link, "{}", json!({"return": answer})).unwrap();
            if name == "add_client" {
                assert_eq!(v["arguments"], json!({"protocol": "vnc", "fdname": "screen", "skipauth": true}));
                let [w, h] = rfb::serve(came.take().unwrap().into(), 4);
                writeln!(notes, "> size {w} {h}").unwrap();
            }
            // On a Mac, others can still write to a connection that one end has
            // shut down. With only this half, it is the same everywhere.
            if name == "hang-up-later" {
                link.shutdown(std::net::Shutdown::Write).unwrap();
                writeln!(notes, "> gone").unwrap();
                gone = true;
            }
            if name == "quit" {
                drop(drive);
                return;
            }
        }
    }

    /// A folder like Homebrew's, with a machine that has an empty disk.
    struct Place(PathBuf);
    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Place {
        fn new(name: &str) -> Self {
            // The paths of sockets have to be short.
            let root = std::env::temp_dir().join(format!("bxq-{name}-{}", std::process::id()));
            let (bin, share) = (root.join("bin"), root.join("share/qemu"));
            for d in [&bin, &share, &root.join("vm/Disks"), &root.join("vm/firmware")] {
                std::fs::create_dir_all(d).unwrap();
            }
            let me = std::env::current_exe().unwrap();
            let program = bin.join("qemu-system-aarch64");
            let script = format!(
                "#!/bin/sh\ncase \"$*\" in *help*) echo 'name \"tpm-tis-device\"'; exit;; esac\n\
                 BOXOLOTL_FAKE_ARGS=$(printf '%s\\n' \"$@\") {NEEDED}='{}' \
                 exec '{}' --ignored --exact qemu::tests::fake_qemu\n",
                root.join("notes").display(),
                me.display()
            );
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            for f in ["edk2-aarch64-code.fd", "edk2-aarch64-vars.fd"] {
                std::fs::write(share.join(f), f).unwrap();
            }
            for f in ["vm/Disks/a.img", "windows.iso"] {
                std::fs::write(root.join(f), vec![0; 1 << 20]).unwrap();
            }
            Self(root)
        }

        fn config(&self, change: impl FnOnce(&mut VmConfig)) -> VmConfig {
            let mut c: VmConfig = serde_json::from_value(json!({
                "version": 1, "id": uuid::Uuid::new_v4(), "name": "W", "created_ms": 1, "guest": "windows",
                "engine": "qemu", "arch": "arm64", "boot": {"kind": "efi"},
            }))
            .unwrap();
            c.drives = vec![
                Drive::new(DriveKind::Hard, Bus::Nvme, Some("Disks/a.img".into())),
                Drive::new(DriveKind::Dvd, Bus::Usb, Some(self.0.join("windows.iso"))),
            ];
            c.security.skip_windows_check = true;
            change(&mut c);
            c.validate().unwrap();
            c
        }

        fn engine(&self, change: impl FnOnce(&mut VmConfig)) -> Qemu {
            let c = self.config(change);
            let paths = Paths::at(self.0.join("data"));
            std::fs::create_dir_all(paths.run_dir()).unwrap();
            let settings = paths.settings_file();
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(settings, json!({"qemu_path": self.0}).to_string()).unwrap();
            Qemu::new(&c, &VmDir(self.0.join("vm")), &paths, Arc::new(|_| {})).unwrap()
        }

        fn notes(&self) -> String {
            std::fs::read_to_string(self.0.join("notes")).unwrap_or_default()
        }
        fn count(&self, command: &str) -> usize {
            self.notes().lines().filter(|l| *l == format!("> {command}")).count()
        }
    }

    #[test]
    fn windows_setup_starts_without_anybody_at_the_keyboard() {
        let p = Place::new("setup");
        let q = p.engine(|_| {});
        q.start(None).unwrap();
        assert!(wait_until(Duration::from_secs(20), || p.count("query-blockstats") >= 4), "{}", p.notes());
        // The installer loads now, and more keys could answer its questions.
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!((p.count("send-key"), p.count("query-blockstats")), (3, 4), "{}", p.notes());
        let firmware = p.0.join("vm/firmware");
        assert_eq!(std::fs::read(firmware.join("efi-vars.fd")).unwrap(), b"edk2-aarch64-vars.fd");
        let disc = firmware.join("windows-setup.iso");
        assert_eq!(std::fs::read(&disc).unwrap(), windows::disc(GuestArch::Arm64, true));
        assert!(p.notes().contains(&format!("readonly=on,file={}", disc.display())), "{}", p.notes());
        q.turn_off().unwrap();
    }

    #[test]
    fn ports_open_and_close_while_the_machine_runs() {
        let place = Place::new("ports");
        let q = place.engine(|_| {});
        q.start(None).unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let free = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let rule = |mac_port, port| Forward { protocol: Protocol::Tcp, mac_port, port, local_only: true };
        // A program that another test starts right now holds on to the port for a
        // moment, like to everything else that is open here.
        assert!(wait_until(Duration::from_secs(5), || q.forward(1, &rule(free, 22), true).unwrap().is_ok()));
        q.forward(1, &rule(free, 22), false).unwrap().unwrap();
        let used = taken.local_addr().unwrap().port();
        assert_eq!(q.forward(0, &rule(used, 22), true).unwrap().unwrap_err().code, "port_in_use");
        let e = q.forward(0, &rule(free, 666), true).unwrap().unwrap_err();
        assert!(e.message.ends_with("QEMU says: Could not set up host forwarding rule"), "{}", e.message);
        let lines: Vec<String> = place.notes().lines().filter_map(|l| Some(l.strip_prefix(": ")?.to_owned())).collect();
        assert_eq!(
            lines,
            [
                format!("hostfwd_add net1 tcp:127.0.0.1:{free}-:22"),
                format!("hostfwd_remove net1 tcp:127.0.0.1:{free}"),
                format!("hostfwd_add net0 tcp:127.0.0.1:{free}-:666"),
            ]
        );
        q.turn_off().unwrap();
    }

    #[test]
    fn usb_drives_come_and_go() {
        let place = Place::new("usb");
        let q = place.engine(|_| {});
        q.start(None).unwrap();
        let stick = place.0.join("stick");
        std::fs::write(&stick, vec![0; 4096]).unwrap();
        let d = UsbDrive { id: "disk4".into(), name: "Stick".into(), size: 4096, sector: 512, volumes: Vec::new(), locked: false };
        let open = |write| File::options().read(true).write(write).open(&stick).unwrap();
        q.plug_drive(&d, open(true), false).unwrap();
        assert_eq!(std::fs::read(&stick).unwrap()[..8], *b"by QEMU\0");
        assert!(q.has_drive("disk4") && !q.has_drive("disk5"));
        q.unplug_drive("disk4").unwrap();
        assert!(!q.has_drive("disk4"));
        q.plug_drive(&d, open(false), true).unwrap();
        q.turn_off().unwrap();
        assert!(!q.has_drive("disk4"));
        let lines: Vec<Value> =
            place.notes().lines().filter_map(|l| l.strip_prefix(": ")).map(|l| serde_json::from_str(l).unwrap()).collect();
        let socket = q.socket('u').with_extension("disk4");
        assert!(!socket.exists());
        let source = |read_only: bool| {
            json!({
                "driver": "nbd", "node-name": "usb-disk4", "server": {"type": "unix", "path": socket},
                "read-only": read_only,
            })
        };
        let device = json!({
            "driver": "usb-storage", "id": "usb-disk4-device", "bus": "usb.0", "drive": "usb-disk4", "removable": true,
            "logical_block_size": 512, "physical_block_size": 512,
        });
        let expected = [
            source(false),
            json!([4096, 0]),
            device.clone(),
            json!({"id": "usb-disk4-device"}),
            json!({"node-name": "usb-disk4"}),
            source(true),
            // It is not allowed to write.
            json!([4096, 1]),
            device,
        ];
        assert_eq!(lines, expected, "{}", place.notes());
    }

    #[test]
    fn a_machine_still_listens_after_qemu_hung_up() {
        let place = Place::new("line");
        let q = place.engine(|c| {
            c.guest = GuestOs::Linux;
            c.security.skip_windows_check = false;
        });
        q.start(None).unwrap();
        // It got the command, so only the next one may come again.
        assert_eq!(q.command("hang-up", Value::Null).unwrap_err().code, "closed");
        q.pause().unwrap();
        // This one never arrived, so nobody has to see that.
        q.command("hang-up-later", Value::Null).unwrap();
        assert!(wait_until(Duration::from_secs(5), || place.count("gone") == 1));
        q.power_button().unwrap();
        q.turn_off().unwrap();
        let (_, heard) = place.notes().split_once("> hang-up\n").map(|(a, b)| (a.to_owned(), b.to_owned())).unwrap();
        assert_eq!(
            heard,
            "> another\n> qmp_capabilities\n> stop\n> hang-up-later\n> gone\n> another\n> qmp_capabilities\n> system_powerdown\n> quit\n"
        );
        assert!(q.pause().is_err());
    }

    /// A disk that lives in memory. For macOS it is a whole disk like a stick.
    struct Memory(PathBuf);
    impl Memory {
        const SIZE: u64 = 32 << 20;
        #[cfg_attr(target_os = "macos", allow(unused_variables))]
        fn new(place: &Place) -> Self {
            #[cfg(target_os = "macos")]
            {
                let sectors = format!("ram://{}", Self::SIZE / 512);
                let out = Command::new("/usr/bin/hdiutil").args(["attach", "-nomount", &sectors]).output().unwrap();
                let name = String::from_utf8(out.stdout).unwrap();
                Self(name.trim().replace("/dev/", "/dev/r").into())
            }
            #[cfg(not(target_os = "macos"))]
            {
                let path = place.0.join("memory");
                File::create(&path).unwrap().set_len(Self::SIZE).unwrap();
                Self(path)
            }
        }
        fn open(&self) -> File {
            File::options().read(true).write(true).open(&self.0).unwrap()
        }
        fn sector(&self, place: u64) -> Vec<u8> {
            use std::os::unix::fs::FileExt;
            let mut b = vec![0; 512];
            self.open().read_exact_at(&mut b, place).unwrap();
            b
        }
    }
    impl Drop for Memory {
        fn drop(&mut self) {
            #[cfg(target_os = "macos")]
            let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-force", &self.0.to_string_lossy().replace("/dev/r", "/dev/")]).status();
        }
    }

    /// The pretend QEMU cannot know what the real one makes of a whole disk.
    #[test]
    #[ignore = "needs a real QEMU in BOXOLOTL_REAL_QEMU, which GitHub's Mac has"]
    fn a_real_qemu_takes_a_whole_disk() {
        use std::os::unix::fs::FileExt;
        let program = std::env::var("BOXOLOTL_REAL_QEMU").expect("the path of qemu-system-aarch64");
        let place = Place::new("real");
        let q = place.engine(|_| {});
        let (socket, said) = (q.socket('q'), place.0.join("said"));
        let out = File::create(&said).unwrap();
        // The machine itself never runs.
        let mut child = Command::new(program)
            .args(["-M", "virt,accel=tcg", "-cpu", "cortex-a72", "-S", "-display", "none", "-nodefaults", "-no-user-config"])
            .args(["-device", "qemu-xhci,id=usb,p2=8,p3=8", "-qmp", "chardev:qmp", "-chardev"])
            .arg(format!("socket,id=qmp,server=on,wait=off,path={}", socket.display()))
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        q.pid.store(child.id(), Ordering::Relaxed);
        *q.qmp.lock().unwrap() = Some(Line { socket: socket.clone(), qmp: None });
        assert!(wait_until(Duration::from_secs(30), || q.status().is_ok()), "{}", std::fs::read_to_string(&said).unwrap());

        // Handing it over does not work on a Mac. Whatever QEMU says to that, it
        // still has to take the next command.
        let memory = Memory::new(&place);
        let file = memory.open();
        eprintln!("QEMU gets the open disk: {:?}", run(&q.qmp, |m| m.give("disk", file.as_fd())));
        assert_eq!(q.status().unwrap(), "prelaunch");

        file.write_all_at(&[0x33; 1 << 20], 1 << 20).unwrap();
        let d = UsbDrive { id: "disk4".into(), name: "Stick".into(), size: Memory::SIZE, sector: 512, volumes: Vec::new(), locked: false };
        let human = |line: &str| q.command("human-monitor-command", json!({"command-line": line})).unwrap().as_str().unwrap().to_owned();
        let (served, _) = q.offer(&d, memory.open(), false).unwrap();
        for work in ["read -P 0x33 1M 1M", "write -P 0x5a 2M 9M", "flush", "write -P 0x5b 33553920 512", "read -P 0x5a 4M 512"] {
            human(&format!("qemu-io usb-disk4 \"{work}\""));
        }
        q.command("blockdev-del", json!({"node-name": "usb-disk4"})).unwrap();
        assert!(wait_until(Duration::from_secs(5), || served.is_over()));
        for (at, byte) in [(1 << 20, 0x33), (2 << 20, 0x5a), ((11 << 20) - 512, 0x5a), (11 << 20, 0), (Memory::SIZE - 512, 0x5b)] {
            assert_eq!(memory.sector(at), [byte; 512], "at {at}");
        }

        // In the machine, twice, as somebody could do it with a stick.
        for read_only in [false, true] {
            q.plug_drive(&d, memory.open(), read_only).unwrap();
            assert!(human("info usb").contains("QEMU USB"), "{}", human("info usb"));
            assert!(q.has_drive("disk4"));
            q.unplug_drive("disk4").unwrap();
            assert!(!human("info usb").contains("QEMU USB"));
        }
        // QEMU ends while the machine has it.
        q.plug_drive(&d, memory.open(), false).unwrap();
        q.command("quit", Value::Null).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(wait_until(Duration::from_secs(5), || !q.has_drive("disk4")));
        let said = std::fs::read_to_string(&said).unwrap();
        eprintln!("{said}");
        assert!(!said.contains("failed") && said.contains("read 1048576/1048576"), "{said}");
    }

    /// What the next QEMU will not take any more, this one calls deprecated.
    #[test]
    #[ignore = "needs a real QEMU in BOXOLOTL_REAL_QEMU, which GitHub's Mac has"]
    fn a_real_qemu_takes_every_kind_of_machine() {
        let program = PathBuf::from(std::env::var("BOXOLOTL_REAL_QEMU").expect("the path of qemu-system-aarch64"));
        let install = Install::find(program.parent()).unwrap();
        let place = Place::new("kinds");
        let (dir, disc) = (VmDir(place.0.join("vm")), place.0.join("windows.iso"));
        std::fs::write(dir.disks().join("floppy.img"), vec![0; 1440 << 10]).unwrap();
        for (name, format) in [("b.vhdx", Format::Vhdx), ("b.vhd", Format::Vhd)] {
            let mut progress = Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} };
            convert(&dir.disks().join("a.img"), &dir.disks().join(name), format, &mut progress).unwrap();
        }
        let image = Command::new(install.bin.join("qemu-img"))
            .args(["create", "-q", "-f", "qcow2"])
            .arg(dir.disks().join("b.qcow2"))
            .arg("16M")
            .status();
        assert!(image.unwrap().success());
        type Change = fn(&mut VmConfig);
        let kinds: [(&str, Change); 5] = [
            ("Windows", |c| c.display.virtio = true),
            ("Linux", |c| {
                c.guest = GuestOs::Linux;
                c.security.skip_windows_check = false;
                c.drives = vec![
                    Drive::new(DriveKind::Hard, Bus::Virtio, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Hard, Bus::Usb, Some("Disks/b.vhdx".into())),
                    Drive::new(DriveKind::Hard, Bus::Nvme, Some("Disks/b.vhd".into())),
                    Drive::new(DriveKind::Hard, Bus::Virtio, Some("Disks/b.qcow2".into())),
                    Drive::new(DriveKind::Dvd, Bus::Usb, None),
                ];
                c.drives[0].durability = Durability::None;
                c.drives[0].max_iops = Some(300);
                c.serial = Some(SerialPort::File { path: "serial.log".into() });
            }),
            ("Windows on Intel", |c| {
                c.arch = GuestArch::X86_64;
                c.security.secure_boot = true;
                c.drives[0].bus = Bus::Ide;
                c.drives.push(Drive::new(DriveKind::Dvd, Bus::Ide, None));
                c.nics[0].legacy = true;
            }),
            ("Linux on Intel", |c| {
                c.guest = GuestOs::Linux;
                c.arch = GuestArch::X86_64;
                c.security.skip_windows_check = false;
            }),
            ("An old PC", |c| {
                c.arch = GuestArch::X86_64;
                c.boot = Boot::Bios;
                c.security.skip_windows_check = false;
                c.drives = vec![
                    Drive::new(DriveKind::Hard, Bus::Ide, Some("Disks/a.img".into())),
                    Drive::new(DriveKind::Floppy, Bus::Ide, Some("Disks/floppy.img".into())),
                    Drive::new(DriveKind::Dvd, Bus::Ide, None),
                ];
                c.nics[0].legacy = true;
                c.serial = Some(SerialPort::Socket { path: "serial.sock".into() });
            }),
        ];
        let printed = dir.0.join("serial.log");
        std::fs::write(&printed, "before").unwrap();
        let mut wrong = Vec::new();
        for (kind, change) in kinds {
            let c = place.config(|c| {
                c.nics = vec![Nic {
                    id: uuid::Uuid::new_v4(),
                    name: "n".into(),
                    switch: None,
                    mac: "52:54:00:00:00:01".into(),
                    legacy: false,
                    policy: PortPolicy::default(),
                    forwards: Vec::new(),
                }];
                change(c);
            });
            let vars = place.0.join("vars");
            let firmware = (c.boot != Boot::Bios).then(|| install.firmware(c.arch, c.security.secure_boot).unwrap());
            if let Some(f) = &firmware {
                let _ = std::fs::remove_file(&vars);
                f.prepare_variables(&vars).unwrap();
            }
            let [qmp, agent, clipboard, serial] = ["q", "a", "c", "s"].map(|s| place.0.join(s));
            let args = qemu::arguments(
                &c,
                &dir,
                &Runtime {
                    firmware: firmware.as_ref().map(|f| (f.code.as_path(), vars.as_path())),
                    qmp: &qmp,
                    agent: &agent,
                    clipboard: c.clipboard_helper().then_some(clipboard.as_path()),
                    serial: Some(&serial),
                    tpm: None,
                    setup_disc: c.security.skip_windows_check.then_some(disc.as_path()),
                    vnc_display: (10..1000).find(|n| TcpListener::bind(("127.0.0.1", 5900 + n)).is_ok()).unwrap(),
                    accelerated: false,
                    nets: &[if kind == "Linux on Intel" { Net::Unplugged } else { Net::Nat }],
                },
            )
            .unwrap();
            let said = place.0.join("said");
            let out = File::create(&said).unwrap();
            let read = || std::fs::read_to_string(&said).unwrap();
            // The machine itself never runs.
            let mut cmd = Command::new(install.program(c.arch));
            cmd.args(args).arg("-S").stdin(Stdio::null()).stdout(out.try_clone().unwrap()).stderr(out);
            let mut child = cmd.spawn().unwrap();
            let mut link = None;
            wait_until(Duration::from_secs(30), || {
                link = UnixStream::connect(&qmp).ok();
                link.is_some() || child.try_wait().unwrap().is_some()
            });
            let Some(link) = link else {
                let _ = child.kill();
                wrong.push(format!("{kind}: {}", read()));
                continue;
            };
            let mut m = Qmp::new(link.try_clone().unwrap(), link).unwrap();
            assert_eq!(m.execute("query-status", Value::Null).unwrap()["status"], "prelaunch", "{kind}");
            for name in qemu::unplugged(&c) {
                m.execute("set_link", json!({"name": name, "up": false})).unwrap();
            }
            if matches!(c.serial, Some(SerialPort::Socket { .. })) {
                UnixStream::connect(&serial).unwrap();
            }
            m.execute("quit", Value::Null).unwrap();
            assert!(child.wait().unwrap().success(), "{kind}: {}", read());
            eprintln!("{kind}: {}", read());
            if read().to_lowercase().contains("deprecated") {
                wrong.push(format!("{kind}: {}", read()));
            }
            for s in [&qmp, &agent, &clipboard] {
                let _ = std::fs::remove_file(s);
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert!(std::fs::read_to_string(printed).unwrap().starts_with("before"));
    }

    /// The firmware stops for good, without a word on the screen, when it does
    /// not like the file with its variables.
    #[test]
    #[ignore = "needs a real QEMU in BOXOLOTL_REAL_QEMU, which GitHub's Mac has"]
    fn a_real_qemu_gets_through_the_firmware_on_intel() {
        let program = PathBuf::from(std::env::var("BOXOLOTL_REAL_QEMU").expect("the path of qemu-system-aarch64"));
        let install = Install::find(program.parent()).unwrap();
        // The last one has the empty file that versions before 0.2.0 made.
        let places: Vec<_> = [("plain", false, false), ("secure", true, false), ("blank", true, true)]
            .into_iter()
            .enumerate()
            .map(|(i, (name, secure, blank))| {
                let place = Place::new(name);
                let c = place.config(|c| {
                    c.guest = GuestOs::Linux;
                    c.arch = GuestArch::X86_64;
                    c.security.skip_windows_check = false;
                    c.security.secure_boot = secure;
                    c.processor.count = 2;
                    c.memory.startup_mib = 1024;
                });
                let (vars, firmware) = (place.0.join("vars"), install.firmware(c.arch, secure).unwrap());
                if blank {
                    std::fs::write(&vars, vec![0xFF; 0x8_4000]).unwrap();
                }
                firmware.prepare_variables(&vars).unwrap();
                let [qmp, agent, log, said] = ["q", "a", "log", "said"].map(|s| place.0.join(s));
                // Away from each other, and from the other test.
                let first = 2000 + 300 * i as u16;
                let args = qemu::arguments(
                    &c,
                    &VmDir(place.0.join("vm")),
                    &Runtime {
                        firmware: Some((&firmware.code, &vars)),
                        qmp: &qmp,
                        agent: &agent,
                        clipboard: None,
                        serial: None,
                        tpm: None,
                        setup_disc: None,
                        vnc_display: (first..).find(|n| TcpListener::bind(("127.0.0.1", 5900 + n)).is_ok()).unwrap(),
                        accelerated: false,
                        nets: &[],
                    },
                )
                .unwrap();
                let out = File::create(&said).unwrap();
                let child = Command::new(install.program(c.arch))
                    .args(args)
                    .arg("-chardev")
                    .arg(format!("file,id=firmware,path={}", log.display()))
                    .args(["-device", "isa-debugcon,iobase=0x402,chardev=firmware"])
                    .stdin(Stdio::null())
                    .stdout(out.try_clone().unwrap())
                    .stderr(out)
                    .spawn()
                    .unwrap();
                (name, place, child)
            })
            .collect();
        let read = |p: &Place, name: &str| String::from_utf8_lossy(&std::fs::read(p.0.join(name)).unwrap_or_default()).into_owned();
        // This is where it looks for a system to start.
        let good = |p: &Place| read(p, "log").contains("[Bds]");
        wait_until(Duration::from_secs(240), || {
            places.iter().all(|(_, p, _)| good(p) || read(p, "log").contains("ASSERT "))
        });
        let mut wrong = Vec::new();
        for (name, place, mut child) in places {
            let _ = child.kill();
            let _ = child.wait();
            let log = read(&place, "log");
            eprintln!("{name}: {} lines from the firmware", log.lines().count());
            if !good(&place) {
                let last: Vec<_> = log.lines().rev().take(5).collect();
                wrong.push(format!("{name}: {last:#?} {}", read(&place, "said")));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn an_adapter_without_a_switch_has_no_cable() {
        let place = Place::new("cable");
        let q = place.engine(|c| {
            c.nics = [(Some(boxolotl_core::model::DEFAULT_SWITCH), 1), (None, 2)]
                .map(|(switch, n)| Nic {
                    id: uuid::Uuid::new_v4(),
                    name: "n".into(),
                    switch,
                    mac: format!("52:54:00:00:00:0{n}"),
                    legacy: false,
                    policy: PortPolicy::default(),
                    forwards: Vec::new(),
                })
                .into();
        });
        let saved = place.0.join("saved");
        std::fs::write(&saved, "memory").unwrap();
        for saved in [None, Some(saved.as_path())] {
            q.start(saved).unwrap();
            let notes = place.notes();
            let pulled: Vec<_> = notes.lines().skip_while(|l| *l != "> set_link").take(2).collect();
            assert_eq!(pulled, ["> set_link", r#": {"name":"net1","up":false}"#], "{notes}");
            assert_eq!(place.count("set_link"), 1, "{notes}");
            // Not before the saved memory is there.
            let asked = notes.lines().position(|l| l == "> query-status");
            assert_eq!(asked.is_some_and(|i| i < notes.lines().position(|l| l == "> set_link").unwrap()), saved.is_some(), "{notes}");
            q.turn_off().unwrap();
        }
    }

    #[test]
    fn a_qemu_from_before_a_crash_ends_first() {
        let place = Place::new("before");
        let old = place.engine(|_| {});
        old.start(None).unwrap();
        // What is left when a worker crashes.
        *old.qmp.lock().unwrap() = None;
        old.leaving.store(true, Ordering::Relaxed);
        let mut new = Qemu::new(&old.config, &old.dir, &old.paths, Arc::new(|_| {})).unwrap();
        new.config.guest = GuestOs::Linux;
        let before = place.0.join("before");
        std::fs::hard_link(place.0.join("notes"), &before).unwrap();
        new.end_left_over().unwrap();
        assert!(wait_until(Duration::from_secs(5), || old.ended.load(Ordering::Acquire)), "{}", place.notes());
        assert!(std::fs::read_to_string(before).unwrap().ends_with("> another\n> qmp_capabilities\n> quit\n"));
        new.end_left_over().unwrap();
        old.turn_off().unwrap();
    }

    #[test]
    fn windows_has_a_line_for_the_clipboard() {
        for on in [true, false] {
            let p = Place::new(if on { "clip" } else { "noclip" });
            std::fs::write(p.0.join("vm/Disks/a.img"), vec![1; 1 << 20]).unwrap();
            let q = p.engine(|c| c.clipboard = on);
            q.start(None).unwrap();
            let line = format!("socket,id=clipboard,server=on,wait=off,path={}", q.socket('c').display());
            assert!(wait_until(Duration::from_secs(5), || p.notes().contains("id=qmp")));
            assert_eq!(p.notes().contains(&line), on, "{}", p.notes());
            assert_eq!(p.notes().contains(&format!("chardev=clipboard,name={}", windows::CLIPBOARD_PORT)), on);
            assert_eq!(q.clipboard(), on.then_some(Clipboard::Waiting));
            assert_eq!(q.insert_clipboard_disc().is_ok(), on);
            std::fs::write(q.socket('c'), "").unwrap();
            q.turn_off().unwrap();
            assert!(!q.socket('c').exists());
        }
    }

    #[test]
    fn a_machine_with_a_system_gets_no_keys() {
        let p = Place::new("used");
        std::fs::write(p.0.join("vm/Disks/a.img"), vec![1; 1 << 20]).unwrap();
        let q = p.engine(|c| c.security.skip_windows_check = false);
        q.start(None).unwrap();
        q.reset().unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(p.count("send-key"), 0, "{}", p.notes());
        // The disc is there for the driver, but has no answers for Setup.
        let disc = std::fs::read(p.0.join("vm/firmware/windows-setup.iso")).unwrap();
        assert_eq!(disc, windows::disc(GuestArch::Arm64, false));
        q.turn_off().unwrap();
    }

    #[test]
    fn the_screen_changes_its_size_while_the_machine_runs() {
        let p = Place::new("size");
        std::fs::write(p.0.join("vm/Disks/a.img"), vec![1; 1 << 20]).unwrap();
        let q = p.engine(|c| c.display.virtio = true);
        q.start(None).unwrap();
        let mut c = q.config.clone();
        for (w, h) in [(1600, 1000), (1920, 1200)] {
            let old = c.clone();
            (c.display.width, c.display.height) = (w, h);
            q.apply(&old, &c).unwrap();
            assert!(wait_until(Duration::from_secs(5), || p.count(&format!("size {w} {h}")) == 1), "{}", p.notes());
        }
        // Another change leaves the screen alone.
        let old = c.clone();
        c.display.zoom = 150;
        q.apply(&old, &c).unwrap();
        assert_eq!((p.count("getfd"), p.count("add_client")), (2, 2), "{}", p.notes());
        q.turn_off().unwrap();
        assert_eq!(q.apply(&q.config, &c).unwrap_err().code, "wrong_state");
    }

    /// What the machine's window does, up to the part that needs a Mac.
    #[test]
    fn the_screen_can_be_watched() {
        let p = Place::new("watch");
        std::fs::write(p.0.join("vm/Disks/a.img"), vec![1; 1 << 20]).unwrap();
        let q = p.engine(|c| c.display.virtio = true);
        assert_eq!(dial(&q.qmp).unwrap_err().code, "wrong_state");
        q.start(None).unwrap();
        // Closing the window and opening it again.
        for n in 1..=2 {
            let (woken, wake) = std::sync::mpsc::channel();
            let v = rfb::Viewer::new(dial(&q.qmp).unwrap(), move || woken.send(()).unwrap_or(())).unwrap();
            wake.recv_timeout(Duration::from_secs(5)).unwrap();
            let picture = v.news().picture.unwrap();
            assert_eq!((picture.width, picture.height), (16, 4));
            assert_eq!(picture.bytes[..], [0, 0, 255, 0].repeat(64));
            v.say(rfb::Say::Size { width: 1400, height: 872 });
            assert!(wait_until(Duration::from_secs(5), || p.count("size 1400 872") == n), "{}", p.notes());
        }
        assert_eq!((p.count("getfd"), p.count("add_client"), p.count("set_password")), (2, 2, 0));
        q.turn_off().unwrap();
    }

    #[test]
    fn a_tpm_that_would_crash_qemu_is_refused() {
        let p = Place::new("tpm");
        let e = p.engine(|c| c.security.tpm = true).start(None).unwrap_err();
        assert!(e.message.contains("Turn off the TPM"), "{}", e.message);
        assert_eq!(p.notes(), "", "QEMU must not start");
    }
}

//! Everything the app and the command-line tool can do.

use crate::checkpoint::{self, New};
use crate::disk::{self, Format, GIB, Layout, MIB, Progress};
use crate::{dock, drives, update};
use crate::events::{self, Level};
use crate::host::{self, HostInfo, Probe, Shares, login};
use crate::hyperv::{self, Hints};
use crate::ipc::{self, Request, Status};
use crate::jobs::{Job, JobState, Jobs};
use crate::model::*;
use crate::ready::{self, Distribution, Person};
use crate::remote::{self, RemoteHost};
use crate::store::{Paths, RegistryEntry, VmDir, safe_name, unused, write_json};
use crate::{Error, Result, now_ms, qemu};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use sysinfo::System;
use uuid::Uuid;

pub mod boot;
pub mod partner;
pub mod template;

/// The disc that tells a ready-made system its name and its user.
const FIRST_START: &str = "First start.iso";

#[derive(Clone)]
pub struct Manager(Arc<Inner>);

struct Inner {
    paths: Paths,
    worker: PathBuf,
    jobs: Jobs,
    system: Mutex<System>,
    probe: OnceLock<Probe>,
    /// Machines on their way up, see [`Manager::claim_memory`].
    starting: Mutex<HashSet<Uuid>>,
}

struct Claim(Manager, Uuid);
impl Drop for Claim {
    fn drop(&mut self) {
        self.0.0.starting.lock().unwrap().remove(&self.1);
    }
}

/// Why a machine that takes `need` MiB leaves macOS with too little memory.
fn too_little(name: &str, need: u64, used: u64, total: u64) -> Option<String> {
    let gb = |mib: u64| format!("{} GB", (mib as f64 / 102.4).round() / 10.0);
    let left = total.saturating_sub(host::RESERVE_MIB + used);
    (need > left).then(|| {
        let others = if used > 0 { format!(" and {} are taken by running machines", gb(used)) } else { String::new() };
        format!(
            "{name} can take {} of memory. This Mac has {}, of which {} should stay with macOS{others}. That leaves {}.",
            gb(need),
            gb(total),
            gb(host::RESERVE_MIB),
            gb(left)
        )
    })
}

/// Boxolotl's machines at this place: the folder itself, or those in it. The
/// Finder shows a machine as one file, so people choose the folder around it.
fn own_machines(folder: &Path) -> Vec<PathBuf> {
    let is = |p: &PathBuf| VmDir(p.clone()).config_file().is_file();
    let folder = folder.to_path_buf();
    if is(&folder) {
        return vec![folder];
    }
    let inside = fs::read_dir(&folder).into_iter().flatten().flatten().map(|e| e.path());
    let mut all: Vec<_> = inside.filter(|p| p.extension().is_some_and(|x| x == "boxvm") && is(p)).collect();
    all.sort();
    all
}

/// One row in the list of machines.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub id: Uuid,
    pub name: String,
    pub notes: String,
    pub guest: GuestOs,
    pub engine: EngineKind,
    pub arch: GuestArch,
    pub processors: u32,
    pub memory_mib: u64,
    /// The most memory it can take while it runs.
    pub memory_max_mib: u64,
    /// Its screen can get another size while it runs.
    pub resizes: bool,
    pub created_ms: u64,
    pub checkpoints: usize,
    pub state: VmState,
    /// It was running when this computer or its worker went down.
    pub interrupted: bool,
    /// Why it stopped by itself the last time, if it should not have.
    pub trouble: Option<String>,
    pub status: Option<Status>,
    /// How its replication is going, see [`partner::describe`].
    pub replication: Option<Value>,
    /// Why the machine cannot be used, such as a damaged settings file.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Pause,
    Resume,
    ShutDown,
    TurnOff,
    Reset,
    Save,
    Connect,
    ScreenSharing,
    DeleteSavedState,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskChoice {
    None,
    New { size_gib: u64 },
    /// Use this file where it is.
    Existing { path: PathBuf },
    /// Copy this disk into the machine's folder, converting it when needed.
    Import { path: PathBuf },
    /// Linux as its makers publish it, already installed.
    Ready {
        system: Distribution,
        size_gib: u64,
        #[serde(flatten)]
        person: Person,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Create {
    pub name: String,
    pub guest: GuestOs,
    #[serde(default)]
    pub engine: Option<EngineKind>,
    #[serde(default)]
    pub arch: Option<GuestArch>,
    #[serde(default)]
    pub notes: String,
    /// Generation 1: a PC BIOS instead of UEFI.
    #[serde(default)]
    pub bios: bool,
    #[serde(default)]
    pub processors: Option<u32>,
    #[serde(default)]
    pub memory: Option<Memory>,
    #[serde(default = "no_disk")]
    pub disk: DiskChoice,
    /// An installer image to boot from.
    #[serde(default)]
    pub media: Option<PathBuf>,
    /// Windows guests: a disc with the virtio drivers.
    #[serde(default)]
    pub drivers: Option<PathBuf>,
    /// Windows guests: see [`Security::skip_windows_check`].
    #[serde(default)]
    pub skip_windows_check: bool,
    /// macOS guests: a restore image, or "latest" to download one from Apple.
    #[serde(default)]
    pub restore_image: Option<PathBuf>,
    #[serde(default)]
    pub switch: Option<Uuid>,
    #[serde(default)]
    pub folder: Option<PathBuf>,
}
fn no_disk() -> DiskChoice {
    DiskChoice::None
}

#[derive(Deserialize)]
struct ById {
    id: Uuid,
}
#[derive(Deserialize)]
struct ByCheckpoint {
    id: Uuid,
    checkpoint: Uuid,
}

/// The rules that count: only a NAT switch needs them.
fn open_ports<'a>(c: &'a VmConfig, switches: &'a [Switch]) -> impl Iterator<Item = &'a Forward> {
    let nat = |n: &&Nic| switches.iter().any(|s| Some(s.id) == n.switch && s.kind == SwitchKind::Nat);
    c.nics.iter().filter(nat).flat_map(|n| &n.forwards)
}

fn parse<T: DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|e| Error::new("bad_request", e.to_string()))
}
fn out<T: Serialize>(v: T) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

impl Manager {
    pub fn new(paths: Paths, worker: PathBuf) -> Result<Self> {
        paths.ensure()?;
        Ok(Self(Arc::new(Inner {
            paths,
            worker,
            jobs: Jobs::default(),
            system: Mutex::new(System::new().map_err(|e| Error::new("host", e.to_string()))?),
            probe: OnceLock::new(),
            starting: Mutex::default(),
        })))
    }

    /// Uses the standard folders and the worker installed next to this program.
    pub fn standard() -> Result<Self> {
        let worker = match std::env::var_os("BOXOLOTL_WORKER") {
            Some(w) => PathBuf::from(w),
            None => sibling("boxolotl-vm")?,
        };
        Self::new(Paths::standard()?, worker)
    }

    pub fn paths(&self) -> &Paths {
        &self.0.paths
    }
    pub fn jobs(&self) -> &Jobs {
        &self.0.jobs
    }
    fn probe(&self) -> &Probe {
        self.0.probe.get_or_init(|| Probe::run(&self.0.worker))
    }
    fn dir(&self, id: Uuid) -> Result<VmDir> {
        Ok(VmDir(self.0.paths.registry()?.folder(id)?))
    }
    fn log(&self, level: Level, vm: &VmConfig, message: impl Into<String>) {
        events::append(&self.0.paths.events(), level, Some((vm.id, &vm.name)), message);
    }

    // ---- State -----------------------------------------------------------

    fn status(&self, id: Uuid) -> Option<Result<Status>> {
        let s = self.0.paths.vm_socket(id);
        // `exists` follows links and fails on Windows sockets.
        fs::symlink_metadata(&s).ok()?;
        match ipc::call(&s, &Request::Status) {
            Ok(v) => Some(serde_json::from_value(v).map_err(Into::into)),
            Err(e) if e.code == "not_running" => None,
            Err(e) => Some(Err(e)),
        }
    }

    fn state(&self, id: Uuid, dir: &VmDir) -> (VmState, Option<Status>) {
        match self.status(id) {
            Some(Ok(s)) => (s.state, Some(s)),
            Some(Err(_)) => (VmState::NotResponding, None),
            None if dir.saved_state().is_file() => (VmState::Saved, None),
            None => (VmState::Off, None),
        }
    }

    /// The USB drives that machines have now.
    fn drives_in_machines(&self) -> Result<Vec<(Uuid, String, drives::UsbDrive)>> {
        let all = self.machines()?.into_iter().filter_map(|m| Some((m.id, m.name, m.status?.drives)));
        Ok(all.flat_map(|(id, name, d)| d.into_iter().map(move |d| (id, name.clone(), d.drive))).collect())
    }

    fn require_stopped(&self, id: Uuid, dir: &VmDir, to: &str) -> Result<()> {
        if self.state(id, dir).0.is_live() {
            return Err(Error::state(format!("Turn the machine off to {to}.")));
        }
        Ok(())
    }

    fn summary(&self, e: &RegistryEntry) -> Summary {
        let dir = VmDir(e.folder.clone());
        let (state, status) = self.state(e.id, &dir);
        let interrupted = state == VmState::Off && dir.running_marker().exists();
        match dir.load() {
            Ok(c) => Summary {
                id: c.id,
                resizes: c.resizes(),
                notes: c.notes,
                guest: c.guest,
                engine: c.engine,
                arch: c.arch,
                processors: c.processor.count,
                memory_mib: c.memory.startup_mib,
                memory_max_mib: c.memory.ceiling_mib(),
                created_ms: c.created_ms,
                checkpoints: checkpoint::count(&dir),
                interrupted,
                trouble: if interrupted {
                    last_words(&dir)
                } else {
                    fs::read_to_string(dir.trouble()).ok().filter(|_| state == VmState::Off)
                },
                name: c.name,
                replication: partner::describe(&dir, state.is_live()),
                state,
                status,
                problem: None,
            },
            Err(err) => Summary {
                id: e.id,
                name: e.folder.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                notes: String::new(),
                guest: GuestOs::Other,
                engine: EngineKind::Apple,
                arch: GuestArch::host(),
                processors: 0,
                memory_mib: 0,
                memory_max_mib: 0,
                resizes: false,
                created_ms: 0,
                checkpoints: 0,
                state,
                interrupted: false,
                trouble: None,
                status,
                replication: None,
                problem: Some(err.message),
            },
        }
    }

    pub fn machines(&self) -> Result<Vec<Summary>> {
        let reg = self.0.paths.registry()?;
        // Ask all workers at once: one that hangs must not slow the others.
        let mut all: Vec<Summary> = std::thread::scope(|s| {
            let t: Vec<_> = reg.machines.iter().map(|e| s.spawn(|| self.summary(e))).collect();
            t.into_iter().filter_map(|t| t.join().ok()).collect()
        });
        all.sort_by_cached_key(|m| m.name.to_lowercase());
        Ok(all)
    }

    /// Finds a machine by name or by the start of its id.
    pub fn find(&self, what: &str) -> Result<Uuid> {
        let all = self.machines()?;
        let named: Vec<_> = all.iter().filter(|m| m.name.eq_ignore_ascii_case(what)).collect();
        let hits = if named.is_empty() && what.len() >= 4 {
            all.iter().filter(|m| m.id.to_string().starts_with(&what.to_lowercase())).collect()
        } else {
            named
        };
        match hits[..] {
            [m] => Ok(m.id),
            [] => Err(Error::not_found(format!("There is no virtual machine called \"{what}\"."))),
            _ => Err(Error::invalid(format!("Several machines are called \"{what}\". Use the id."))),
        }
    }

    /// Replaces Boxolotl with the version that was prepared. A machine talks to
    /// the version that started it, so none may be running.
    fn finish_update(&self, tag: &str) -> Result<()> {
        let on = |m: &Summary| !matches!(m.state, VmState::Off | VmState::Saved);
        let names: Vec<String> = self.machines()?.into_iter().filter(on).map(|m| m.name).collect();
        if !names.is_empty() {
            return Err(Error::state(format!("Shut down or save your machines first. Still on: {}.", names.join(", "))));
        }
        if self.0.jobs.list().iter().any(|j| j.state == JobState::Running) {
            return Err(Error::state("Boxolotl is still working on something. Try again when that is done."));
        }
        #[cfg(unix)]
        {
            let start = std::time::Instant::now();
            while crate::net::daemon::any(&self.0.paths) {
                if start.elapsed() > Duration::from_secs(45) {
                    return Err(Error::state("A virtual switch is still in use. Try again in a minute."));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        update::finish(&self.0.paths, tag)
    }

    // ---- Life cycle ------------------------------------------------------

    /// `force` starts a machine even if macOS is left with too little memory.
    pub fn act(&self, id: Uuid, action: Action, force: bool) -> Result<()> {
        let dir = self.dir(id)?;
        let sock = self.0.paths.vm_socket(id);
        let c = dir.load()?;
        let send = |r: Request| match ipc::call(&sock, &r) {
            // The guest went down by itself in the middle of the question.
            Err(e) if matches!(&*e.code, "closed" | "io") && self.status(id).is_none() => {
                Err(Error::new("gone", format!("{} turned off before this was done.", c.name)))
            }
            r => r.map(drop),
        };
        let r = match action {
            Action::Start => self.start(id, &dir, &c, force),
            Action::DeleteSavedState => {
                self.require_stopped(id, &dir, "delete its saved state")?;
                fs::remove_file(dir.saved_state())
                    .map_err(|_| Error::state("This machine has no saved state."))
            }
            Action::Pause => send(Request::Pause),
            Action::Resume => send(Request::Resume),
            Action::ShutDown => send(Request::ShutDown),
            Action::TurnOff => send(Request::TurnOff),
            Action::Reset => send(Request::Reset),
            Action::Save => send(Request::Save),
            Action::Connect => send(Request::Connect),
            Action::ScreenSharing => send(Request::ScreenSharing),
        };
        match r {
            Err(e) if e.code == "not_running" => Err(Error::state(format!("{} is not running.", c.name))),
            Err(e) if e.code == "gone" && matches!(action, Action::ShutDown | Action::TurnOff) => Ok(()),
            Err(e) => {
                self.log(Level::Error, &c, e.message.clone());
                Err(e)
            }
            Ok(()) => {
                let said = match action {
                    Action::DeleteSavedState => "Saved state deleted.",
                    Action::ShutDown => "Shutdown requested.",
                    Action::Reset => "Reset.",
                    // The worker records the other changes itself.
                    _ => return Ok(()),
                };
                self.log(Level::Info, &c, said);
                Ok(())
            }
        }
    }

    /// Sets the machine's memory aside until its worker shows up in the list.
    /// Without `force`, macOS keeps [`host::RESERVE_MIB`].
    fn claim_memory(&self, c: &VmConfig, force: bool) -> Result<Claim> {
        // Held while counting, so that two starts at once see each other.
        let mut starting = self.0.starting.lock().unwrap();
        if !force {
            let others = self.machines()?.into_iter().filter(|m| m.id != c.id);
            let used = others.filter(|m| m.state.is_live() || starting.contains(&m.id)).map(|m| m.memory_max_mib).sum();
            let total = {
                let mut s = self.0.system.lock().unwrap();
                s.refresh_memory();
                s.total_memory() / MIB
            };
            if let Some(why) = too_little(&c.name, c.memory.ceiling_mib(), used, total) {
                return Err(Error::new("memory_short", why));
            }
        }
        starting.insert(c.id);
        Ok(Claim(self.clone(), c.id))
    }

    fn start(&self, id: Uuid, dir: &VmDir, c: &VmConfig, force: bool) -> Result<()> {
        let sock = self.0.paths.vm_socket(id);
        match self.state(id, dir).0 {
            VmState::Paused => return ipc::call(&sock, &Request::Resume).map(drop),
            s if s.is_live() => return Err(Error::state(format!("{} is already on.", c.name))),
            _ => {}
        }
        self.require_own(dir)?;
        self.require_not_moving(dir)?;
        c.validate()?;
        let mut c = c.clone();
        // A saved state only fits the screen it was saved with.
        if c.display.zoom == 0 && !dir.saved_state().is_file() {
            c.display.modernize(c.guest);
            dir.save(&c)?;
        }
        let c = &c;
        for d in &c.drives {
            if let Some(p) = &d.path {
                let p = dir.resolve(p)?;
                if !p.is_file() {
                    return Err(Error::not_found(format!(
                        "The disk {} is missing. Choose another file in the settings, or remove the drive.",
                        p.display()
                    )));
                }
                if d.kind == DriveKind::Hard {
                    let info = disk::inspect(&p)?;
                    if c.engine == EngineKind::Apple && !info.attachable {
                        return Err(Error::unsupported(format!(
                            "{} has to be converted before Apple's engine can use it.",
                            p.display()
                        )));
                    }
                    if info.layout == Layout::Differencing {
                        return Err(Error::unsupported(format!(
                            "{} is a differencing disk. Merge it into its parent, or convert it, to start this machine.",
                            p.display()
                        )));
                    }
                    if !d.read_only {
                        self.require_unused(&p, Some(id))?;
                    }
                }
            }
        }
        if !dir.saved_state().is_file() {
            boot::check(dir, c)?;
        }
        let _claim = self.claim_memory(c, force)?;
        if c.checkpoints.enabled && c.checkpoints.automatic && !dir.saved_state().is_file() {
            let mut c = c.clone();
            checkpoint::capture(
                dir,
                &mut c,
                New {
                    id: Uuid::new_v4(),
                    name: "Automatic checkpoint",
                    kind: CheckpointKind::Production,
                    automatic: true,
                    state: None,
                },
            )?;
        }
        let folder = dir.0.to_string_lossy().into_owned();
        let _ = fs::remove_file(dir.trouble());
        let plain = &self.0.worker;
        // A name in the Dock is nice, but no reason not to start.
        let named = dock::program(&self.0.paths, plain, c.id, &c.name).ok().flatten();
        for program in named.iter().chain([plain]) {
            let _ = fs::remove_file(dir.log());
            let worker = match ipc::spawn_detached(program, plain, &["run", &folder], &self.0.paths, Some(&dir.log())) {
                Err(_) if program != plain => continue,
                r => r?,
            };
            if ipc::wait_for(&sock, &worker, Duration::from_secs(15)) {
                return ipc::call(&sock, &Request::Start).map(drop);
            }
            // Never two processes for one machine.
            if !worker.is_over() {
                break;
            }
        }
        let log = fs::read_to_string(dir.log()).unwrap_or_default();
        let why = log.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it gave no reason");
        Err(Error::new("worker", format!("The machine's process did not start: {why}")))
    }

    /// Two machines writing to one disk would destroy it.
    fn require_unused(&self, path: &Path, except: Option<Uuid>) -> Result<()> {
        for (dir, c) in self.users(path)? {
            if Some(c.id) != except && self.state(c.id, &dir).0.is_live() {
                return Err(Error::state(format!("{} is using {}.", c.name, path.display())));
            }
        }
        Ok(())
    }

    /// Starts the machines that should come up by themselves.
    pub fn autostart(&self) -> Result<Vec<(String, Result<()>)>> {
        let mut due = Vec::new();
        for e in self.0.paths.registry()?.machines {
            let dir = VmDir(e.folder);
            let Ok(c) = dir.load() else { continue };
            let go = match c.automation.start {
                StartAction::Nothing => false,
                StartAction::Always => true,
                StartAction::IfWasRunning => dir.running_marker().exists(),
            };
            if go && self.require_own(&dir).is_ok() && !self.state(e.id, &dir).0.is_live() {
                due.push((c.automation.start_delay_s, e.id, c.name));
            }
        }
        due.sort();
        let mut waited = 0;
        Ok(due
            .into_iter()
            .map(|(delay, id, name)| {
                std::thread::sleep(Duration::from_secs(u64::from(delay - waited)));
                waited = delay;
                (name, self.act(id, Action::Start, false))
            })
            .collect())
    }

    // ---- Creating, changing and removing ----------------------------------

    fn register(&self, id: Uuid, folder: PathBuf) -> Result<()> {
        let _l = self.0.paths.lock()?;
        let mut r = self.0.paths.registry()?;
        r.machines.retain(|m| m.id != id);
        r.machines.push(RegistryEntry { id, folder });
        write_json(&self.0.paths.registry_file(), &r)
    }

    fn unregister(&self, id: Uuid) -> Result<()> {
        let _l = self.0.paths.lock()?;
        let mut r = self.0.paths.registry()?;
        r.machines.retain(|m| m.id != id);
        write_json(&self.0.paths.registry_file(), &r)?;
        dock::forget(&self.0.paths, id);
        Ok(())
    }

    /// Returns the new machine's id, or a job when a disk must be copied first.
    pub fn create(&self, n: Create) -> Result<Value> {
        check_name(&n.name)?;
        let engine = n.engine.unwrap_or(match n.guest {
            GuestOs::Windows => EngineKind::Qemu,
            _ if n.bios => EngineKind::Qemu,
            _ if n.arch.is_some_and(|a| a != GuestArch::host()) => EngineKind::Qemu,
            _ => EngineKind::Apple,
        });
        let shares = self.host().shares;
        let share = match &n.disk {
            DiskChoice::Ready { person, .. } if person.desktop => shares.desktop,
            _ => shares.get(n.guest),
        };
        let memory = n.memory.clone().unwrap_or_else(|| Memory {
            startup_mib: share.memory_mib,
            maximum_mib: share.memory_mib,
            minimum_mib: share.memory_mib.min(1024),
            ..Memory::default()
        });
        let arch = n.arch.unwrap_or(if n.bios { GuestArch::X86_64 } else { GuestArch::host() });
        // Windows needs a driver to see a virtio disk during setup; NVMe just
        // works. What still needs a BIOS may know neither.
        let bus = match n.guest {
            _ if n.bios => Bus::Ide,
            GuestOs::Windows => Bus::Nvme,
            _ => Bus::Virtio,
        };
        let id = Uuid::new_v4();
        let mut c = VmConfig {
            version: CONFIG_VERSION,
            id,
            name: n.name.trim().into(),
            notes: n.notes,
            created_ms: now_ms(),
            guest: n.guest,
            engine,
            arch,
            boot: match n.guest {
                GuestOs::MacOs => Boot::MacOs,
                _ if n.bios => Boot::Bios,
                _ => Boot::Efi,
            },
            security: Security {
                secure_boot: false,
                tpm: n.guest == GuestOs::Windows && !n.bios && self.tpm_available(arch),
                skip_windows_check: n.skip_windows_check,
            },
            processor: Processor { count: n.processors.unwrap_or(share.processors), ..Processor::default() },
            memory,
            drives: Vec::new(),
            nics: vec![Nic {
                id: Uuid::new_v4(),
                name: "Network adapter".into(),
                switch: n.switch,
                mac: random_mac(),
                // Windows has a driver for the old card, but not for virtio.
                legacy: engine == EngineKind::Qemu
                    && arch == GuestArch::X86_64
                    && (n.bios || n.guest == GuestOs::Windows),
                policy: PortPolicy::default(),
                forwards: Vec::new(),
            }],
            serial: None,
            display: if n.guest == GuestOs::MacOs { Display::retina() } else { Display::default() },
            audio: true,
            clipboard: true,
            shares: Vec::new(),
            rosetta: false,
            integration: Integration::default(),
            checkpoints: CheckpointPolicy::default(),
            automation: Automation::default(),
            parent_checkpoint: None,
            clipboard_devices: false,
            usb_drives: true,
            usb_port: false,
            pending_restore_image: (n.guest == GuestOs::MacOs)
                .then(|| n.restore_image.unwrap_or_else(|| "latest".into())),
        };
        let hard = |path: PathBuf| Drive::new(DriveKind::Hard, bus, Some(path));
        let disc_bus = if n.bios { Bus::Ide } else { Bus::Usb };
        let own = PathBuf::from("Disks").join(format!("{}.img", safe_name(&n.name)));
        let mut import = None;
        match &n.disk {
            DiskChoice::None => {}
            DiskChoice::New { size_gib } => {
                if !(1..=65_536).contains(size_gib) {
                    return Err(Error::invalid("A disk can be from 1 GB to 64 TB."));
                }
                c.drives.push(hard(own.clone()));
            }
            DiskChoice::Existing { path } => {
                let i = disk::inspect(path)?;
                if engine == EngineKind::Apple && !i.attachable {
                    return Err(Error::unsupported(
                        "This disk has to be converted first. Choose to import a copy instead.",
                    ));
                }
                c.drives.push(hard(path.clone()));
            }
            DiskChoice::Import { path } => {
                disk::open(path)?;
                import = Some(path.clone());
                c.drives.push(hard(own.clone()));
            }
            DiskChoice::Ready { size_gib, person, .. } => {
                if n.guest != GuestOs::Linux || n.bios || n.media.is_some() {
                    return Err(Error::invalid("A ready-made system is Linux, starts from UEFI and needs no installer."));
                }
                let (what, least) = match person.desktop {
                    true => ("A ready-made system with a desktop", ready::LEAST_DESKTOP_GIB),
                    false => ("A ready-made system", ready::LEAST_GIB),
                };
                if !(least..=65_536).contains(size_gib) {
                    return Err(Error::invalid(format!("{what} needs a disk of {least} GB or more.")));
                }
                if person.desktop && c.nics.iter().all(|n| n.switch.is_none()) {
                    return Err(Error::invalid("The machine downloads its desktop at the first start. Connect it to a switch."));
                }
                person.check()?;
                // The guest only asks for it, and this is easily forgotten.
                if c.notes.is_empty() {
                    c.notes = format!("Sign in as {}.", person.user);
                    if person.desktop {
                        c.notes += ready::DESKTOP_COMES;
                    }
                }
                c.drives.push(hard(own.clone()));
                // Not in a DVD drive: that one is on USB, which may answer after
                // the system has looked for the disc.
                c.drives.push(Drive { read_only: true, ..hard(PathBuf::from("Disks").join(FIRST_START)) });
            }
        }
        if let Some(m) = n.media {
            if !m.is_file() {
                return Err(Error::not_found(format!("{} does not exist.", m.display())));
            }
            boot::check_installer(&c, &m)?;
            c.drives.push(Drive::new(DriveKind::Dvd, disc_bus, Some(m)));
        }
        if let Some(d) = n.drivers {
            if n.guest != GuestOs::Windows {
                return Err(Error::invalid("Only Windows needs a disc with drivers."));
            }
            if !d.is_file() {
                return Err(Error::not_found(format!("{} does not exist.", d.display())));
            }
            c.drives.push(Drive::new(DriveKind::Dvd, disc_bus, Some(d)));
        }
        c.validate()?;
        self.check_limits(&c)?;

        let base = match n.folder {
            Some(f) => f,
            None => self.0.paths.default_vm_folder()?,
        };
        let dir = VmDir(unused(&base, &safe_name(&n.name), Some("boxvm")));
        fs::create_dir_all(dir.disks())
            .map_err(|e| Error::io(format!("Could not create {}", dir.0.display()), e))?;
        let me = self.clone();
        let title = match &n.disk {
            DiskChoice::Import { path } => Some(format!("Importing {}", file_name(path))),
            DiskChoice::Ready { system, .. } => Some(format!("Getting {} for {}", system.name(), c.name)),
            _ => None,
        };
        let finish = move |p: &mut Progress| -> Result<Value> {
            let mut made = "Created.".to_owned();
            let r = (|| {
                if let Some(src) = &import {
                    disk::convert(src, &dir.0.join(&own), Format::Raw, p)?;
                } else if let DiskChoice::New { size_gib } = n.disk {
                    disk::create(&dir.0.join(&own), size_gib * GIB, false, p)?;
                } else if let DiskChoice::Ready { system, size_gib, person } = &n.disk {
                    let name = me.get_ready(*system, &c, &dir.0.join(&own), size_gib * GIB, p)?;
                    let connected = c.nics.iter().any(|n| n.switch.is_some());
                    ready::write_disc(&dir.disks().join(FIRST_START), &person.disc(*system, c.id, &c.name, connected)?)?;
                    let more = if person.desktop { " The first start installs the desktop." } else { "" };
                    made = format!("Created from {name}. Sign in as {}.{more}", person.user);
                }
                dir.save(&c)?;
                me.register(c.id, dir.0.clone())
            })();
            if let Err(e) = r {
                // The folder is brand new, so everything in it is ours.
                let _ = fs::remove_dir_all(&dir.0);
                return Err(e);
            }
            me.log(Level::Info, &c, made);
            if c.security.skip_windows_check {
                me.log(Level::Info, &c, "Windows Setup will not check this machine's hardware, as you chose.");
            }
            Ok(json!({"id": c.id}))
        };
        if let Some(title) = title {
            Ok(json!({"job": self.0.jobs.spawn(title, finish)}))
        } else {
            finish(&mut Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} })
        }
    }

    /// Loads a ready-made system, unless it is here already, and puts it on a
    /// disk of `size`. Returns its name with the version.
    fn get_ready(&self, d: Distribution, c: &VmConfig, to: &Path, size: u64, p: &mut Progress) -> Result<String> {
        if self.probe().preview {
            disk::create(to, size, false, p)?;
            return Ok(format!("{} (preview)", d.name()));
        }
        p.step(0, 1)?;
        let image = d.find(c.arch)?;
        for replaced in ready::install(d, c.arch, &image, &self.0.paths.downloads(), to, size, p)? {
            let _ = self.trash(&replaced);
        }
        Ok(image.name)
    }

    /// Can a machine with this processor have a TPM that works?
    fn tpm_available(&self, arch: GuestArch) -> bool {
        self.qemu().is_some_and(|q| q.swtpm().is_some() && qemu::tpm_device(&q.program(arch), arch).is_some())
    }
    fn qemu(&self) -> Option<qemu::Install> {
        let s = self.0.paths.settings().unwrap_or_default();
        qemu::Install::find(s.qemu_path.as_deref())
    }

    fn check_limits(&self, c: &VmConfig) -> Result<()> {
        let p = self.probe();
        if p.max_processors > 0 && c.processor.count > p.max_processors {
            return Err(Error::invalid(format!(
                "This Mac can give a machine {} processors at most.",
                p.max_processors
            )));
        }
        if p.max_memory_mib > 0 && c.memory.ceiling_mib() > p.max_memory_mib {
            return Err(Error::invalid(format!(
                "This Mac can give a machine {} GB of memory at most.",
                p.max_memory_mib / 1024
            )));
        }
        Ok(())
    }

    /// The ports of this Mac that lead to other machines, and to which.
    fn taken_ports(&self, except: Uuid, switches: &[Switch]) -> Result<Vec<(Forward, String)>> {
        let mut all = Vec::new();
        for m in self.0.paths.registry()?.machines.into_iter().filter(|m| m.id != except) {
            if let Ok(c) = VmDir(m.folder).load() {
                all.extend(open_ports(&c, switches).map(|f| (f.clone(), c.name.clone())));
            }
        }
        Ok(all)
    }

    /// Returns why a running machine could not take over everything at once.
    pub fn update(&self, mut new: VmConfig) -> Result<Option<String>> {
        let dir = self.dir(new.id)?;
        self.require_own(&dir)?;
        self.require_not_moving(&dir)?;
        let old = dir.load()?;
        // These belong to the program, not to the settings window.
        new.version = CONFIG_VERSION;
        new.created_ms = old.created_ms;
        new.parent_checkpoint = old.parent_checkpoint;
        new.pending_restore_image = old.pending_restore_image.clone();
        new.clipboard_devices = old.clipboard_devices;
        new.usb_port = old.usb_port;
        new.name = new.name.trim().into();
        for d in &mut new.drives {
            d.path = d.path.as_deref().map(|p| dir.relative(p));
        }
        new.validate()?;
        self.check_limits(&new)?;
        let switches = self.0.paths.switches()?;
        for n in &new.nics {
            if n.switch.is_some_and(|s| !switches.iter().any(|x| x.id == s)) {
                return Err(Error::not_found(format!("The switch of \"{}\" no longer exists.", n.name)));
            }
        }
        // Old rules stay, so that a machine from elsewhere can still be changed.
        let known: Vec<_> = open_ports(&old, &switches).cloned().collect();
        let taken = self.taken_ports(new.id, &switches)?;
        for f in open_ports(&new, &switches).filter(|f| !known.contains(f)) {
            if let Some((_, who)) = taken.iter().find(|(t, _)| t.collides(f)) {
                return Err(Error::new(
                    "port_in_use",
                    format!("Port {} of this Mac already leads to {who}. Choose another one.", f.mac_port),
                ));
            }
        }
        let (state, _) = self.state(new.id, &dir);
        let same = old.same_hardware(&new);
        if !same && state.is_live() {
            return Err(Error::state("Turn the machine off to change its hardware."));
        }
        // A guest that wakes up does not look for another size of its screen.
        let size = |c: &VmConfig| (c.display.width, c.display.height);
        if state == VmState::Saved && !(same && size(&old) == size(&new)) {
            return Err(Error::state(
                "The saved state only fits the current hardware. Start the machine, or delete its saved state.",
            ));
        }
        dir.save(&new)?;
        let mut late = None;
        if state.is_live() {
            let r = ipc::call(&self.0.paths.vm_socket(new.id), &Request::Reload)?;
            late = r["warning"].as_str().map(str::to_owned);
        }
        self.log(Level::Info, &new, "Settings changed.");
        Ok(late)
    }

    /// Moves the machine's folder to the Trash, so a mistake can be undone.
    pub fn delete(&self, id: Uuid, keep_disks: bool) -> Result<Value> {
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, "delete it")?;
        self.require_not_moving(&dir)?;
        let Ok(c) = dir.load() else {
            self.unregister(id)?;
            return Ok(json!({"kept": null, "trash": null}));
        };
        if c.id != id {
            return Err(Error::corrupt("The folder belongs to another machine."));
        }
        let mut kept = None;
        if keep_disks && fs::read_dir(dir.disks()).is_ok_and(|mut d| d.next().is_some()) {
            let to = unused(&self.0.paths.default_disk_folder()?, &safe_name(&c.name), None);
            move_path(&dir.disks(), &to)?;
            kept = Some(to);
        }
        let trash = self.trash(&dir.0)?;
        self.unregister(id)?;
        self.log(Level::Info, &c, "Deleted.");
        Ok(json!({"kept": kept, "trash": trash}))
    }

    fn trash(&self, p: &Path) -> Result<PathBuf> {
        let bin = if cfg!(target_os = "macos") {
            std::env::home_dir().ok_or_else(|| Error::new("no_home", "Could not find your home folder."))?.join(".Trash")
        } else {
            self.0.paths.root().join("Trash")
        };
        fs::create_dir_all(&bin)?;
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let to = unused(&bin, &name, None);
        fs::rename(p, &to).map_err(|e| {
            Error::io(format!("Could not move {} to the Trash. Delete it in the Finder", p.display()), e)
        })?;
        Ok(to)
    }

    /// Copies a stopped machine, with all its disks, into `to`.
    pub fn export(&self, id: Uuid, to: &Path) -> Result<Job> {
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, "export it")?;
        let c = dir.load()?;
        let target = VmDir(unused(to, &safe_name(&c.name), Some("boxvm")));
        let me = self.clone();
        Ok(self.0.jobs.spawn(format!("Exporting {}", c.name), move |p| {
            copy_machine(&dir, &c, &target, true, p)?;
            me.log(Level::Info, &c, format!("Exported to {}.", target.0.display()));
            Ok(json!({"folder": target.0}))
        }))
    }

    /// What an import would bring in, and what does not fit this Mac.
    pub fn inspect_import(&self, folder: &Path, hints: Hints) -> Result<Value> {
        let folder = match &own_machines(folder)[..] {
            [] => return self.inspect_hyperv(folder, hints),
            [one] => one.clone(),
            many => {
                let all = many.iter().map(|p| json!({"path": p, "name": p.file_stem().unwrap_or_default().to_string_lossy()}));
                return Ok(json!({"machines": all.collect::<Vec<_>>()}));
            }
        };
        let dir = VmDir(folder.clone());
        let c = dir.load()?;
        let known = self.0.paths.registry()?.machines.iter().any(|m| m.id == c.id);
        let switches = self.0.paths.switches()?;
        let mut issues = Vec::new();
        if let Err(e) = c.validate().and_then(|()| self.check_limits(&c)) {
            issues.push(e.message);
        }
        for n in &c.nics {
            if n.switch.is_some_and(|s| !switches.iter().any(|x| x.id == s)) {
                issues.push(format!("The switch of \"{}\" does not exist here. The adapter will be unplugged.", n.name));
            }
        }
        for d in &c.drives {
            if let Some(p) = &d.path
                && !dir.resolve(p)?.is_file()
            {
                issues.push(format!("{} is missing.", p.display()));
            }
        }
        Ok(json!({"path": folder, "config": c, "already_here": known, "issues": issues}))
    }

    /// A Hyper-V export: the folder, or the settings file in it.
    fn inspect_hyperv(&self, path: &Path, hints: Hints) -> Result<Value> {
        let all = hyperv::machines(path);
        let file = match &all[..] {
            [] => return Err(Error::not_found(format!("{} holds no virtual machine.", path.display()))),
            [one] => one,
            // Several machines: let the user pick one.
            many => {
                let names = many.iter().filter_map(|p| {
                    let name = hyperv::inspect(p, hints).ok()?.config.name;
                    Some(json!({"path": p, "name": name}))
                });
                return Ok(json!({"hyperv": true, "machines": names.collect::<Vec<_>>()}));
            }
        };
        let mut f = hyperv::inspect(file, hints)?;
        self.fit_hyperv(&mut f)?;
        Ok(json!({
            "hyperv": true,
            "path": file,
            "config": f.config,
            "already_here": false,
            "issues": f.issues,
            "disks": f.disks.iter().map(|(_, p)| p).collect::<Vec<_>>(),
        }))
    }

    /// Connects the adapters and adapts the machine to this computer.
    fn fit_hyperv(&self, f: &mut hyperv::Found) -> Result<()> {
        let switches = self.0.paths.switches()?;
        for (n, wanted) in f.config.nics.iter_mut().zip(&f.switches) {
            let Some(wanted) = wanted else { continue };
            n.switch = switches.iter().find(|s| s.name.eq_ignore_ascii_case(wanted)).map(|s| s.id);
            if n.switch.is_none() {
                f.issues.push(format!("There is no switch called \"{wanted}\" here, so \"{}\" is unplugged.", n.name));
            }
        }
        let arch = f.config.arch;
        if f.config.security.tpm && self.qemu().is_some_and(|q| qemu::tpm_device(&q.program(arch), arch).is_none()) {
            f.config.security.tpm = false;
            f.issues.push("The TPM is turned off, because this version of QEMU has none that works for ARM machines.".into());
        }
        if f.config.security.tpm && !self.tpm_available(arch) {
            f.issues.push("The TPM needs swtpm. Run \"brew install swtpm\" in Terminal before starting the machine.".into());
        }
        let p = self.probe();
        if f.config.processor.nested && (f.config.engine != EngineKind::Apple || !p.nested) {
            f.config.processor.nested = false;
            f.issues.push("The machine cannot run virtual machines of its own here.".into());
        }
        if p.max_processors > 0 && f.config.processor.count > p.max_processors {
            f.config.processor.count = p.max_processors;
            f.issues.push(format!("This Mac can give a machine {} processors at most.", p.max_processors));
        }
        for (_, d) in &f.disks {
            if let Err(e) = disk::open(d) {
                f.issues.push(format!("{} cannot be read. {}", file_name(d), e.message));
            }
        }
        if let Err(e) = f.config.validate().and_then(|()| self.check_limits(&f.config)) {
            f.issues.push(e.message);
        }
        Ok(())
    }

    /// The name, with a number if another machine has it already. The window
    /// tells people beforehand, by the same rule.
    fn unused_name(&self, name: &str) -> Result<String> {
        let all = self.0.paths.registry()?.machines.into_iter().filter_map(|m| VmDir(m.folder).load().ok());
        let taken: Vec<String> = all.map(|c| c.name.to_lowercase()).collect();
        let numbered = |i: u32| if i == 1 { name.to_owned() } else { format!("{name} {i}") };
        Ok((1..).map(numbered).find(|n| !taken.contains(&n.to_lowercase())).unwrap())
    }

    /// Hyper-V's files stay as they are: the disks are copied and converted.
    fn import_hyperv(&self, path: &Path, hints: Hints) -> Result<Value> {
        let file = match &hyperv::machines(path)[..] {
            [one] => one.clone(),
            [] => return Err(Error::not_found(format!("{} holds no virtual machine.", path.display()))),
            _ => return Err(Error::invalid("This folder holds several machines. Choose the settings file of one.")),
        };
        let mut f = hyperv::inspect(&file, hints)?;
        self.fit_hyperv(&mut f)?;
        let (mut c, disks) = (f.config, f.disks);
        c.name = self.unused_name(&c.name)?;
        let dir = VmDir(unused(&self.0.paths.default_vm_folder()?, &safe_name(&c.name), Some("boxvm")));
        let mut total = 0;
        for (i, from) in &disks {
            let stem = hyperv::disk_name(from);
            let taken: Vec<_> = c.drives.iter().filter_map(|d| d.path.clone()).collect();
            let name = (1..)
                .map(|n| if n == 1 { format!("{stem}.img") } else { format!("{stem} {n}.img") })
                .map(|n| Path::new("Disks").join(n))
                .find(|n| !taken.contains(n))
                .unwrap();
            c.drives[*i].path = Some(name);
            total += disk::open(from)?.size();
        }
        c.validate()?;
        fs::create_dir_all(dir.disks()).map_err(|e| Error::io(format!("Could not create {}", dir.0.display()), e))?;
        let me = self.clone();
        let job = self.0.jobs.spawn(format!("Importing {}", c.name), move |p| {
            let work = |p: &mut Progress| -> Result<()> {
                let mut before = 0;
                for (i, from) in &disks {
                    let to = dir.resolve(c.drives[*i].path.as_deref().unwrap())?;
                    let size = disk::open(from)?.size();
                    let mut report = |done: u64, _: u64| (p.report)(before + done, total);
                    disk::convert(from, &to, Format::Raw, &mut Progress { cancel: p.cancel, report: &mut report })?;
                    before += size;
                }
                dir.save(&c)?;
                me.register(c.id, dir.0.clone())
            };
            if let Err(e) = work(p) {
                // The folder is brand new, so everything in it is ours.
                let _ = fs::remove_dir_all(&dir.0);
                return Err(e);
            }
            me.log(Level::Info, &c, "Imported from Hyper-V.");
            Ok(json!({"id": c.id}))
        });
        Ok(json!({"job": job}))
    }

    pub fn import(&self, folder: &Path, copy: bool, hints: Hints) -> Result<Value> {
        let dir = match &own_machines(folder)[..] {
            [] => return self.import_hyperv(folder, hints),
            [one] => VmDir(one.clone()),
            _ => return Err(Error::invalid("This folder holds several machines. Choose one of them.")),
        };
        let mut c = dir.load()?;
        let switches = self.0.paths.switches()?;
        let unplug = |c: &mut VmConfig| {
            for n in &mut c.nics {
                if n.switch.is_some_and(|s| !switches.iter().any(|x| x.id == s)) {
                    n.switch = None;
                }
            }
        };
        if copy {
            unplug(&mut c);
            c.name = self.unused_name(&c.name)?;
            // It may be the only one there is, so it stays what it was.
            return self.duplicate(dir, c, "Importing", "Created as a copy.".into(), false);
        }
        if self.0.paths.registry()?.machines.iter().any(|m| m.id == c.id) {
            return Err(Error::new("exists", "This machine is already here. Import a copy instead."));
        }
        if self.0.paths.templates()?.machines.iter().any(|m| m.id == c.id) {
            return Err(Error::new("exists", "This is a template. Import a copy, or make a new machine from it."));
        }
        unplug(&mut c);
        dir.save(&c)?;
        self.register(c.id, dir.0)?;
        self.log(Level::Info, &c, "Imported.");
        Ok(json!({"id": c.id}))
    }

    pub fn clone_machine(&self, id: Uuid, name: &str) -> Result<Value> {
        check_name(name)?;
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, "clone it")?;
        let mut c = dir.load()?;
        c.name = name.trim().into();
        self.duplicate(dir, c, "Cloning", "Created as a copy.".into(), true)
    }

    /// Copies a machine into the default folder and gives it a new identity. With
    /// `renew`, a ready-made system in it gets one as well.
    fn duplicate(&self, from: VmDir, mut c: VmConfig, verb: &str, made: String, renew: bool) -> Result<Value> {
        let to = VmDir(unused(&self.0.paths.default_vm_folder()?, &safe_name(&c.name), Some("boxvm")));
        let me = self.clone();
        let old = from.load()?;
        let job = self.0.jobs.spawn(format!("{verb} {}", c.name), move |p| {
            let copied = copy_machine(&from, &old, &to, false, p)?;
            c.drives = copied.drives;
            c.parent_checkpoint = None;
            c.id = Uuid::new_v4();
            c.created_ms = now_ms();
            let taken = me.taken_ports(c.id, &me.0.paths.switches()?)?;
            for n in &mut c.nics {
                n.id = Uuid::new_v4();
                n.mac = random_mac();
                // They lead to the original.
                n.forwards.retain(|f| !taken.iter().any(|(t, _)| t.collides(f)));
            }
            // A twin with the same identity would confuse the guest and the network.
            let _ = fs::remove_file(to.firmware().join("machine-id"));
            let r = if renew { template::renew_first_start(&to, &c) } else { Ok(()) };
            if let Err(e) = r.and_then(|()| to.save(&c)).and_then(|()| me.register(c.id, to.0.clone())) {
                // The folder is brand new, so everything in it is ours.
                let _ = fs::remove_dir_all(&to.0);
                return Err(e);
            }
            me.log(Level::Info, &c, made);
            Ok(json!({"id": c.id}))
        });
        Ok(json!({"job": job}))
    }

    /// Moves a stopped machine's folder somewhere else.
    pub fn relocate(&self, id: Uuid, to: &Path) -> Result<Job> {
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, "move it")?;
        self.require_not_moving(&dir)?;
        let c = dir.load()?;
        fs::create_dir_all(to)?;
        if to.canonicalize()?.starts_with(dir.0.canonicalize()?) {
            return Err(Error::invalid("Choose a folder outside the machine itself."));
        }
        let target = unused(to, &safe_name(&c.name), Some("boxvm"));
        let me = self.clone();
        Ok(self.0.jobs.spawn(format!("Moving {}", c.name), move |p| {
            if fs::rename(&dir.0, &target).is_err() {
                // Another volume: copy everything, and only then remove the original.
                copy_tree(&dir.0, &target, p).inspect_err(|_| {
                    let _ = fs::remove_dir_all(&target);
                })?;
                me.register(c.id, target.clone())?;
                fs::remove_dir_all(&dir.0)?;
            } else {
                me.register(c.id, target.clone())?;
            }
            me.log(Level::Info, &c, format!("Moved to {}.", target.display()));
            Ok(json!({"folder": target}))
        }))
    }

    // ---- Checkpoints -------------------------------------------------------

    pub fn checkpoint(&self, id: Uuid, name: Option<String>, kind: Option<CheckpointKind>) -> Result<Uuid> {
        let dir = self.dir(id)?;
        self.require_own(&dir)?;
        self.require_not_moving(&dir)?;
        let mut c = dir.load()?;
        if !c.checkpoints.enabled {
            return Err(Error::state("Checkpoints are turned off in this machine's settings."));
        }
        let new = Uuid::new_v4();
        let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Checkpoint".into());
        check_name(&name)?;
        let kind = kind.unwrap_or(c.checkpoints.kind);
        match self.state(id, &dir).0 {
            VmState::Off => checkpoint::capture(
                &dir,
                &mut c,
                New { id: new, name: &name, kind, automatic: false, state: None },
            )?,
            VmState::Saved => {
                // Keep the machine saved, and give the checkpoint its own copy.
                let copy = dir.0.join("saved-state.copy");
                let _ = fs::remove_file(&copy);
                disk::clone_file(&dir.saved_state(), &copy)?;
                let r = checkpoint::capture(
                    &dir,
                    &mut c,
                    New { id: new, name: &name, kind: CheckpointKind::Standard, automatic: false, state: Some(&copy) },
                );
                let _ = fs::remove_file(&copy);
                r?;
            }
            VmState::Running | VmState::Paused => {
                let r = Request::Checkpoint { id: new, name: name.clone(), kind, automatic: false };
                ipc::call(&self.0.paths.vm_socket(id), &r)?;
            }
            _ => return Err(Error::state("Wait until the machine has finished what it is doing.")),
        }
        self.log(Level::Info, &c, format!("Checkpoint \"{name}\" created."));
        Ok(new)
    }

    fn with_stopped<T>(
        &self,
        id: Uuid,
        to: &str,
        f: impl FnOnce(&VmDir, &mut VmConfig) -> Result<T>,
    ) -> Result<T> {
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, to)?;
        self.require_own(&dir)?;
        self.require_not_moving(&dir)?;
        let mut c = dir.load()?;
        f(&dir, &mut c)
    }

    // ---- Switches ----------------------------------------------------------

    pub fn save_switch(&self, mut s: Switch) -> Result<Switch> {
        check_name(&s.name)?;
        s.name = s.name.trim().into();
        if s.id.is_nil() {
            s.id = Uuid::new_v4();
        }
        if s.kind == SwitchKind::External && s.interface.as_deref().is_none_or(str::is_empty) {
            return Err(Error::invalid("Choose the network connection the switch should use."));
        }
        if s.kind != SwitchKind::External {
            s.interface = None;
        }
        let _l = self.0.paths.lock()?;
        let mut all = self.0.paths.switches()?;
        if all.iter().any(|x| x.id != s.id && x.name.eq_ignore_ascii_case(&s.name)) {
            return Err(Error::new("exists", format!("There already is a switch called \"{}\".", s.name)));
        }
        if let Some(old) = all.iter_mut().find(|x| x.id == s.id) {
            if (old.kind, &old.interface) != (s.kind, &s.interface) {
                self.require_switch_idle(s.id)?;
            }
            *old = s.clone();
        } else {
            all.push(s.clone());
        }
        write_json(&self.0.paths.switches_file(), &all)?;
        Ok(s)
    }

    fn require_switch_idle(&self, id: Uuid) -> Result<()> {
        for e in self.0.paths.registry()?.machines {
            let dir = VmDir(e.folder);
            let Ok(c) = dir.load() else { continue };
            if c.nics.iter().any(|n| n.switch == Some(id)) && self.state(e.id, &dir).0.is_live() {
                return Err(Error::state(format!("{} is using this switch.", c.name)));
            }
        }
        Ok(())
    }

    pub fn delete_switch(&self, id: Uuid) -> Result<()> {
        self.require_switch_idle(id)?;
        let _l = self.0.paths.lock()?;
        let mut all = self.0.paths.switches()?;
        let before = all.len();
        all.retain(|s| s.id != id);
        if all.len() == before {
            return Err(Error::not_found("That switch does not exist."));
        }
        write_json(&self.0.paths.switches_file(), &all)?;
        for e in self.0.paths.registry()?.machines {
            let dir = VmDir(e.folder);
            let Ok(mut c) = dir.load() else { continue };
            if c.nics.iter().any(|n| n.switch == Some(id)) {
                c.nics.iter_mut().filter(|n| n.switch == Some(id)).for_each(|n| n.switch = None);
                dir.save(&c)?;
            }
        }
        Ok(())
    }

    // ---- Host --------------------------------------------------------------

    pub fn host(&self) -> HostInfo {
        let mut probe = self.probe().clone();
        if !probe.preview {
            let connected = host::connected();
            for i in &mut probe.interfaces {
                i.in_use = connected.contains(&i.id);
            }
            probe.interfaces.sort_by_key(|i| !i.in_use);
        }
        let q = self.qemu();
        let arm = GuestArch::Arm64;
        let arm_tpm = q.as_ref().is_some_and(|q| qemu::tpm_device(&q.program(arm), arm).is_some());
        let mut s = self.0.system.lock().unwrap();
        s.refresh_cpu_usage();
        s.refresh_memory();
        let processors = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let memory_total_mib = s.total_memory() / MIB;
        HostInfo {
            name: System::host_name().unwrap_or_else(|_| "This Mac".into()),
            address: host::address(),
            system: System::long_os_version().unwrap_or_default(),
            arch: std::env::consts::ARCH,
            processors,
            cpu: s.global_cpu_usage(),
            memory_total_mib,
            memory_used_mib: s.used_memory() / MIB,
            memory_reserve_mib: host::RESERVE_MIB,
            shares: Shares::of(processors, memory_total_mib, probe.max_processors, probe.max_memory_mib),
            tpm: q.as_ref().is_some_and(|q| q.swtpm().is_some()),
            arm_tpm,
            qemu: q.map(|q| q.bin.display().to_string()),
            probe,
        }
    }

    // ---- The API used by the app and by other Macs --------------------------

    /// Runs one request, on this Mac or on another one.
    pub fn call_on(&self, host: Option<&str>, method: &str, params: Value) -> Result<Value> {
        match host {
            Some(h) => remote::call(&self.0.paths, h, method, params),
            None => self.call(method, params),
        }
    }

    pub fn call(&self, method: &str, p: Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct AtPath {
            path: PathBuf,
        }
        let paths = &self.0.paths;
        match method {
            "host.info" => out(self.host()),
            "host.settings" => out(json!({
                "settings": paths.settings()?,
                "vm_folder": paths.default_vm_folder()?,
                "disk_folder": paths.default_disk_folder()?,
                "beta_updates": update::beta(paths)?,
                "start_at_login": login::enabled(),
            })),
            "host.save_settings" => {
                #[derive(Deserialize)]
                struct P {
                    settings: HostSettings,
                    start_at_login: Option<bool>,
                }
                let p: P = parse(p)?;
                for f in [&p.settings.vm_folder, &p.settings.disk_folder].into_iter().flatten() {
                    if !f.is_absolute() {
                        return Err(Error::invalid(format!("{} is not a full path.", f.display())));
                    }
                }
                {
                    let _l = paths.lock()?;
                    write_json(&paths.settings_file(), &p.settings)?;
                }
                if let Some(on) = p.start_at_login.filter(|on| *on != login::enabled()) {
                    login::set(on, &sibling("boxolotl")?)?;
                }
                Ok(Value::Null)
            }
            "app.about" => out(crate::about::about()),
            "app.update" => {
                #[derive(Default, Deserialize)]
                #[serde(default)]
                struct P {
                    now: bool,
                }
                out(update::check(paths, parse::<P>(p)?.now)?)
            }
            "app.hide_update" | "app.open_update" | "app.install_update" | "app.finish_update" => {
                #[derive(Deserialize)]
                struct P {
                    tag: String,
                }
                let tag = parse::<P>(p)?.tag;
                match method {
                    "app.open_update" => update::open(&tag)?,
                    "app.hide_update" => update::hide(paths, &tag)?,
                    "app.finish_update" => self.finish_update(&tag)?,
                    _ => {
                        let u = update::wanted(paths, &tag)?;
                        let paths = paths.clone();
                        return out(json!({"job": self.0.jobs.spawn(format!("Loading Boxolotl {}", u.version), move |p| {
                            update::prepare(&paths, &u, p)?;
                            Ok(json!({"ready": true}))
                        })}));
                    }
                }
                Ok(Value::Null)
            }
            "hosts.list" => out(remote::list(paths)?),
            "hosts.add" => {
                let h: RemoteHost = parse(p)?;
                remote::call(paths, &h.address, "host.info", Value::Null)?;
                remote::add(paths, h)?;
                Ok(Value::Null)
            }
            "hosts.remove" => {
                #[derive(Deserialize)]
                struct P {
                    address: String,
                }
                remote::remove(paths, &parse::<P>(p)?.address)?;
                Ok(Value::Null)
            }

            "vms.list" => out(self.machines()?),
            "vm.get" => {
                let ById { id } = parse(p)?;
                let reg = paths.registry()?;
                let folder = reg.folder(id)?;
                let dir = VmDir(folder.clone());
                out(json!({
                    "summary": self.summary(&RegistryEntry { id, folder: folder.clone() }),
                    "config": dir.load()?,
                    "folder": folder,
                    "checkpoints": checkpoint::list(&dir)?,
                }))
            }
            "vm.picture" => {
                let ById { id } = parse(p)?;
                ipc::call(&paths.vm_socket(id), &Request::Picture)
            }
            "vm.type_text" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    text: String,
                }
                let p: P = parse(p)?;
                let text = crate::typing::tidy(&p.text)?;
                ipc::call(&paths.vm_socket(p.id), &Request::TypeText { text })
            }
            "vm.screen_text" => {
                let ById { id } = parse(p)?;
                ipc::call(&paths.vm_socket(id), &Request::ScreenText)
            }
            "usb.list" => {
                let of = self.drives_in_machines()?;
                let one = |d: drives::UsbDrive| {
                    let user = of.iter().find(|(_, _, x)| x.is(&d)).map(|(id, name, _)| json!({"id": id, "name": name}));
                    let mut v = serde_json::to_value(d)?;
                    v["machine"] = json!(user);
                    Ok(v)
                };
                drives::list()?.into_iter().map(one).collect::<Result<Vec<_>>>().map(Value::Array)
            }
            "vm.connect_drive" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    drive: drives::UsbDrive,
                    #[serde(default)]
                    read_only: bool,
                }
                let p: P = parse(p)?;
                if let Some((_, name, _)) = self.drives_in_machines()?.iter().find(|(_, _, x)| x.is(&p.drive)) {
                    return Err(Error::state(format!("\"{name}\" already has \"{}\".", p.drive.name)));
                }
                ipc::call(&paths.vm_socket(p.id), &Request::ConnectDrive { drive: p.drive, read_only: p.read_only })
            }
            "vm.disconnect_drive" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    drive: String,
                }
                let p: P = parse(p)?;
                ipc::call(&paths.vm_socket(p.id), &Request::DisconnectDrive { id: p.drive })
            }
            "vm.send" => self.partner_call(method, p),
            m if m.starts_with("replica.") => self.partner_call(method, p),
            m if m.starts_with("template") => self.template_call(method, p),
            "vm.create" => self.create(parse(p)?),
            "vm.ready_made" => {
                let person = std::env::var("USER").ok().filter(|u| ready::check_user(u).is_ok());
                let keys: Vec<_> = ready::keys().into_iter().map(|(name, key)| json!({"name": name, "key": key})).collect();
                out(json!({"user": person, "keys": keys, "least_gib": ready::LEAST_GIB, "least_desktop_gib": ready::LEAST_DESKTOP_GIB}))
            }
            "vm.update" => {
                let late = self.update(parse(p)?)?;
                Ok(json!({"warning": late}))
            }
            "vm.action" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    action: Action,
                    #[serde(default)]
                    force: bool,
                }
                let p: P = parse(p)?;
                self.act(p.id, p.action, p.force)?;
                Ok(Value::Null)
            }
            "vm.delete" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    #[serde(default)]
                    keep_disks: bool,
                }
                let p: P = parse(p)?;
                self.delete(p.id, p.keep_disks)
            }
            "vm.clone" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    name: String,
                }
                let p: P = parse(p)?;
                self.clone_machine(p.id, &p.name)
            }
            "vm.export" | "vm.move" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    to: PathBuf,
                }
                let p: P = parse(p)?;
                out(json!({"job": if method == "vm.move" {
                    self.relocate(p.id, &p.to)?
                } else {
                    self.export(p.id, &p.to)?
                }}))
            }
            "vm.inspect_import" | "vm.import" => {
                #[derive(Deserialize)]
                struct P {
                    path: PathBuf,
                    #[serde(default)]
                    copy: bool,
                    /// For machines from Hyper-V, which does not store these.
                    guest: Option<GuestOs>,
                    arch: Option<GuestArch>,
                }
                let p: P = parse(p)?;
                let hints = Hints { guest: p.guest, arch: p.arch };
                if method == "vm.import" {
                    self.import(&p.path, p.copy, hints)
                } else {
                    self.inspect_import(&p.path, hints)
                }
            }
            "vm.copy_file" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    from: PathBuf,
                    to: String,
                }
                let p: P = parse(p)?;
                ipc::call(&paths.vm_socket(p.id), &Request::CopyToGuest { from: p.from, to: p.to })
            }

            "checkpoint.create" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    name: Option<String>,
                    kind: Option<CheckpointKind>,
                }
                let p: P = parse(p)?;
                out(json!({"checkpoint": self.checkpoint(p.id, p.name, p.kind)?}))
            }
            "checkpoint.apply" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    checkpoint: Uuid,
                    /// Keep the current state as a new checkpoint first.
                    #[serde(default)]
                    checkpoint_first: bool,
                }
                let p: P = parse(p)?;
                self.with_stopped(p.id, "go back to a checkpoint", |_, _| Ok(()))?;
                if p.checkpoint_first {
                    self.checkpoint(p.id, Some("Before going back".into()), None)?;
                }
                self.with_stopped(p.id, "go back to a checkpoint", |dir, c| {
                    let name = checkpoint::load(dir, p.checkpoint)?.name;
                    checkpoint::apply(dir, c, p.checkpoint)?;
                    self.log(Level::Info, c, format!("Went back to \"{name}\"."));
                    Ok(Value::Null)
                })
            }
            "checkpoint.delete" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    checkpoint: Uuid,
                    #[serde(default)]
                    tree: bool,
                }
                let p: P = parse(p)?;
                let dir = self.dir(p.id)?;
                let mut c = dir.load()?;
                let n = if p.tree {
                    checkpoint::delete_tree(&dir, &mut c, p.checkpoint)?
                } else {
                    checkpoint::delete(&dir, &mut c, p.checkpoint)?;
                    1
                };
                self.log(Level::Info, &c, format!("{n} checkpoint(s) deleted."));
                Ok(json!({"deleted": n}))
            }
            "checkpoint.rename" => {
                #[derive(Deserialize)]
                struct P {
                    id: Uuid,
                    checkpoint: Uuid,
                    name: String,
                }
                let p: P = parse(p)?;
                checkpoint::rename(&self.dir(p.id)?, p.checkpoint, &p.name)?;
                Ok(Value::Null)
            }
            "checkpoint.export" => {
                #[derive(Deserialize)]
                struct P {
                    #[serde(flatten)]
                    which: ByCheckpoint,
                    to: PathBuf,
                }
                let p: P = parse(p)?;
                let dir = self.dir(p.which.id)?;
                let k = checkpoint::load(&dir, p.which.checkpoint)?;
                let name = format!("{} - {}", k.config.name, k.name);
                let to = VmDir(unused(&p.to, &safe_name(&name), Some("boxvm")));
                out(json!({"job": self.0.jobs.spawn(format!("Exporting {name}"), move |_| {
                    checkpoint::materialize(&dir, k.id, &to).inspect_err(|_| {
                        let _ = fs::remove_dir_all(&to.0);
                    })?;
                    Ok(json!({"folder": to.0}))
                })}))
            }

            "switches.list" => out(paths.switches()?),
            "switch.save" => out(self.save_switch(parse(p)?)?),
            "switch.delete" => {
                self.delete_switch(parse::<ById>(p)?.id)?;
                Ok(Value::Null)
            }

            "disk.inspect" => out(disk::inspect(&parse::<AtPath>(p)?.path)?),
            "disk.create" => {
                #[derive(Deserialize)]
                struct P {
                    path: PathBuf,
                    #[serde(default)]
                    size_gib: u64,
                    #[serde(default)]
                    format: Option<Format>,
                    #[serde(default)]
                    layout: Option<Layout>,
                    #[serde(default)]
                    parent: Option<PathBuf>,
                }
                let p: P = parse(p)?;
                let new = disk::NewDisk {
                    format: p.format.unwrap_or(Format::Raw),
                    layout: p.layout.unwrap_or(Layout::Dynamic),
                    size: p.size_gib.checked_mul(GIB).ok_or_else(|| Error::invalid("That disk is too large."))?,
                    parent: p.parent,
                };
                out(json!({"job": self.0.jobs.spawn(format!("Creating {}", file_name(&p.path)), move |pr| {
                    disk::create_as(&p.path, &new, pr)?;
                    out(disk::inspect(&p.path)?)
                })}))
            }
            "disk.clone" | "disk.convert" => {
                #[derive(Deserialize)]
                struct P {
                    from: PathBuf,
                    to: PathBuf,
                    format: Option<Format>,
                    #[serde(default)]
                    layout: Option<Layout>,
                }
                let p: P = parse(p)?;
                self.require_unused(&p.from, None)?;
                let convert = method == "disk.convert";
                let title = format!("{} {}", if convert { "Converting" } else { "Copying" }, file_name(&p.from));
                out(json!({"job": self.0.jobs.spawn(title, move |pr| {
                    if convert {
                        let format = p.format.unwrap_or(Format::Raw);
                        match p.layout {
                            Some(l) => disk::convert_to(&p.from, &p.to, format, l, pr)?,
                            None => disk::convert(&p.from, &p.to, format, pr)?,
                        }
                    } else {
                        disk::clone_file(&p.from, &p.to)?;
                    }
                    out(disk::inspect(&p.to)?)
                })}))
            }
            "disk.resize" => {
                #[derive(Deserialize)]
                struct P {
                    path: PathBuf,
                    size_gib: u64,
                }
                let p: P = parse(p)?;
                self.require_changeable(&p.path)?;
                let size = p.size_gib.checked_mul(GIB).ok_or_else(|| Error::invalid("That disk is too large."))?;
                out(json!({"job": self.0.jobs.spawn(format!("Resizing {}", file_name(&p.path)), move |pr| {
                    disk::resize(&p.path, size, pr)?;
                    out(disk::inspect(&p.path)?)
                })}))
            }
            "disks.list" => self.disks(),
            "disk.merge" => {
                let AtPath { path } = parse(p)?;
                out(json!({"job": self.merge(path)?}))
            }
            "disk.reconnect" => {
                #[derive(Deserialize)]
                struct P {
                    path: PathBuf,
                    parent: PathBuf,
                    /// Accept a parent the child was not made from.
                    #[serde(default)]
                    any: bool,
                }
                let p: P = parse(p)?;
                self.require_changeable(&p.path)?;
                disk::reconnect(&p.path, &p.parent, p.any)?;
                out(disk::inspect(&p.path)?)
            }
            "disk.compact" => {
                let AtPath { path } = parse(p)?;
                self.require_unused(&path, None)?;
                out(json!({"job": self.0.jobs.spawn(format!("Compacting {}", file_name(&path)), move |pr| {
                    Ok(json!({"freed": disk::compact(&path, pr)?}))
                })}))
            }

            "jobs.list" => out(self.0.jobs.list()),
            "jobs.cancel" => {
                self.0.jobs.cancel(parse::<ById>(p)?.id)?;
                Ok(Value::Null)
            }
            "jobs.clear" => {
                self.0.jobs.clear();
                Ok(Value::Null)
            }
            "events.list" => out(events::recent(&paths.events(), 500)),
            _ => Err(Error::new("bad_request", format!("Unknown request {method}."))),
        }
    }

    /// The machines, running or not, that have this disk.
    fn users(&self, path: &Path) -> Result<Vec<(VmDir, VmConfig)>> {
        let mut all = Vec::new();
        for e in self.0.paths.registry()?.machines {
            let dir = VmDir(e.folder);
            let Ok(c) = dir.load() else { continue };
            let uses = c
                .drives
                .iter()
                .filter(|d| d.kind == DriveKind::Hard)
                .filter_map(|d| dir.resolve(d.path.as_ref()?).ok())
                .any(|p| same_file(&p, path));
            if uses {
                all.push((dir, c));
            }
        }
        Ok(all)
    }

    /// Saved memory only fits the disks as they were.
    fn require_changeable(&self, path: &Path) -> Result<()> {
        for (dir, c) in self.users(path)? {
            let state = self.state(c.id, &dir).0;
            if state.is_live() || state == VmState::Saved {
                return Err(Error::state(format!(
                    "{} {} this disk. Shut it down first.",
                    c.name,
                    if state == VmState::Saved { "has a saved state that needs" } else { "is using" }
                )));
            }
        }
        Ok(())
    }

    /// The hard disks of all machines. The Finder does not show them, because
    /// a machine looks like one file there.
    fn disks(&self) -> Result<Value> {
        let mut all = Vec::new();
        for m in self.0.paths.registry()?.machines {
            let dir = VmDir(m.folder);
            let Ok(c) = dir.load() else { continue };
            for d in c.drives.iter().filter(|d| d.kind == DriveKind::Hard) {
                if let Some(p) = d.path.as_ref().and_then(|p| dir.resolve(p).ok()) {
                    all.push(json!({"machine": c.name, "path": p}));
                }
            }
        }
        all.sort_by_key(|d| d["machine"].as_str().unwrap_or_default().to_lowercase());
        Ok(Value::Array(all))
    }

    /// Merges a differencing disk into its parent. Machines that had the child
    /// get the parent instead, and the child goes to the Trash.
    fn merge(&self, child: PathBuf) -> Result<Job> {
        let parent = disk::parent_of(&child)?;
        self.require_changeable(&child)?;
        self.require_changeable(&parent)?;
        let me = self.clone();
        Ok(self.0.jobs.spawn(format!("Merging {}", file_name(&child)), move |pr| {
            disk::merge(&child, pr)?;
            for (dir, mut c) in me.users(&child)? {
                for d in &mut c.drives {
                    if d.path.as_deref().and_then(|p| dir.resolve(p).ok()).is_some_and(|p| same_file(&p, &child)) {
                        d.path = Some(dir.relative(&parent));
                    }
                }
                dir.save(&c)?;
                me.log(Level::Info, &c, format!("Uses {} after a merge.", file_name(&parent)));
            }
            let trash = me.trash(&child)?;
            Ok(json!({"parent": parent, "trash": trash}))
        }))
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// What a machine's process wrote before it ended without being told to.
fn last_words(dir: &VmDir) -> Option<String> {
    let log = fs::read_to_string(dir.log()).ok()?;
    // Lists of addresses only help with the program's source code at hand.
    let useful = |l: &&str| l.starts_with(|c: char| c.is_alphabetic() || c == '*' || c == '[');
    let mut lines: Vec<String> =
        log.lines().map(str::trim).filter(useful).rev().take(6).map(|l| l.chars().take(400).collect()).collect();
    lines.reverse();
    (!lines.is_empty()).then(|| format!("The machine's process ended unexpectedly. It last said:\n{}", lines.join("\n")))
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Another program installed in the same folder as this one.
fn sibling(name: &str) -> Result<PathBuf> {
    let mut p = std::env::current_exe()?;
    // The command may be a link in /usr/local/bin.
    #[cfg(unix)]
    if let Ok(real) = p.canonicalize() {
        p = real;
    }
    p.set_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    Ok(p)
}

fn move_path(from: &Path, to: &Path) -> Result<()> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let none = AtomicBool::new(false);
    copy_tree(from, to, &mut Progress { cancel: &none, report: &mut |_, _| {} })?;
    fs::remove_dir_all(from).map_err(Into::into)
}

/// Copies a folder file by file. Files on the same APFS volume are cloned.
fn copy_tree(from: &Path, to: &Path, p: &mut Progress) -> Result<()> {
    fn walk(d: &Path, all: &mut Vec<(PathBuf, u64)>) -> Result<()> {
        for e in fs::read_dir(d)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                walk(&e.path(), all)?;
            } else if t.is_file() {
                all.push((e.path(), e.metadata()?.len()));
            }
        }
        Ok(())
    }
    let mut all = Vec::new();
    walk(from, &mut all)?;
    let total: u64 = all.iter().map(|f| f.1).sum();
    let mut done = 0;
    fs::create_dir_all(to)?;
    for (f, len) in all {
        p.step(done, total)?;
        disk::clone_file(&f, &to.join(f.strip_prefix(from).unwrap()))?;
        done += len;
    }
    p.step(total, total)
}

/// Copies a machine and pulls disks from elsewhere into its new folder.
fn copy_machine(from: &VmDir, c: &VmConfig, to: &VmDir, everything: bool, p: &mut Progress) -> Result<VmConfig> {
    let r = (|| {
        let mut c = c.clone();
        fs::create_dir_all(to.disks())?;
        let hard: Vec<usize> = (0..c.drives.len()).filter(|&i| c.drives[i].kind == DriveKind::Hard).collect();
        for (k, &i) in hard.iter().enumerate() {
            p.step(k as u64, hard.len() as u64 + 1)?;
            let src = from.resolve(c.drives[i].path.as_deref().unwrap_or(Path::new("")))?;
            let stem = src.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let ext = src.extension().map_or_else(|| "img".into(), |e| e.to_string_lossy().into_owned());
            let dst = unused(&to.disks(), &stem, Some(&ext));
            disk::clone_file(&src, &dst)?;
            c.drives[i].path = Some(to.relative(&dst));
        }
        if from.firmware().is_dir() {
            checkpoint::clone_tree(&from.firmware(), &to.firmware())?;
        }
        if everything {
            if from.checkpoints().is_dir() {
                checkpoint::clone_tree(&from.checkpoints(), &to.checkpoints())?;
            }
            if from.saved_state().is_file() {
                disk::clone_file(&from.saved_state(), &to.saved_state())?;
            }
        }
        to.save(&c)?;
        p.step(1, 1)?;
        Ok(c)
    })();
    if r.is_err() {
        let _ = fs::remove_dir_all(&to.0);
    }
    r
}

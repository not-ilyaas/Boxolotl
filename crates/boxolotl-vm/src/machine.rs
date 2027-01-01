//! The supervisor of one running machine. It owns the state, so the engines
//! only have to carry out single steps.

use crate::awake;
use crate::drives::{self, Taken};
use crate::engine::{Engine, Link, Stopped, Usage};
use crate::ports::{Adapter, Ports};
use boxolotl_core::agent::Agent;
use boxolotl_core::checkpoint::{self, New};
use boxolotl_core::disk::allocated_bytes;
use boxolotl_core::events::{self, Level};
use boxolotl_core::drives::UsbDrive;
use boxolotl_core::ipc::{self, DrivePort, DriveState, GuestInfo, Request, Status};
use boxolotl_core::manager::{boot, partner};
use boxolotl_core::memory::{Pressure, next_target};
use boxolotl_core::model::{CheckpointKind, EngineKind, GuestOs, StopAction, SwitchKind, VmConfig, VmState};
use boxolotl_core::net::relay::Find;
use boxolotl_core::store::{Paths, VmDir};
use boxolotl_core::{Error, Result, now_ms};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

struct Inner {
    state: VmState,
    /// When the state last changed.
    changed: Instant,
    since: Option<Instant>,
    config: VmConfig,
    progress: Option<f64>,
    usage: Usage,
    memory_mib: u64,
    heartbeat: Option<bool>,
    guest: Option<GuestInfo>,
    /// The guest slept, so its clock is behind.
    clock_is_late: bool,
    /// This Mac is going down; remember that the machine was on.
    host_stopping: bool,
    /// Someone asked the guest to shut down.
    asked: bool,
    awake: bool,
}

/// A USB drive that the machine has. The Mac gets it back when this is gone.
struct Connected {
    state: DriveState,
    _claim: File,
}

type GuestAgent = Agent<Box<dyn Link>>;

pub struct Machine {
    paths: Paths,
    dir: VmDir,
    preview: bool,
    engine: Box<dyn Engine>,
    inner: Mutex<Inner>,
    agent: Mutex<Option<GuestAgent>>,
    ports: Ports,
    opening: Mutex<()>,
    drives: Mutex<Vec<Connected>>,
    me: Weak<Self>,
    /// Held while a step that changes the state is going on.
    busy: Mutex<()>,
    _lock: File,
}

const FROM_OFF: &str = "The machine is not running.";
/// No system is up and down again in this time unless something is wrong.
const EARLY: Duration = Duration::from_secs(15);

impl Machine {
    pub fn new(paths: Paths, dir: VmDir, config: VmConfig, engine: Box<dyn Engine>, preview: bool, lock: File) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            ports: Ports::default(),
            opening: Mutex::default(),
            drives: Mutex::default(),
            paths,
            dir,
            preview,
            engine,
            agent: Mutex::new(None),
            busy: Mutex::new(()),
            _lock: lock,
            inner: Mutex::new(Inner {
                state: VmState::Off,
                changed: Instant::now(),
                since: None,
                memory_mib: config.memory.ceiling_mib(),
                config,
                progress: None,
                usage: Usage::default(),
                heartbeat: None,
                guest: None,
                clock_is_late: false,
                host_stopping: false,
                asked: false,
                awake: false,
            }),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn state(&self) -> VmState {
        self.inner().state
    }
    fn set(&self, s: VmState) {
        let mut i = self.inner();
        i.state = s;
        i.changed = Instant::now();
    }

    /// Where the memory goes while it is being saved.
    fn new_saved_state(&self) -> PathBuf {
        self.dir.0.join("saved-state.new")
    }
    fn log(&self, level: Level, message: impl Into<String>) {
        let (id, name) = {
            let i = self.inner();
            (i.config.id, i.config.name.clone())
        };
        events::append(&self.paths.events(), level, Some((id, &name)), message);
    }

    fn busy(&self) -> Result<MutexGuard<'_, ()>> {
        match self.busy.try_lock() {
            Ok(g) => Ok(g),
            Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) => {
                Err(Error::state("The machine is still busy with the last step. Try again in a moment."))
            }
        }
    }

    /// Waits for its turn, but not longer than `limit`.
    fn busy_within(&self, limit: Duration) -> Result<MutexGuard<'_, ()>> {
        let end = Instant::now() + limit;
        loop {
            match self.busy() {
                Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                r => return r,
            }
        }
    }

    pub fn handle(self: &Arc<Self>, r: Request) -> Result<Value> {
        match r {
            Request::Status => return Ok(serde_json::to_value(self.status())?),
            Request::Start => self.start()?,
            Request::Pause => self.pause()?,
            Request::Resume => self.resume()?,
            Request::ShutDown => self.shut_down()?,
            Request::TurnOff => self.turn_off()?,
            Request::Reset => self.reset()?,
            Request::Save => self.save()?,
            Request::Connect => {
                if !self.state().is_live() {
                    return Err(Error::state(FROM_OFF));
                }
                self.engine.connect()?;
            }
            Request::ScreenSharing => {
                if !self.state().is_live() {
                    return Err(Error::state(FROM_OFF));
                }
                self.engine.screen_sharing()?;
            }
            Request::Checkpoint { id, name, kind, automatic } => self.checkpoint(id, &name, kind, automatic)?,
            Request::Reload => {
                let c = self.dir.load()?;
                let old = std::mem::replace(&mut self.inner().config, c.clone());
                self.open_ports();
                if self.state().is_live()
                    && let Err(e) = self.engine.apply(&old, &c)
                {
                    let warning = format!("Some settings only apply after the next start. {}", e.message);
                    self.log(Level::Warning, warning.clone());
                    return Ok(json!({"warning": warning}));
                }
            }
            Request::CopyToGuest { from, to } => return self.copy_to_guest(from, &to),
            Request::TypeText { text } => self.type_text(&text)?,
            Request::ScreenText => return Ok(json!({"text": self.screen_text()?})),
            Request::ConnectDrive { drive, read_only } => self.connect_drive(&drive, read_only)?,
            Request::DisconnectDrive { id } => self.disconnect_drive(&id)?,
            Request::Snapshot => {
                let _b = self.busy()?;
                let (c, to) = (self.dir.load()?, partner::outgoing(&self.dir));
                self.held(c.integration.backup, None, || checkpoint::snapshot(&self.dir, &c, &to))?;
            }
            Request::Picture => {
                if !matches!(self.state(), VmState::Running | VmState::Paused) {
                    return Err(Error::state(FROM_OFF));
                }
                let p = self.engine.picture()?;
                return Ok(json!({"mime": p.mime, "data": boxolotl_core::agent::base64(&p.data)}));
            }
        }
        Ok(Value::Null)
    }

    fn status(&self) -> Status {
        // Before the lock, because it may have to wait for the main thread.
        let clipboard = matches!(self.state(), VmState::Running | VmState::Paused).then(|| self.engine.clipboard()).flatten();
        // Also before it: a port that is closing may need the lock.
        let ports = self.ports.status();
        let drives = self.connected().iter().map(|d| d.state.clone()).collect();
        let config = self.inner().config.clone();
        let drive_port = self.engine.drive_port(&config);
        let i = self.inner();
        Status {
            state: i.state,
            uptime_ms: i.since.map_or(0, |s| s.elapsed().as_millis() as u64),
            cpu: i.usage.cpu.filter(|_| i.state == VmState::Running),
            memory_assigned_mib: i.memory_mib,
            memory_used_mib: i.usage.memory_mib,
            heartbeat: i.heartbeat,
            guest: i.guest.clone(),
            progress: i.progress,
            saving_ms: (i.state == VmState::Saving).then(|| i.changed.elapsed().as_millis() as u64),
            saved_bytes: (i.state == VmState::Saving)
                // It gets its final name when it is complete.
                .then(|| fs::metadata(self.new_saved_state()).or_else(|_| fs::metadata(self.dir.saved_state())).ok())
                .flatten()
                .map(|m| allocated_bytes(&m)),
            awake: i.awake,
            clipboard,
            ports,
            drives,
            drive_port,
            preview: self.preview,
        }
    }

    // ---- Life cycle ------------------------------------------------------

    fn start(self: &Arc<Self>) -> Result<()> {
        let _b = self.busy()?;
        if self.state() != VmState::Off {
            return Err(Error::state("The machine is already on."));
        }
        self.set(VmState::Starting);
        if let Err(e) = fs::write(self.dir.running_marker(), "running") {
            self.finish(VmState::Off);
            return Err(Error::io("Could not write to the machine's folder", e));
        }
        let image = self.inner().config.pending_restore_image.clone();
        if let Some(image) = image {
            self.set(VmState::Installing);
            self.inner().progress = Some(0.0);
            self.log(Level::Info, "Installing macOS.");
            let me = self.clone();
            std::thread::spawn(move || me.install(image));
            return Ok(());
        }
        self.boot().inspect_err(|_| self.finish(VmState::Off))
    }

    fn boot(&self) -> Result<()> {
        // Saved memory fits the disks only once. Put it aside first, so it can
        // never be used a second time.
        let saved = self.dir.saved_state();
        let used = self.dir.0.join("saved-state.used");
        let restore = saved.is_file();
        if restore {
            fs::rename(&saved, &used)?;
        }
        if let Err(e) = self.engine.start(restore.then_some(used.as_path())) {
            if restore {
                fs::rename(&used, &saved)?;
                return Err(Error::new(
                    &e.code,
                    format!(
                        "{}. The saved state is still there. Delete it to start the machine fresh.",
                        e.message.trim_end_matches('.')
                    ),
                ));
            }
            return Err(e);
        }
        let _ = fs::remove_file(&used);
        {
            let mut i = self.inner();
            i.state = VmState::Running;
            i.since = Some(Instant::now());
            i.clock_is_late = restore;
        }
        self.log(Level::Info, if restore { "Restored from its saved state." } else { "Started." });
        self.open_ports();
        Ok(())
    }

    /// Makes this Mac's ports lead to the machine as its settings say. The
    /// machine runs without them too.
    fn open_ports(&self) {
        // One at a time, so that the newest settings win.
        let _turn = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        let c = self.inner().config.clone();
        let on = matches!(self.state(), VmState::Running | VmState::Paused);
        if !on || c.nics.iter().all(|n| n.forwards.is_empty()) && self.ports.status().is_empty() {
            return;
        }
        let switches = self.paths.switches().unwrap_or_default();
        let nat = |id| switches.iter().any(|s| Some(s.id) == id && s.kind == SwitchKind::Nat);
        let wanted: Vec<Adapter> = c
            .nics
            .iter()
            .enumerate()
            .filter(|(_, n)| nat(n.switch) && !n.forwards.is_empty())
            .map(|(place, nic)| Adapter { place, nic, find: self.finder(&nic.mac) })
            .collect();
        for problem in self.ports.set(&wanted, &*self.engine) {
            self.log(Level::Warning, problem);
        }
    }

    /// Finds the machine's address again when it was not there, or after a while.
    fn finder(&self, mac: &str) -> Find {
        #[derive(Default)]
        struct Known {
            all: Vec<Ipv4Addr>,
            looked: Option<Instant>,
            asked: Option<Instant>,
        }
        let (me, mac) = (self.me.clone(), mac.to_lowercase());
        let known: Mutex<Known> = Mutex::default();
        Arc::new(move |again| {
            let mut k = known.lock().unwrap_or_else(|e| e.into_inner());
            // Whoever knocks at the port cannot keep the machine busy with it.
            let (last, enough) = match again {
                true => (k.asked, 5),
                false => (k.looked, if k.all.is_empty() { 2 } else { 20 }),
            };
            if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(enough))
                && let Some(me) = me.upgrade()
            {
                k.all = me.addresses(&mac, again);
                k.looked = Some(Instant::now());
                if again {
                    k.asked = k.looked;
                }
            }
            k.all.clone()
        })
    }

    fn addresses(&self, mac: &str, ask: bool) -> Vec<Ipv4Addr> {
        if ask
            && self.state() == VmState::Running
            && self.inner().config.integration.data_exchange
            && let Ok(info) = self.with_agent(GuestAgent::info)
        {
            self.inner().guest = Some(info);
        }
        let said = self.inner().guest.as_ref().map(|g| g.adapters.clone()).unwrap_or_default();
        let mut all: Vec<_> = said.into_iter().filter(|(m, _)| m == mac).map(|(_, ip)| ip).collect();
        all.extend(self.engine.addresses(mac));
        all
    }

    fn install(self: &Arc<Self>, image: PathBuf) {
        let _b = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        let r = self
            .engine
            .install(&image, &|p| self.inner().progress = Some(p.clamp(0.0, 1.0)))
            .and_then(|()| {
                let mut c = self.dir.load()?;
                c.pending_restore_image = None;
                self.dir.save(&c)?;
                {
                    let mut i = self.inner();
                    i.config = c;
                    i.progress = None;
                    i.state = VmState::Starting;
                }
                self.log(Level::Info, "macOS is installed.");
                self.boot()
            });
        if let Err(e) = r {
            self.trouble(Level::Error, format!("macOS could not be installed. {}", e.message));
            self.finish(VmState::Off);
        }
    }

    fn pause(&self) -> Result<()> {
        let _b = self.busy()?;
        if self.state() != VmState::Running {
            return Err(Error::state("Only a running machine can be paused."));
        }
        self.step(VmState::Pausing, VmState::Paused, || self.engine.pause())?;
        self.log(Level::Info, "Paused.");
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        let _b = self.busy()?;
        if self.state() != VmState::Paused {
            return Err(Error::state("The machine is not paused."));
        }
        self.step(VmState::Resuming, VmState::Running, || self.engine.resume())?;
        self.inner().clock_is_late = true;
        self.log(Level::Info, "Resumed.");
        Ok(())
    }

    /// Goes back to the old state when the step fails.
    fn step(&self, during: VmState, after: VmState, f: impl FnOnce() -> Result<()>) -> Result<()> {
        let before = self.state();
        self.set(during);
        let r = f();
        self.set(if r.is_ok() { after } else { before });
        r
    }

    fn shut_down(&self) -> Result<()> {
        if self.state() != VmState::Running {
            return Err(Error::state("Only a running machine can shut down by itself."));
        }
        let polite = {
            let mut i = self.inner();
            i.asked = true;
            i.config.integration.shutdown
        };
        // The agent is certain; a power button may be ignored.
        if polite && self.with_agent(|a| a.ping().then(|| a.shutdown()).ok_or_else(no_agent)?).is_ok() {
            return Ok(());
        }
        self.engine.power_button()
    }

    fn turn_off(&self) -> Result<()> {
        // Pulling the plug has to work even when another step hangs.
        let _b = self.busy_within(Duration::from_secs(5));
        if !self.state().is_live() {
            return Err(Error::state(FROM_OFF));
        }
        self.step(VmState::Stopping, VmState::Stopping, || self.engine.turn_off())?;
        self.log(Level::Info, "Turned off.");
        self.finish(VmState::Off);
        Ok(())
    }

    fn reset(&self) -> Result<()> {
        let _b = self.busy()?;
        let s = self.state();
        if !matches!(s, VmState::Running | VmState::Paused) {
            return Err(Error::state(FROM_OFF));
        }
        self.step(VmState::Starting, VmState::Running, || self.engine.reset())?;
        let mut i = self.inner();
        i.since = Some(Instant::now());
        i.asked = false;
        i.heartbeat = None;
        i.guest = None;
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let _b = self.busy()?;
        self.require_no_drives("save it")?;
        self.save_now()
    }

    /// The caller holds the `busy` lock.
    fn save_now(&self) -> Result<()> {
        let before = self.state();
        if !matches!(before, VmState::Running | VmState::Paused) {
            return Err(Error::state(FROM_OFF));
        }
        self.engine.can_save()?;
        let tmp = self.new_saved_state();
        let begin = Instant::now();
        self.set(VmState::Saving);
        let r = (|| {
            if before == VmState::Running {
                self.engine.pause()?;
            }
            self.engine.save(&tmp)?;
            fs::rename(&tmp, self.dir.saved_state())?;
            Ok::<_, Error>(())
        })();
        if let Err(e) = r {
            let _ = fs::remove_file(&tmp);
            if before == VmState::Running {
                self.engine.resume()?;
            }
            self.set(before);
            return Err(e);
        }
        let size = fs::metadata(self.dir.saved_state()).map_or(0, |m| allocated_bytes(&m)).div_ceil(1 << 20);
        let took = begin.elapsed().as_secs_f32();
        // The disks must not change any more, or the saved memory is worthless.
        if let Err(e) = self.engine.turn_off() {
            self.log(Level::Warning, format!("The machine was saved, but did not stop cleanly: {}", e.message));
        }
        self.log(Level::Info, format!("Saved and turned off. Its memory took {size} MB and {took:.1} seconds."));
        self.finish(VmState::Saved);
        Ok(())
    }

    fn checkpoint(&self, id: Uuid, name: &str, kind: CheckpointKind, automatic: bool) -> Result<()> {
        let _b = self.busy()?;
        let with_memory = kind == CheckpointKind::Standard;
        if with_memory {
            self.require_no_drives("take a checkpoint with its memory")?;
        }
        let mut c = self.dir.load()?;
        let tmp = self.new_saved_state();
        let state = with_memory.then_some(tmp.as_path());
        let r = self.held(!with_memory && c.integration.backup, state, || {
            checkpoint::capture(&self.dir, &mut c, New { id, name, kind, automatic, state })
        });
        let _ = fs::remove_file(&tmp);
        r?;
        self.inner().config = c;
        Ok(())
    }

    /// Runs `work` while nothing changes the disks, and saves the memory before
    /// it if asked to. The order matters: freeze, pause, memory, disks, resume,
    /// thaw. The caller holds the `busy` lock.
    fn held(&self, freeze: bool, memory: Option<&Path>, work: impl FnOnce() -> Result<()>) -> Result<()> {
        let before = self.state();
        if !matches!(before, VmState::Running | VmState::Paused) {
            return Err(Error::state(FROM_OFF));
        }
        if memory.is_some() {
            self.engine.can_save()?;
        }
        let running = before == VmState::Running;
        let frozen = freeze && running && self.with_agent(|a| a.freeze()).is_ok();
        let mut paused = false;
        let r = (|| {
            if running {
                self.set(VmState::Pausing);
                self.engine.pause()?;
                paused = true;
            }
            if let Some(m) = memory {
                self.set(VmState::Saving);
                self.engine.save(m)?;
            }
            work()
        })();
        let resumed = if paused { self.engine.resume() } else { Ok(()) };
        self.set(if resumed.is_ok() { before } else { VmState::Paused });
        if frozen {
            // A guest that stays frozen looks dead, so do not give up quickly.
            let thawed = (0..5).any(|_| self.with_agent(|a| a.thaw()).is_ok());
            if !thawed {
                self.log(Level::Error, "The guest's disks may still be frozen. Reset the machine if it hangs.");
            }
        }
        r?;
        resumed?;
        self.inner().clock_is_late |= memory.is_some();
        Ok(())
    }

    /// Records the end and lets the process go once the answer is out.
    fn finish(&self, state: VmState) {
        let (id, keep) = {
            let mut i = self.inner();
            i.state = state;
            i.since = None;
            (i.config.id, i.host_stopping)
        };
        if !keep {
            let _ = fs::remove_file(self.dir.running_marker());
        }
        let _ = fs::remove_file(self.paths.vm_socket(id));
        let _ = fs::remove_file(self.paths.serial_socket(id));
        // The last changes still have to reach the replica.
        if !keep && partner::active(&self.dir) {
            self.replicate(id, "last");
        }
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        });
    }

    /// In a process of its own: it goes on when this one ends, and trouble
    /// with the network never reaches the machine.
    fn replicate(&self, id: Uuid, when: &str) {
        if let Ok(me) = ipc::worker() {
            let _ = ipc::spawn_detached(&me, &me, &["replicate", &id.to_string(), when], &self.paths, None);
        }
    }

    /// The engine reports that the machine stopped by itself.
    pub fn stopped(&self, why: Stopped) {
        // Expected while Boxolotl itself is stopping or saving it.
        if matches!(self.state(), VmState::Off | VmState::Saved | VmState::Stopping | VmState::Saving) {
            return;
        }
        match why {
            Stopped::ByGuest => {
                let (on, asked, c) = {
                    let i = self.inner();
                    (i.since.map_or(Duration::ZERO, |s| s.elapsed()), i.asked, i.config.clone())
                };
                if asked || on >= EARLY {
                    self.log(Level::Info, "Shut down.");
                } else {
                    let why = boot::why_it_ended(&self.dir, &c);
                    self.trouble(Level::Warning, format!("Stopped by itself after {:.1} seconds. {why}", on.as_secs_f32()));
                }
            }
            Stopped::Failed(e) => self.trouble(Level::Error, format!("Stopped because of an error. {e}")),
        }
        self.finish(VmState::Off);
    }

    /// Something the user has to know the next time they look at the machine.
    fn trouble(&self, level: Level, what: String) {
        let _ = fs::write(self.dir.trouble(), &what);
        self.log(level, what);
    }

    /// The zoom was changed in the machine's window.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn keep_zoom(&self, percent: u32) {
        // A checkpoint changes the same file.
        let _b = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.dir.load().and_then(|mut c| {
            c.display.zoom = percent;
            self.dir.save(&c)
        });
        match r {
            Ok(()) => self.inner().config.display.zoom = percent,
            Err(e) => self.log(Level::Warning, format!("The zoom was not saved. {}", e.message)),
        }
    }

    /// Whether the guest's screen can have another size than its window.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn has_zoom(&self) -> bool {
        let i = self.inner();
        let c = &i.config;
        let can = if c.engine == EngineKind::Apple { c.guest != GuestOs::MacOs } else { c.resizes() };
        can && c.display.auto_resize
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn guest_is_mac(&self) -> bool {
        self.inner().config.guest == GuestOs::MacOs
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn guest_is_windows(&self) -> bool {
        self.inner().config.guest == GuestOs::Windows
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn runs_in_qemu(&self) -> bool {
        self.inner().config.engine == EngineKind::Qemu
    }

    /// Whether its memory can be written to the disk, to go on later.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn can_save(&self) -> bool {
        !self.has_drives() && self.engine.can_save().is_ok()
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn insert_clipboard_disc(&self) -> Result<()> {
        if self.state() != VmState::Running {
            return Err(Error::state(FROM_OFF));
        }
        self.engine.insert_clipboard_disc()
    }

    /// Whether the guest gets shortcuts like ⌘C instead of our own menus.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn captures_keys(&self) -> bool {
        self.paths.settings().unwrap_or_default().capture_system_keys
    }

    /// Another program wants this one to end because its window was closed.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn stays_on(&self, who: &str) {
        // Such programs ask again and again. Once is enough to know.
        static KNOWN: AtomicBool = AtomicBool::new(false);
        if !KNOWN.swap(true, Ordering::Relaxed) {
            self.log(
                Level::Info,
                format!("{who} asked this machine to quit because its window is closed. It keeps running."),
            );
        }
    }

    /// The user logs out or this computer shuts down.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn host_stopping(&self) {
        // macOS says it with a quit event, and to a program that it does not
        // wait for also with a signal. The second must not disturb the first.
        if std::mem::replace(&mut self.inner().host_stopping, true) {
            return;
        }
        if self.state().is_live() {
            self.log(Level::Info, "This Mac is shutting down or its user logs out, so the machine ends too.");
            let _ = fs::write(self.dir.running_marker(), "host-stop");
        }
        // Someone may be saving it already, or taking a checkpoint.
        let turn = self.busy_within(Duration::from_secs(120));
        if !self.state().is_live() {
            // Whoever ended it may still wait for the answer.
            std::thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        }
        let action = self.inner().config.automation.stop;
        if action == StopAction::Save {
            // With a USB drive it shuts down, which also writes everything to
            // the drive that still has to go there.
            match turn.and_then(|_turn| self.require_no_drives("save it").and_then(|()| self.save_now())) {
                Ok(()) => return,
                Err(e) => self.log(Level::Warning, format!("Shutting down instead of saving. {}", e.message)),
            }
        } else {
            drop(turn);
        }
        if action != StopAction::TurnOff && self.shut_down_and_wait() {
            return;
        }
        if self.turn_off().is_err() {
            std::process::exit(1);
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn shut_down_and_wait(&self) -> bool {
        if self.state() == VmState::Paused && self.resume().is_err() {
            return false;
        }
        if self.shut_down().is_err() {
            return false;
        }
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if !self.state().is_live() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    // ---- USB drives --------------------------------------------------------

    fn connected(&self) -> MutexGuard<'_, Vec<Connected>> {
        self.drives.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn has_drives(&self) -> bool {
        !self.connected().is_empty()
    }

    /// Saved memory needs the same devices again, and nobody knows whether the
    /// drive will be there.
    fn require_no_drives(&self, to: &str) -> Result<()> {
        match self.connected().first() {
            None => Ok(()),
            Some(d) => Err(Error::state(format!(
                "The machine has the USB drive \"{}\". Eject it in the machine and disconnect it to {to}.",
                d.state.drive.name
            ))),
        }
    }

    fn connect_drive(&self, wanted: &UsbDrive, read_only: bool) -> Result<()> {
        if self.state() != VmState::Running {
            return Err(Error::state("Start the machine first. It takes USB drives while it runs."));
        }
        let config = self.inner().config.clone();
        match self.engine.drive_port(&config) {
            DrivePort::Ready => {}
            DrivePort::NextStart => {
                return Err(Error::state(
                    "The machine gets its port for USB drives at the next start. Shut it down, not just save it, and start it again.",
                ));
            }
            DrivePort::Off => {
                return Err(Error::state(
                    "Turn on \"Take USB drives while it runs\" in this machine's settings under Disks, shut it down and start it again.",
                ));
            }
            DrivePort::TooOld => return Err(Error::unsupported("This needs macOS 15 or newer on this Mac.")),
        }
        // This waits for the user, so nothing else may wait for it.
        let Taken { drive, file, claim } = drives::take(&self.paths, wanted, read_only, &config.name)?;
        let _b = self.busy_within(Duration::from_secs(60))?;
        if self.state() != VmState::Running {
            return Err(Error::state("The machine does not run any more, so it did not get the drive."));
        }
        self.engine.plug_drive(&drive, file, read_only)?;
        self.log(
            Level::Info,
            format!("Got the USB drive \"{}\"{}.", drive.name, if read_only { ", only to read" } else { "" }),
        );
        self.connected().push(Connected { state: DriveState { drive, read_only }, _claim: claim });
        Ok(())
    }

    fn disconnect_drive(&self, id: &str) -> Result<()> {
        let _b = self.busy()?;
        let name = self.connected().iter().find(|d| d.state.drive.id == id).map(|d| d.state.drive.name.clone());
        let name = name.ok_or_else(|| Error::not_found("The machine does not have this drive."))?;
        self.engine.unplug_drive(id)?;
        self.connected().retain(|d| d.state.drive.id != id);
        self.log(Level::Info, format!("Gave the USB drive \"{name}\" back."));
        Ok(())
    }

    /// Notices drives that somebody pulled out.
    fn check_drives(&self) {
        let all: Vec<UsbDrive> = self.connected().iter().map(|d| d.state.drive.clone()).collect();
        for d in all {
            let gone = boxolotl_core::drives::find(&d).is_err_and(|e| e.code == "not_found");
            if !gone && self.engine.has_drive(&d.id) {
                continue;
            }
            let Ok(_b) = self.busy() else { return };
            // The machine's end may be gone already.
            let _ = self.engine.unplug_drive(&d.id);
            let mut all = self.connected();
            let before = all.len();
            all.retain(|x| x.state.drive.id != d.id);
            if all.len() < before {
                drop(all);
                self.log(Level::Warning, format!("The USB drive \"{}\" is gone. Was it pulled out?", d.name));
            }
        }
    }

    // ---- The guest ---------------------------------------------------------

    fn with_agent<T>(&self, f: impl FnOnce(&mut GuestAgent) -> Result<T>) -> Result<T> {
        let mut a = self.agent.lock().unwrap_or_else(|e| e.into_inner());
        if a.is_none() {
            *a = self.engine.agent().map(Agent::new);
        }
        f(a.as_mut().ok_or_else(no_agent)?)
    }

    fn copy_to_guest(&self, from: PathBuf, to: &str) -> Result<Value> {
        let i = self.inner().config.integration.clone();
        if !i.guest_files {
            return Err(Error::state("Turn on \"Copy files to the guest\" in this machine's settings first."));
        }
        if self.state() != VmState::Running {
            return Err(Error::state(FROM_OFF));
        }
        let f = File::open(&from).map_err(|e| Error::io(format!("Could not open {}", from.display()), e))?;
        let n = self.with_agent(|a| a.copy_in(std::io::BufReader::new(f), to))?;
        Ok(json!({"bytes": n}))
    }

    pub fn type_text(&self, text: &str) -> Result<()> {
        if self.state() != VmState::Running {
            return Err(Error::state(FROM_OFF));
        }
        self.engine.type_text(text)?;
        let n = text.chars().count();
        self.log(Level::Info, format!("Typed {n} pasted character{} into the machine.", if n == 1 { "" } else { "s" }));
        Ok(())
    }

    pub fn screen_text(&self) -> Result<String> {
        if self.state() != VmState::Running {
            return Err(Error::state(FROM_OFF));
        }
        self.with_agent(GuestAgent::screen_text).map_err(|e| match e.code.as_str() {
            "no_agent" => Error::new(
                "no_agent",
                "Copying from the screen needs the guest agent, which does not answer. In Debian or Ubuntu: sudo apt \
                 install qemu-guest-agent",
            ),
            _ => e,
        })
    }

    /// Runs for as long as the process does.
    pub fn look_after(self: &Arc<Self>, pressure: fn() -> Pressure) {
        let me = self.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let u = me.engine.usage();
                me.inner().usage = u;
            }
        });
        // On its own, because the guest can keep the others waiting.
        let me = self.clone();
        std::thread::spawn(move || {
            let mut request = None;
            loop {
                let wanted = me.paths.settings().unwrap_or_default().keep_awake;
                let (needed, name) = {
                    let i = me.inner();
                    (awake::needed(i.state, wanted), i.config.name.clone())
                };
                if needed != request.is_some() {
                    request = needed.then(|| awake::Request::new(&format!("The virtual machine {name} is running")));
                    me.inner().awake = needed;
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        let me = self.clone();
        std::thread::spawn(move || {
            let mut tick = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                if tick % 10 == 5 && me.has_drives() {
                    me.check_drives();
                }
                if tick % 30 == 0 && matches!(me.state(), VmState::Running | VmState::Paused) && partner::due(&me.dir) {
                    let id = me.inner().config.id;
                    me.replicate(id, "now");
                }
                if me.state() != VmState::Running {
                    continue;
                }
                if tick % 5 == 0 {
                    me.balance(pressure());
                }
                // Someone else may have used a port until now, or the settings
                // changed during a checkpoint.
                if tick % 10 == 0 {
                    me.open_ports();
                }
                me.check_guest(tick);
            }
        });
    }

    fn balance(&self, pressure: Pressure) {
        let (m, now) = {
            let i = self.inner();
            (i.config.memory.clone(), i.memory_mib)
        };
        let next = next_target(&m, now, pressure);
        if next != now && self.engine.set_memory(next).is_ok() {
            self.inner().memory_mib = next;
        }
    }

    fn check_guest(&self, tick: u64) {
        let (want, late, last) = {
            let i = self.inner();
            (i.config.integration.clone(), i.clock_is_late, i.heartbeat)
        };
        let known = last.is_some();
        // A guest without an agent makes every question wait in vain.
        let turn = tick % if known { 5 } else { 15 } == 1;
        let beat = want.heartbeat && turn;
        let ask = want.data_exchange && tick % 30 == 2;
        let clock = want.time_sync && late && (turn || last == Some(true));
        // This must not take `busy`: it would keep the user from pausing or
        // saving the machine until the agent answers, or for as long as it
        // does not.
        if beat {
            let alive = self.with_agent(|a| Ok(a.ping())).unwrap_or(false);
            // A guest that was paused meanwhile could not answer.
            if self.state() != VmState::Running {
                return;
            }
            // A guest without an agent is not a guest in trouble.
            self.inner().heartbeat = (alive || known).then_some(alive);
            if !alive {
                return;
            }
        }
        if ask && let Ok(info) = self.with_agent(GuestAgent::info) {
            self.inner().guest = Some(info);
        }
        if clock && self.with_agent(|a| a.set_time(now_ms() as i64 * 1_000_000)).is_ok() {
            self.inner().clock_is_late = false;
        }
    }
}

fn no_agent() -> Error {
    Error::new("no_agent", "The guest agent does not answer.")
}

//! Replicas on other Macs, and moving machines there.
//!
//! A machine that is replicated has a `replication.json` in its folder, here
//! and on the other Mac. The replica's folder can hold these as well:
//! `incoming` while files arrive, `ready` for a complete set that still has to
//! be put in place, and `Points` with older states to go back to.

use super::*;
use crate::store::read_json;
use crate::transfer::{self, Base, Offer, Package, Purpose, Sender, Sum, Target, Welcome};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Primary,
    Replica,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replication {
    pub role: Role,
    /// The other Mac's address, or on the replica the name of the Mac it is from.
    pub partner: String,
    #[serde(default = "quarter")]
    pub interval_min: u32,
    /// How many older states the replica keeps, about an hour apart.
    #[serde(default)]
    pub points: u32,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub generation: Option<Uuid>,
    /// When the state on the replica was taken.
    #[serde(default)]
    pub last_ms: Option<u64>,
    #[serde(default)]
    pub tried_ms: Option<u64>,
    #[serde(default)]
    pub sent_bytes: u64,
    #[serde(default)]
    pub took_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
    /// The replica runs by itself, from the state of this time.
    #[serde(default)]
    pub failed_over: Option<u64>,
}
fn quarter() -> u32 {
    15
}

const HOUR: u64 = 3_600_000;
/// What makes up one state of a machine. The last one is moved last.
const PARTS: [&str; 7] = ["Disks", "Boot", "firmware", "Checkpoints", "saved-state", "machine.json", "replication.json"];
/// The parts a recovery point needs.
const KEPT: [&str; 4] = ["Disks", "Boot", "firmware", "machine.json"];

fn file(dir: &VmDir) -> PathBuf {
    dir.0.join("replication.json")
}
pub fn load(dir: &VmDir) -> Result<Option<Replication>> {
    read_json(&file(dir))
}
fn save(dir: &VmDir, r: &Replication) -> Result<()> {
    write_json(&file(dir), r)
}
fn points_dir(dir: &VmDir) -> PathBuf {
    dir.0.join("Points")
}
pub fn outgoing(dir: &VmDir) -> PathBuf {
    dir.0.join("outgoing")
}

/// Does a worker have to send the machine's changes now?
pub fn due(dir: &VmDir) -> bool {
    load(dir).ok().flatten().is_some_and(|r| {
        let every = u64::from(r.interval_min.max(1)) * 60_000;
        r.role == Role::Primary && !r.paused && now_ms().saturating_sub(r.tried_ms.unwrap_or(0)) >= every
    })
}
/// Must the last changes be sent after the machine stopped?
pub fn active(dir: &VmDir) -> bool {
    load(dir).ok().flatten().is_some_and(|r| r.role == Role::Primary && !r.paused)
}

fn health(r: &Replication, live: bool) -> &'static str {
    let every = u64::from(r.interval_min.max(1)) * 60_000;
    let age = r.last_ms.map(|l| now_ms().saturating_sub(l));
    match (r.role, age) {
        (Role::Replica, _) if r.failed_over.is_some() => "failed_over",
        (Role::Replica, _) => "good",
        _ if r.paused => "paused",
        (_, None) if r.error.is_some() => "critical",
        (_, None) => "waiting",
        (_, Some(a)) if (r.error.is_some() || live) && a > every * 6 => "critical",
        (_, Some(a)) if r.error.is_some() || (live && a > every * 3) => "warning",
        _ => "good",
    }
}

/// For the list of machines and the details page.
pub fn describe(dir: &VmDir, live: bool) -> Option<Value> {
    let r = load(dir).ok().flatten()?;
    let mut v = serde_json::to_value(&r).ok()?;
    v["health"] = health(&r, live).into();
    v["recovery_points"] = points(dir).into();
    Some(v)
}

/// The times of the older states, newest first.
fn points(dir: &VmDir) -> Vec<u64> {
    let mut all: Vec<u64> = fs::read_dir(points_dir(dir))
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    all.sort_by(|a, b| b.cmp(a));
    all
}

/// Which states to drop so that the rest is about an hour apart.
fn too_many(newest_first: &[u64], keep: usize) -> Vec<u64> {
    let mut kept: Vec<u64> = Vec::new();
    let mut gone = Vec::new();
    for &p in newest_first.iter().rev() {
        // Five minutes of tolerance, because no replication is on time exactly.
        if kept.last().is_none_or(|k| p - k >= HOUR - HOUR / 12) { kept.push(p) } else { gone.push(p) }
    }
    let extra = kept.len().saturating_sub(keep);
    gone.extend(kept.drain(..extra));
    gone
}

fn remove(p: &Path) -> Result<()> {
    let r = if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
    match r {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(Error::io(format!("Could not remove {}", p.display()), e))
        }
        _ => Ok(()),
    }
}

/// Puts a complete set of files in place. When that was interrupted, calling it
/// again finishes the work.
fn settle(dir: &VmDir) -> Result<()> {
    // The state from before a failover comes back, and what came after it goes.
    let back = dir.0.join("back");
    if back.is_dir() {
        for part in PARTS {
            let (new, now) = (back.join(part), dir.0.join(part));
            if new.exists() || matches!(part, "Checkpoints" | "saved-state") {
                if part != "replication.json" {
                    remove(&now)?;
                }
                if new.exists() {
                    fs::rename(new, now)?;
                }
            }
        }
        remove(&back)?;
    }
    let ready = dir.0.join("ready");
    if !ready.is_dir() {
        return Ok(());
    }
    // Still the old one, because it is replaced last.
    let old = load(dir)?.and_then(|r| r.last_ms).unwrap_or(0);
    let stays = ready.join("replication.json").exists();
    for part in PARTS {
        let (new, now) = (ready.join(part), dir.0.join(part));
        if !new.exists() {
            continue;
        }
        if now.exists() && part != "replication.json" {
            let aside = points_dir(dir).join(old.to_string()).join(part);
            remove(&aside)?;
            fs::create_dir_all(aside.parent().unwrap())?;
            fs::rename(&now, &aside)?;
        }
        fs::rename(new, now)?;
    }
    remove(&ready)?;
    if stays {
        thin(dir)
    } else if load(dir)?.is_some() {
        // The machine itself moved here, so it is no replica any more.
        become_independent(dir)
    } else {
        Ok(())
    }
}

fn thin(dir: &VmDir) -> Result<()> {
    let Some(r) = load(dir)?.filter(|r| r.failed_over.is_none()) else { return Ok(()) };
    for p in too_many(&points(dir), r.points as usize) {
        remove(&points_dir(dir).join(p.to_string()))?;
    }
    Ok(())
}

fn become_independent(dir: &VmDir) -> Result<()> {
    remove(&file(dir))?;
    remove(&dir.0.join("replication"))?;
    remove(&points_dir(dir))
}

/// Held for as long as the returned file is open, also across processes.
fn hold(dir: &VmDir, name: &str, otherwise: &str) -> Result<File> {
    let f = File::create(dir.0.join(name)).map_err(|e| Error::io("Could not write to the machine's folder", e))?;
    f.try_lock().map_err(|_| Error::state(otherwise))?;
    Ok(f)
}

/// Removes the folder with the snapshot when the work is over.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---- What is sent --------------------------------------------------------------

struct Piece {
    name: String,
    path: PathBuf,
    size: u64,
    /// Another piece that is almost the same.
    like: Option<String>,
}

struct Shipment {
    config: VmConfig,
    pieces: Vec<Piece>,
    notes: Vec<String>,
}

impl Shipment {
    fn add(&mut self, name: String, path: PathBuf, like: Option<String>) -> Result<()> {
        let size = fs::metadata(&path).map_err(|e| Error::io(format!("Could not read {}", path.display()), e))?.len();
        self.pieces.push(Piece { name, path, size, like });
        Ok(())
    }
    fn add_folder(&mut self, name: &str, path: &Path) -> Result<()> {
        let Ok(all) = fs::read_dir(path) else { return Ok(()) };
        for e in all {
            let e = e?;
            let inner = format!("{name}/{}", e.file_name().to_string_lossy());
            let t = e.file_type()?;
            if t.is_dir() {
                self.add_folder(&inner, &e.path())?;
            } else if t.is_file() {
                self.add(inner, e.path(), None)?;
            }
        }
        Ok(())
    }
}

/// Lists everything that belongs to a machine. The disks and the firmware come
/// from a snapshot. `whole`: with its checkpoints and its saved memory.
fn pack(dir: &VmDir, c: &VmConfig, snapshot: &Path, whole: bool) -> Result<Shipment> {
    let mut s = Shipment { config: c.clone(), pieces: Vec::new(), notes: Vec::new() };
    let mut disks: HashMap<Uuid, String> = HashMap::new();
    for i in 0..c.drives.len() {
        let d = &c.drives[i];
        if d.kind != DriveKind::Hard {
            if d.path.is_some() {
                s.notes.push("The DVD or floppy drive is empty there. Choose an image on that Mac if you need one.".into());
            }
            s.config.drives[i].path = None;
            continue;
        }
        let original = dir.resolve(d.path.as_deref().unwrap_or(Path::new("")))?;
        if disk::inspect(&original)?.layout == Layout::Differencing {
            return Err(Error::unsupported(format!(
                "{} is a differencing disk. Merge or convert it first.",
                original.display()
            )));
        }
        let (stem, ext) = (
            original.file_stem().unwrap_or_default().to_string_lossy().replace(['\\', ':'], "-"),
            original.extension().unwrap_or_default().to_string_lossy().into_owned(),
        );
        let name = (1..)
            .map(|n| if n == 1 { format!("Disks/{stem}.{ext}") } else { format!("Disks/{stem} {n}.{ext}") })
            .find(|n| !s.pieces.iter().any(|p| p.name.eq_ignore_ascii_case(n)))
            .unwrap();
        let from = if d.read_only { original } else { snapshot.join(format!("{}.disk", d.id)) };
        s.config.drives[i].path = Some(name.clone().into());
        disks.insert(d.id, name.clone());
        s.add(name, from, None)?;
    }
    if let Boot::Linux { kernel, initrd, .. } = &c.boot {
        let (kernel, initrd) = (kernel.clone(), initrd.clone());
        let mut send = |p: &Path, name: &str| -> Result<PathBuf> {
            let to = format!("Boot/{name}");
            s.add(to.clone(), dir.resolve(p)?, None)?;
            Ok(to.into())
        };
        let new_kernel = send(&kernel, "kernel")?;
        let new_initrd = initrd.as_deref().map(|p| send(p, "initrd")).transpose()?;
        if let Boot::Linux { kernel, initrd, .. } = &mut s.config.boot {
            (*kernel, *initrd) = (new_kernel, new_initrd);
        }
    }
    s.add_folder("firmware", &snapshot.join("firmware"))?;
    if !whole {
        s.config.parent_checkpoint = None;
        return Ok(s);
    }
    // Apple ties saved memory to the Mac that made it.
    let memory_moves = c.engine == EngineKind::Qemu;
    if dir.saved_state().is_file() && memory_moves {
        s.add("saved-state".into(), dir.saved_state(), None)?;
    }
    for mut k in checkpoint::load_all(dir)? {
        let from = dir.checkpoints().join(k.id.to_string());
        let to = format!("Checkpoints/{}", k.id);
        for d in k.config.drives.iter_mut() {
            if d.kind != DriveKind::Hard {
                d.path = None;
                continue;
            }
            // Going back to it writes to the disk's new place.
            match disks.get(&d.id) {
                Some(n) => d.path = Some(n.into()),
                None => d.path = Some(format!("Disks/{}.img", d.id).into()),
            }
            let disk = from.join(format!("{}.disk", d.id));
            if disk.is_file() {
                s.add(format!("{to}/{}.disk", d.id), disk, disks.get(&d.id).cloned())?;
            }
        }
        if k.has_state && memory_moves {
            s.add(format!("{to}/state"), from.join("state"), None)?;
        } else if k.has_state {
            k.has_state = false;
            s.notes.push(format!("The checkpoint \"{}\" loses its saved memory, but keeps its disks.", k.name));
        }
        s.add_folder(&format!("{to}/firmware"), &from.join("firmware"))?;
        let meta = snapshot.join(format!("checkpoint-{}.json", k.id));
        write_json(&meta, &k)?;
        s.add(format!("{to}/checkpoint.json"), meta, None)?;
    }
    s.notes.dedup();
    Ok(s)
}

/// `boxolotl receive` on another Mac.
struct Link {
    child: Child,
    out: Option<Sender<ChildStdout, ChildStdin>>,
    welcome: Welcome,
}

impl Drop for Link {
    fn drop(&mut self) {
        // Closing our end lets the other side finish or clean up.
        self.out = None;
        let _ = self.child.wait();
    }
}

impl Link {
    fn open(paths: &Paths, address: &str, offer: Offer) -> Result<Self> {
        let mut child = remote::command(paths, address, "receive")?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::io("Could not start ssh", e))?;
        let (i, o, mut e) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let said = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = e.read_to_end(&mut s);
            String::from_utf8_lossy(&s).into_owned()
        });
        match Sender::open(o, i, offer) {
            Ok((out, welcome)) => Ok(Self { child, out: Some(out), welcome }),
            Err(e) if e.code == "closed" || e.code == "io" => {
                let _ = child.wait();
                let said = said.join().unwrap_or_default();
                let why = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no answer").to_owned();
                Err(Error::new("unreachable", format!("Could not reach {address}: {why}")))
            }
            Err(e) => {
                let _ = child.wait();
                Err(e)
            }
        }
    }
    fn out(&mut self) -> &mut Sender<ChildStdout, ChildStdin> {
        self.out.as_mut().expect("open until dropped")
    }

    /// Brings all pieces over. `sums` knows what is there already and is
    /// updated; `known` loads what the last replication left.
    fn ship(
        &mut self,
        s: &Shipment,
        sums: &mut HashMap<String, Vec<Sum>>,
        known: &dyn Fn(&str) -> Option<Vec<Sum>>,
        p: &mut Progress,
    ) -> Result<u64> {
        let before = self.out().sent;
        let todo: Vec<&Piece> = s
            .pieces
            .iter()
            // Old disks and old memory never change, so once is enough.
            .filter(|f| {
                let old = f.name.starts_with("Checkpoints/") && !f.name.ends_with(".json");
                !(old && sums.contains_key(&f.name))
            })
            .collect();
        let mut step = transfer::steps(p, todo.iter().map(|f| f.size).sum());
        for f in todo {
            let there = self.welcome.generation.is_some() && f.name.starts_with("Disks/");
            let (base, old) = match (sums.get(&f.name), &f.like) {
                (Some(old), _) => (Base::Staged, old.clone()),
                (None, Some(like)) if sums.contains_key(like) => (Base::Other(like.clone()), sums[like].clone()),
                (None, _) if there => match known(&f.name) {
                    Some(old) => (Base::Current, old),
                    None => (Base::CurrentWithSums, Vec::new()),
                },
                _ => (Base::Nothing, Vec::new()),
            };
            let now = self.out.as_mut().unwrap().file(&f.path, &f.name, base, &old, &mut step)?;
            sums.insert(f.name.clone(), now);
        }
        Ok(self.out().sent - before)
    }
}

fn sums_file(dir: &VmDir, name: &str) -> PathBuf {
    dir.0.join("replication").join(format!("{}.sums", name.replace('/', "-")))
}

impl Manager {
    // ---- Sending -------------------------------------------------------------

    /// Copies the disks as they are right now to `outgoing`.
    fn snapshot(&self, id: Uuid, dir: &VmDir) -> Result<Scratch> {
        let to = Scratch(outgoing(dir));
        remove(&to.0)?;
        match self.state(id, dir).0 {
            VmState::Running | VmState::Paused => {
                ipc::call(&self.0.paths.vm_socket(id), &Request::Snapshot)?;
            }
            VmState::Off | VmState::Saved => {
                // A worker holds this lock while its machine runs.
                let lock = File::create(dir.lock_file())?;
                let end = Instant::now() + Duration::from_secs(10);
                while lock.try_lock().is_err() {
                    if Instant::now() > end {
                        return Err(Error::state("The machine is starting or stopping. Try again in a moment."));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                checkpoint::snapshot(dir, &dir.load()?, &to.0)?;
            }
            _ => return Err(Error::state("Wait until the machine has finished what it is doing.")),
        }
        Ok(to)
    }

    fn package(&self, s: &Shipment, generation: Uuid, points: u32) -> Result<Package> {
        let all = self.0.paths.switches()?;
        let name = |id: Uuid| all.iter().find(|s| s.id == id).map(|s| s.name.clone());
        Ok(Package {
            switches: s.config.nics.iter().map(|n| n.switch.and_then(name)).collect(),
            config: s.config.clone(),
            generation,
            from: System::host_name().unwrap_or_else(|_| "another Mac".into()),
            points,
        })
    }

    /// Fails early when the other Mac could never run the machine.
    fn check_partner(&self, address: &str, c: &VmConfig) -> Result<Value> {
        let i = remote::call(&self.0.paths, address, "host.info", Value::Null)?;
        let same = i["arch"] == match c.arch {
            GuestArch::Arm64 => "aarch64",
            GuestArch::X86_64 => "x86_64",
        };
        let why = match c.engine {
            // The preview runs every machine, because it only pretends to.
            _ if i["preview"] == true => None,
            EngineKind::Apple if !same => Some("it has another kind of processor"),
            EngineKind::Apple if i["apple"] != true => Some("Apple's virtualization is not available there"),
            EngineKind::Apple if c.guest == GuestOs::MacOs && i["macos_guests"] != true => Some("it cannot run macOS machines"),
            EngineKind::Qemu if i["qemu"].is_null() => Some("QEMU is missing there. Run \"brew install qemu\" on it"),
            _ => None,
        };
        match why {
            Some(w) => Err(Error::unsupported(format!("{address} cannot run this machine: {w}."))),
            None => Ok(i),
        }
    }

    /// Finds out before everything is copied that the machine could not go on
    /// over there, because macOS would be left with too little memory.
    fn check_partner_memory(&self, address: &str, c: &VmConfig, info: &Value) -> Result<()> {
        let all = remote::call(&self.0.paths, address, "vms.list", Value::Null)?;
        let live = |m: &&Value| serde_json::from_value::<VmState>(m["state"].clone()).is_ok_and(VmState::is_live);
        let used = all.as_array().into_iter().flatten().filter(live).filter_map(|m| m["memory_max_mib"].as_u64()).sum();
        let total = info["memory_total_mib"].as_u64().unwrap_or(u64::MAX);
        match too_little(&c.name, c.memory.ceiling_mib(), used, total) {
            Some(why) => Err(Error::new("memory_short", format!("{address} has too little memory. {why}"))),
            None => Ok(()),
        }
    }

    /// Sends the changes since the last time to the replica. `wait`: until a
    /// replication that runs already is over, because it may miss the end.
    pub fn replicate(&self, id: Uuid, wait: bool, p: &mut Progress) -> Result<Value> {
        let dir = self.dir(id)?;
        let _one = loop {
            match hold(&dir, "replicate.lock", "This machine is being replicated already.") {
                Err(_) if wait => std::thread::sleep(Duration::from_millis(200)),
                r => break r?,
            }
            p.step(0, 1)?;
        };
        let mut r = load(&dir)?
            .filter(|r| r.role == Role::Primary)
            .ok_or_else(|| Error::state("This machine has no replica."))?;
        let start = now_ms();
        // Noted right away, so that a long one is not started over and over.
        r.tried_ms = Some(start);
        save(&dir, &r)?;
        let done = self.replicate_once(id, &dir, &r, p);
        let c = dir.load()?;
        // The user may have changed the settings meanwhile, so read them again.
        let Some(mut now) = load(&dir)?.filter(|n| n.role == Role::Primary) else { return Ok(Value::Null) };
        let before = now.error.take();
        match &done {
            Ok((generation, taken, sent)) => {
                now.generation = Some(*generation);
                now.last_ms = Some(*taken);
                now.sent_bytes = *sent;
                now.took_ms = now_ms() - start;
                if before.is_some() {
                    self.log(Level::Info, &c, "Replication works again.");
                } else if r.last_ms.is_none() {
                    self.log(Level::Info, &c, format!("The first copy is on {}.", r.partner));
                }
            }
            Err(e) if e.code == "cancelled" => now.error = before,
            Err(e) => {
                if before.as_ref() != Some(&e.message) {
                    self.log(Level::Warning, &c, format!("Replication failed. {}", e.message));
                }
                now.error = Some(e.message.clone());
            }
        }
        save(&dir, &now)?;
        done.map(|(_, _, sent)| json!({"sent_bytes": sent}))
    }

    fn replicate_once(&self, id: Uuid, dir: &VmDir, r: &Replication, p: &mut Progress) -> Result<(Uuid, u64, u64)> {
        let c = dir.load()?;
        let offer = Offer {
            version: transfer::VERSION,
            purpose: Purpose::Replica,
            id,
            name: c.name.clone(),
            generation: r.generation,
        };
        // Connect first: a snapshot nobody takes would only cost time.
        let mut link = Link::open(&self.0.paths, &r.partner, offer)?;
        let taken = now_ms();
        let snapshot = self.snapshot(id, dir)?;
        let s = pack(dir, &c, &snapshot.0, false)?;
        let current = link.welcome.generation.is_some() && link.welcome.generation == r.generation;
        let mut sums = HashMap::new();
        let known = |name: &str| if current { transfer::load_sums(&sums_file(dir, name)) } else { None };
        let sent = link.ship(&s, &mut sums, &known, p)?;
        let generation = Uuid::new_v4();
        let package = self.package(&s, generation, r.points)?;
        link.out().commit(package)?;
        // If this is interrupted, the versions differ and all sums are compared.
        for (name, sums) in sums.iter().filter(|(n, _)| n.starts_with("Disks/")) {
            transfer::save_sums(&sums_file(dir, name), sums)?;
        }
        Ok((generation, taken, sent))
    }

    fn replicate_job(&self, id: Uuid, name: &str) -> Job {
        let me = self.clone();
        self.0.jobs.spawn(format!("Replicating {name}"), move |p| me.replicate(id, false, p))
    }

    /// Moves a machine to another Mac. A running one keeps running until the
    /// last changes are sent, and goes on over there.
    pub fn send(&self, id: Uuid, address: &str) -> Result<Job> {
        let dir = self.dir(id)?;
        let c = dir.load()?;
        if load(&dir)?.is_some() {
            return Err(Error::state("Stop the replication of this machine first."));
        }
        let (state, status) = self.state(id, &dir);
        if !matches!(state, VmState::Off | VmState::Saved | VmState::Running | VmState::Paused) {
            return Err(Error::state("Wait until the machine has finished what it is doing."));
        }
        if let Some(d) = status.as_ref().and_then(|s| s.drives.first()) {
            return Err(Error::state(format!("The USB drive \"{}\" cannot go along. Disconnect it first.", d.drive.name)));
        }
        if state == VmState::Saved && c.engine == EngineKind::Apple {
            return Err(Error::state(
                "Apple's engine can only continue a saved machine on this Mac. Start it, or delete its saved state.",
            ));
        }
        let there = self.check_partner(address, &c)?;
        if state.is_live() {
            self.check_partner_memory(address, &c, &there)?;
        }
        let lock = hold(&dir, "moving.lock", "This machine is being moved already.")?;
        let (me, address) = (self.clone(), address.to_owned());
        Ok(self.0.jobs.spawn(format!("Moving {} to {address}", c.name), move |p| {
            let live = state.is_live();
            let stopped = AtomicBool::new(false);
            let r = me.send_now(&dir, &c, &address, live, &stopped, p);
            drop(lock);
            match r {
                Ok(notes) => {
                    me.unregister(id)?;
                    let trash = me.trash(&dir.0)?;
                    me.log(Level::Info, &c, format!("Moved to {address}."));
                    Ok(json!({"notes": notes, "trash": trash}))
                }
                Err(e) => {
                    if stopped.into_inner() && !me.state(id, &dir).0.is_live() {
                        me.act(id, Action::Start, true)?;
                    }
                    me.log(Level::Warning, &c, format!("Not moved to {address}. {}", e.message));
                    Err(e)
                }
            }
        }))
    }

    fn send_now(
        &self,
        dir: &VmDir,
        c: &VmConfig,
        address: &str,
        live: bool,
        stopped: &AtomicBool,
        p: &mut Progress,
    ) -> Result<Vec<String>> {
        // Small enough to be sent while the machine stands still.
        const LITTLE: u64 = 64 << 20;
        let id = c.id;
        let offer =
            Offer { version: transfer::VERSION, purpose: Purpose::Move, id, name: c.name.clone(), generation: None };
        let mut link = Link::open(&self.0.paths, address, offer)?;
        let mut sums = HashMap::new();
        if live {
            for _ in 0..4 {
                let snapshot = self.snapshot(id, dir)?;
                let s = pack(dir, &dir.load()?, &snapshot.0, true)?;
                if link.ship(&s, &mut sums, &|_| None, p)? < LITTLE {
                    break;
                }
            }
            p.step(1, 1)?;
            stopped.store(true, std::sync::atomic::Ordering::Relaxed);
            self.stop_for_move(dir, c)?;
        }
        let c = dir.load()?;
        let snapshot = self.snapshot(id, dir)?;
        let s = pack(dir, &c, &snapshot.0, true)?;
        link.ship(&s, &mut sums, &|_| None, p)?;
        let package = self.package(&s, Uuid::new_v4(), 0)?;
        let mut notes = s.notes;
        notes.extend(link.out().commit(package)?);
        drop(link);
        if live {
            let there = |method: &str, p: Value| remote::call(&self.0.paths, address, method, p);
            if let Err(e) = there("vm.action", json!({"id": id, "action": "start"})) {
                // It must not exist twice, so take the copy away again.
                there("vm.delete", json!({"id": id})).map_err(|d| {
                    Error::new(&d.code, format!("The machine did not start there ({}), and its copy is still there: {}", e.message, d.message))
                })?;
                return Err(Error::new(&e.code, format!("The machine did not start there, so it stays here. {}", e.message)));
            }
        }
        Ok(notes)
    }

    /// Saves the machine if its memory can go along, and shuts it down if not.
    fn stop_for_move(&self, dir: &VmDir, c: &VmConfig) -> Result<()> {
        if c.engine == EngineKind::Qemu && ipc::call(&self.0.paths.vm_socket(c.id), &Request::Save).is_ok() {
            return Ok(());
        }
        if self.state(c.id, dir).0 == VmState::Paused {
            self.act(c.id, Action::Resume, false)?;
        }
        self.act(c.id, Action::ShutDown, false)?;
        let end = Instant::now() + Duration::from_secs(180);
        while self.state(c.id, dir).0.is_live() {
            if Instant::now() > end {
                return Err(Error::state("The guest did not shut down within three minutes, so it stays here."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    // ---- Receiving -----------------------------------------------------------

    /// Serves one other Mac over the given streams.
    pub fn receive(&self, from: impl Read, to: impl Write) -> Result<()> {
        transfer::receive(from, to, &mut Incoming { m: self, there: None, _lock: None })
    }

    // ---- The replica ---------------------------------------------------------

    /// Refuses to change or start what only mirrors a machine elsewhere.
    pub(super) fn require_own(&self, dir: &VmDir) -> Result<()> {
        match load(dir)? {
            Some(r) if r.role == Role::Replica && r.failed_over.is_none() => Err(Error::new(
                "replica",
                format!("This is a replica of a machine on {}. Fail over to it to use it here.", r.partner),
            )),
            _ => Ok(()),
        }
    }

    pub(super) fn require_not_moving(&self, dir: &VmDir) -> Result<()> {
        if dir.0.join("moving.lock").exists() {
            hold(dir, "moving.lock", "This machine is being moved to another Mac.")?;
        }
        Ok(())
    }

    fn replica(&self, id: Uuid) -> Result<(VmDir, Replication)> {
        let dir = self.dir(id)?;
        self.require_stopped(id, &dir, "do this")?;
        settle(&dir)?;
        match load(&dir)? {
            Some(r) if r.role == Role::Replica => Ok((dir, r)),
            _ => Err(Error::state("This machine is not a replica.")),
        }
    }

    /// Uses the replica: for good, until it is cancelled, or as a test copy.
    fn fail_over(&self, id: Uuid, point: Option<u64>, test: bool) -> Result<Value> {
        let (dir, mut r) = self.replica(id)?;
        let newest = r.last_ms.ok_or_else(|| Error::state("The first copy has not arrived yet."))?;
        let point = point.unwrap_or(newest);
        let from = if point == newest && r.failed_over.is_none() {
            dir.clone()
        } else if points(&dir).contains(&point) {
            VmDir(points_dir(&dir).join(point.to_string()))
        } else {
            return Err(Error::not_found("That recovery point does not exist."));
        };
        if test {
            let mut c = from.load()?;
            c.name = format!("{} - Test", c.name.chars().take(90).collect::<String>());
            c.automation = Automation { start: StartAction::Nothing, ..c.automation };
            // Two machines with the same addresses must not meet.
            c.nics.iter_mut().for_each(|n| n.switch = None);
            return self.duplicate(from, c, "Testing", "Created as a copy.".into(), false);
        }
        if r.failed_over.is_some() {
            return Err(Error::state("This replica was failed over already."));
        }
        let next = Scratch(dir.0.join("next"));
        remove(&next.0)?;
        fs::create_dir_all(&next.0)?;
        for part in KEPT {
            let (a, b) = (from.0.join(part), next.0.join(part));
            if a.is_dir() {
                checkpoint::clone_tree(&a, &b)?;
            } else if a.is_file() {
                disk::clone_file(&a, &b)?;
            }
        }
        r.failed_over = Some(point);
        save(&VmDir(next.0.clone()), &r)?;
        fs::rename(&next.0, dir.0.join("ready"))?;
        settle(&dir)?;
        self.log(Level::Warning, &dir.load()?, format!("Failed over from {}.", r.partner));
        Ok(Value::Null)
    }

    fn cancel_fail_over(&self, id: Uuid) -> Result<()> {
        let (dir, mut r) = self.replica(id)?;
        let (Some(_), Some(newest)) = (r.failed_over.take(), r.last_ms) else {
            return Err(Error::state("This replica was not failed over."));
        };
        let from = VmDir(points_dir(&dir).join(newest.to_string()));
        if !from.config_file().is_file() {
            return Err(Error::corrupt("The state from before the failover is missing."));
        }
        save(&from, &r)?;
        fs::rename(&from.0, dir.0.join("back"))?;
        settle(&dir)?;
        thin(&dir)?;
        self.log(Level::Info, &dir.load()?, "The failover was cancelled. Replication can go on.");
        Ok(())
    }

    /// Lets the replica take over from a machine that is off, without any loss.
    fn hand_over(&self, id: Uuid, start: bool) -> Result<Job> {
        let dir = self.dir(id)?;
        let c = dir.load()?;
        let r = load(&dir)?.filter(|r| r.role == Role::Primary).ok_or_else(|| Error::state("This machine has no replica."))?;
        if self.state(id, &dir).0 != VmState::Off {
            return Err(Error::state("Shut the machine down first, so that nothing is lost."));
        }
        let me = self.clone();
        Ok(self.0.jobs.spawn(format!("Handing {} over", c.name), move |p| {
            let lock = hold(&dir, "moving.lock", "This machine is being moved already.")?;
            me.replicate(id, true, p)?;
            let there = remote::call(&me.0.paths, &r.partner, "replica.take_over", json!({"id": id}))?;
            let mut now = load(&dir)?.unwrap_or(r.clone());
            now.role = Role::Replica;
            now.partner = there["name"].as_str().unwrap_or(&r.partner).to_owned();
            now.last_ms = Some(now_ms());
            save(&dir, &now)?;
            remove(&dir.0.join("replication"))?;
            drop(lock);
            me.log(Level::Info, &c, format!("Handed over to {}. This is the replica now.", r.partner));
            if start {
                remote::call(&me.0.paths, &r.partner, "vm.action", json!({"id": id, "action": "start"}))?;
            }
            Ok(Value::Null)
        }))
    }

    pub(super) fn partner_call(&self, method: &str, p: Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct P {
            id: Uuid,
            address: Option<String>,
            interval_min: Option<u32>,
            points: Option<u32>,
            point: Option<u64>,
            #[serde(default)]
            test: bool,
            #[serde(default)]
            start: bool,
            #[serde(default)]
            paused: bool,
        }
        let p: P = parse(p)?;
        let id = p.id;
        let dir = self.dir(id)?;
        let address = || p.address.as_deref().ok_or_else(|| Error::invalid("Choose the other Mac."));
        match method {
            "vm.send" => return out(json!({"job": self.send(id, address()?)?})),
            // Also changes a replication that exists.
            "replica.enable" => {
                let c = dir.load()?;
                let old = load(&dir)?;
                if old.as_ref().is_some_and(|r| r.role == Role::Replica) {
                    return Err(Error::state("This is a replica itself. Complete its failover first."));
                }
                let address = address()?.to_owned();
                self.check_partner(&address, &c)?;
                let same = old.filter(|r| r.partner == address);
                let mut r = same.unwrap_or(Replication {
                    role: Role::Primary,
                    partner: address,
                    interval_min: quarter(),
                    points: 0,
                    paused: false,
                    generation: None,
                    last_ms: None,
                    tried_ms: None,
                    sent_bytes: 0,
                    took_ms: 0,
                    error: None,
                    failed_over: None,
                });
                r.interval_min = p.interval_min.unwrap_or(r.interval_min).clamp(1, 1440);
                r.points = p.points.unwrap_or(r.points).min(24);
                // Whoever sets it up again wants it to work, even after the
                // replica was removed over there.
                if r.error.is_some() {
                    r.generation = None;
                }
                save(&dir, &r)?;
                return out(json!({"job": self.replicate_job(id, &c.name)}));
            }
            "replica.sync" => return out(json!({"job": self.replicate_job(id, &dir.load()?.name)})),
            "replica.pause" => {
                let mut r = load(&dir)?.filter(|r| r.role == Role::Primary).ok_or_else(|| Error::state("This machine has no replica."))?;
                r.paused = p.paused;
                save(&dir, &r)?;
            }
            "replica.disable" => {
                let r = load(&dir)?.ok_or_else(|| Error::state("This machine is not replicated."))?;
                if r.role == Role::Replica && r.failed_over.is_none() {
                    self.replica(id)?;
                }
                become_independent(&dir)?;
                self.log(Level::Info, &dir.load()?, "Replication ended.");
            }
            "replica.failover" => return self.fail_over(id, p.point, p.test),
            "replica.cancel_failover" => self.cancel_fail_over(id)?,
            "replica.complete" => {
                let r = load(&dir)?.filter(|r| r.failed_over.is_some());
                r.ok_or_else(|| Error::state("This replica was not failed over."))?;
                become_independent(&dir)?;
                self.log(Level::Info, &dir.load()?, "The failover is complete. This is a machine of its own now.");
            }
            "replica.hand_over" => return out(json!({"job": self.hand_over(id, p.start)?})),
            "replica.take_over" => {
                let (dir, r) = self.replica(id)?;
                if r.failed_over.is_some() {
                    return Err(Error::state("This replica was failed over already."));
                }
                become_independent(&dir)?;
                self.log(Level::Info, &dir.load()?, format!("Took over from {}.", r.partner));
                return Ok(json!({"name": System::host_name().unwrap_or_default()}));
            }
            // For the old machine after its replica was failed over.
            "replica.accept" => {
                self.require_stopped(id, &dir, "make it the replica")?;
                let mut r = load(&dir)?.filter(|r| r.role == Role::Primary).ok_or_else(|| Error::state("This machine has no replica."))?;
                r.role = Role::Replica;
                (r.paused, r.error) = (false, None);
                r.last_ms = Some(r.last_ms.unwrap_or_else(now_ms));
                save(&dir, &r)?;
                self.log(Level::Info, &dir.load()?, "This is the replica now. Replicate the other machine to this Mac.");
            }
            _ => return Err(Error::new("bad_request", format!("Unknown request \"{method}\"."))),
        }
        Ok(Value::Null)
    }
}

struct Incoming<'a> {
    m: &'a Manager,
    /// The replica that is here already.
    there: Option<VmDir>,
    _lock: Option<File>,
}

impl Target for Incoming<'_> {
    fn open(&mut self, offer: &Offer) -> Result<(Welcome, PathBuf, Option<PathBuf>)> {
        let paths = &self.m.0.paths;
        let lock = File::create(paths.run_dir().join(format!("r-{}.lock", offer.id.simple())))?;
        lock.try_lock().map_err(|_| Error::state("The other Mac is still receiving this machine."))?;
        self._lock = Some(lock);
        let Ok(folder) = paths.registry()?.folder(offer.id) else {
            if offer.generation.is_some() {
                return Err(Error::new(
                    "replica_gone",
                    "The replica was removed from the other Mac. Set up the replication again to make a new one.",
                ));
            }
            let folder = paths.default_vm_folder()?.join(format!(".incoming-{}", offer.id.simple()));
            remove(&folder)?;
            fs::create_dir_all(&folder)?;
            return Ok((Welcome { generation: None }, folder, None));
        };
        let dir = VmDir(folder);
        settle(&dir)?;
        let r = match load(&dir)? {
            Some(r) if r.role == Role::Replica => r,
            _ => {
                return Err(Error::new(
                    "exists",
                    format!("{} is a machine of the other Mac already. Turn it into a replica there first.", offer.name),
                ));
            }
        };
        if r.failed_over.is_some() {
            return Err(Error::new(
                "failed_over",
                "The replica was failed over and is used on the other Mac. Cancel or complete the failover there.",
            ));
        }
        self.m.require_stopped(offer.id, &dir, "receive changes")?;
        let folder = dir.0.join("incoming");
        remove(&folder)?;
        fs::create_dir_all(&folder)?;
        let current = dir.0.clone();
        self.there = Some(dir);
        Ok((Welcome { generation: r.generation }, folder, Some(current)))
    }

    fn commit(&mut self, offer: &Offer, staged: &Path, p: Package) -> Result<Vec<String>> {
        let mut c = p.config;
        let mut notes = Vec::new();
        check_name(&c.name)?;
        let new = VmDir(staged.to_path_buf());
        for d in &mut c.drives {
            let here = d.path.as_ref().is_some_and(|p| p.is_relative() && new.resolve(p).is_ok_and(|p| p.is_file()));
            if d.kind == DriveKind::Hard && !here {
                return Err(Error::corrupt("A disk did not arrive."));
            }
            if d.kind != DriveKind::Hard {
                d.path = None;
            }
        }
        let switches = self.m.0.paths.switches()?;
        for (n, name) in c.nics.iter_mut().zip(&p.switches) {
            let Some(id) = n.switch else { continue };
            let same = |s: &&Switch| name.as_ref().is_some_and(|n| s.name.eq_ignore_ascii_case(n));
            let found = switches.iter().find(|s| s.id == id).or_else(|| switches.iter().find(same));
            n.switch = found.map(|s| s.id);
            if found.is_none() {
                let wanted = name.as_deref().unwrap_or("its switch");
                notes.push(format!("\"{}\" is unplugged, because there is no switch called \"{wanted}\" there.", n.name));
            }
        }
        c.shares.retain(|s| {
            let here = s.path.is_dir();
            if !here {
                notes.push(format!("The shared folder {} does not exist there and was left out.", s.path.display()));
            }
            here
        });
        let most = self.m.probe().max_processors;
        if most > 0 && c.processor.count > most {
            c.processor.count = most;
            notes.push(format!("The machine has {most} processors there, because that Mac cannot give it more."));
        }
        c.validate()?;
        new.save(&c)?;
        if offer.purpose == Purpose::Replica {
            save(
                &new,
                &Replication {
                    role: Role::Replica,
                    partner: p.from.clone(),
                    interval_min: quarter(),
                    points: p.points.min(24),
                    paused: false,
                    generation: Some(p.generation),
                    last_ms: Some(now_ms()),
                    tried_ms: None,
                    sent_bytes: 0,
                    took_ms: 0,
                    error: None,
                    failed_over: None,
                },
            )?;
        }
        if let Some(dir) = &self.there {
            // From here on it is complete, and `settle` always gets it done.
            fs::rename(staged, dir.0.join("ready"))?;
            settle(dir)?;
        } else {
            let folder = unused(&self.m.0.paths.default_vm_folder()?, &safe_name(&c.name), Some("boxvm"));
            fs::rename(staged, &folder)?;
            self.m.register(c.id, folder)?;
            self.m.log(Level::Info, &c, match offer.purpose {
                Purpose::Replica => format!("A replica of this machine arrived from {}.", p.from),
                Purpose::Move => format!("Moved here from {}.", p.from),
            });
        }
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_states_are_an_hour_apart() {
        let min = |m: u64| m * 60_000;
        let mut kept: Vec<u64> = Vec::new();
        // One state every 15 minutes for 12 hours.
        for i in 0..48 {
            kept.insert(0, min(i * 15));
            let gone = too_many(&kept, 4);
            kept.retain(|p| !gone.contains(p));
            assert!(kept.len() <= 4);
        }
        assert_eq!(kept, [min(660), min(600), min(540), min(480)]);
        assert_eq!(too_many(&[min(5)], 0), [min(5)]);
    }

    #[test]
    fn health_follows_the_last_success() {
        let mut r: Replication = serde_json::from_value(json!({"role": "primary", "partner": "a"})).unwrap();
        assert_eq!(health(&r, true), "waiting");
        r.last_ms = Some(now_ms() - 20 * 60_000);
        assert_eq!(health(&r, true), "good");
        r.error = Some("x".into());
        assert_eq!(health(&r, true), "warning");
        r.last_ms = Some(now_ms() - 5 * HOUR);
        assert_eq!(health(&r, true), "critical");
        // A machine that is off has nothing new to send.
        r.error = None;
        assert_eq!(health(&r, false), "good");
    }
}

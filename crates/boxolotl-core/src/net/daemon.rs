//! Moves frames between VM processes for one switch, and to the outside for
//! external and internal ones.
//!
//! Each VM's network adapter is a Unix datagram socket. The switch learns
//! about it over a separate control connection, which only VM workers can
//! open: a guest can send frames, but can never change its own rules.

use super::fabric::{Fabric, Kind, classify, tagged, untagged};
use crate::events::{self, Level};
use crate::ipc::Ended;
use crate::model::{PortPolicy, Switch, SwitchKind, parse_mac};
use crate::store::Paths;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const FRAME_MAX: usize = 65_550;

#[derive(Serialize, Deserialize)]
struct Attach {
    path: PathBuf,
    mac: String,
    policy: PortPolicy,
}

/// The way out of the switch.
pub trait Uplink: Send {
    /// Never waits: a frame that does not fit now is lost.
    fn send(&self, frame: &[u8]);
}

/// Port numbers of machines start at 1.
const OUTSIDE: u32 = 0;

/// Notices when the network outside gives no addresses to machines.
#[derive(Default)]
struct Watch {
    /// When a machine first asked for an address, without an answer so far.
    asked: Option<Instant>,
    times: u32,
    /// Frames that came in from outside since then.
    came: u64,
    told: bool,
}

impl Watch {
    /// Machines ask again after 4, 8 and 16 seconds.
    const PATIENCE: Duration = Duration::from_secs(20);

    fn see(&mut self, from_outside: bool, frame: &[u8], now: Instant) {
        self.came += u64::from(from_outside);
        match (from_outside, classify(frame)) {
            (false, Kind::DhcpClient) => {
                if self.asked.is_none() {
                    (self.asked, self.came) = (Some(now), 0);
                }
                self.times += 1;
            }
            (true, Kind::DhcpServer) => *self = Self::default(),
            _ => {}
        }
    }

    /// Says it once, until there is an answer.
    fn complaint(&mut self, s: &Switch, now: Instant) -> Option<String> {
        let since = self.asked.filter(|t| now - *t >= Self::PATIENCE && self.times >= 3 && !self.told)?;
        self.told = true;
        let to = s.interface.as_deref().unwrap_or("this Mac");
        let came = match self.came {
            0 => format!("Nothing at all came in from there. Check that {to} is the connection this Mac uses."),
            n => format!("Other traffic does come in from there ({n} packets), so the network may refuse virtual machines."),
        };
        Some(format!(
            "On the switch \"{}\", a machine asked the network behind {to} for an address {} times in {} seconds and got no answer. {came}",
            s.name,
            self.times,
            (now - since).as_secs(),
        ))
    }
}

struct Shared {
    fabric: Fabric,
    by_path: HashMap<PathBuf, u32>,
    by_id: HashMap<u32, PathBuf>,
    next: u32,
    sender: UnixDatagram,
    uplink: Option<Box<dyn Uplink>>,
    /// Why this switch does not work.
    broken: Option<String>,
    start: Instant,
    out: Vec<u32>,
    watch: Watch,
}

impl Shared {
    fn now_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    fn deliver(&mut self, from: u32, frame: &[u8]) {
        if self.uplink.is_some() {
            self.watch.see(from == OUTSIDE, frame, Instant::now());
        }
        let now = self.now_us();
        let mut out = std::mem::take(&mut self.out);
        let vlan = self.fabric.forward(from, frame, now, &mut out);
        let inside = if from == OUTSIDE { untagged(frame) } else { None };
        for p in &out {
            // Whoever cannot keep up loses frames, as on a real network.
            if *p == OUTSIDE {
                if let Some(u) = &self.uplink {
                    if vlan == 0 { u.send(frame) } else { u.send(&tagged(frame, vlan)) }
                }
            } else if let Some(path) = self.by_id.get(p) {
                let _ = send_now(&self.sender, inside.as_deref().unwrap_or(frame), path);
            }
        }
        self.out = out;
    }
}

/// Where an [`Uplink`] hands in the frames it receives.
#[derive(Clone)]
pub struct Inlet(Arc<Mutex<Shared>>);

impl Inlet {
    pub fn receive(&self, frame: &[u8]) {
        self.0.lock().unwrap().deliver(OUTSIDE, frame);
    }
}

/// A switch stays for a while after its last machine. With other settings it is
/// another one, so that nobody meets the old one then.
fn sockets(paths: &Paths, s: &Switch) -> (PathBuf, PathBuf, PathBuf) {
    let id = if s.kind == SwitchKind::Private {
        s.id
    } else {
        let what = format!("{:?} {}", s.kind, s.interface.as_deref().unwrap_or_default());
        let hash = Sha256::new().chain_update(s.id).chain_update(what).finalize();
        Uuid::from_slice(&hash[..16]).unwrap_or(s.id)
    };
    let id = &id.simple().to_string()[..12];
    let run = paths.run_dir();
    (run.join(format!("c-{id}.sock")), run.join(format!("d-{id}.sock")), run.join(format!("s-{id}.lock")))
}

/// Whether a switch is still running. They end by themselves, half a minute after
/// their last machine.
pub fn any(paths: &Paths) -> bool {
    let all = std::fs::read_dir(paths.run_dir()).into_iter().flatten().flatten().map(|e| e.path());
    all.filter(|p| {
        p.extension().is_some_and(|e| e == "lock") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("s-"))
    })
    .any(|p| File::open(p).is_ok_and(|f| f.try_lock_shared().is_err()))
}

/// Runs the switch until nobody has used it for half a minute.
/// `connect` opens the way out, if this kind of switch has one.
pub fn serve(
    paths: &Paths,
    switch: &Switch,
    connect: impl FnOnce(Inlet) -> Result<Option<Box<dyn Uplink>>>,
) -> Result<()> {
    let (control, data, lock) = sockets(paths, switch);
    let lock = File::create(lock)?;
    if lock.try_lock().is_err() {
        return Ok(()); // Another process is this switch already.
    }
    let _ = std::fs::remove_file(&control);
    let _ = std::fs::remove_file(&data);
    let socket = UnixDatagram::bind(&data)?;
    make_room(&socket);
    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
    let listener = UnixListener::bind(&control)?;
    let sender = socket.try_clone()?;
    sender.set_nonblocking(false)?;
    let shared = Arc::new(Mutex::new(Shared {
        fabric: Fabric::default(),
        by_path: HashMap::new(),
        by_id: HashMap::new(),
        next: OUTSIDE,
        sender,
        uplink: None,
        broken: None,
        start: Instant::now(),
        out: Vec::new(),
        watch: Watch::default(),
    }));
    let uplink = connect(Inlet(shared.clone()));
    let mut limit = Duration::from_secs(30);
    {
        let mut s = shared.lock().unwrap();
        match uplink {
            Ok(None) => {}
            Ok(u) => {
                s.uplink = u;
                s.fabric.attach_trunk(OUTSIDE);
            }
            // Stay just long enough to tell the machine that asked.
            Err(e) => {
                s.broken = Some(e.message);
                limit = Duration::from_secs(3);
            }
        }
    }
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let _ = serve_port(c, &shared);
                });
            }
        });
    }

    let mut buf = vec![0u8; FRAME_MAX];
    let mut idle_since = Instant::now();
    loop {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                let Some(from) = from.as_pathname() else { continue };
                let mut s = shared.lock().unwrap();
                let Some(&port) = s.by_path.get(from) else { continue };
                s.deliver(port, &buf[..n]);
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // macOS: a machine left while a frame was on its way to it.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            Err(e) => return Err(e.into()),
        }
        let complaint = shared.lock().unwrap().watch.complaint(switch, Instant::now());
        if let Some(c) = complaint {
            events::append(&paths.events(), Level::Warning, None, c);
        }
        if !shared.lock().unwrap().fabric.is_unused() {
            idle_since = Instant::now();
        } else if idle_since.elapsed() > limit {
            let _ = std::fs::remove_file(&control);
            let _ = std::fs::remove_file(&data);
            // Outside of the lock: closing it waits for frames on their way in.
            let uplink = shared.lock().unwrap().uplink.take();
            drop(uplink);
            return Ok(());
        }
    }
}

/// macOS gives such a socket room for two full frames. When it is full, Apple's
/// framework stops sending, and the guest's adapter freezes.
fn make_room(s: &UnixDatagram) {
    use std::os::fd::AsRawFd;
    // Apple recommends a receive buffer several times the send buffer.
    for (opt, size) in [(libc::SO_SNDBUF, 1 << 20), (libc::SO_RCVBUF, 4 << 20)] {
        let size: libc::c_int = size;
        // SAFETY: `size` is a c_int, which is what both options expect.
        unsafe {
            libc::setsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&raw const size).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

/// Sends without ever waiting for a slow receiver.
fn send_now(s: &UnixDatagram, frame: &[u8], to: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a zeroed sockaddr_un is valid; the path length is checked below.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let path = to.as_os_str().as_bytes();
    if path.len() >= addr.sun_path.len() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    for (d, s) in addr.sun_path.iter_mut().zip(path) {
        *d = *s as libc::c_char;
    }
    // SAFETY: the buffer and address outlive the call.
    let r = unsafe {
        libc::sendto(
            s.as_raw_fd(),
            frame.as_ptr().cast(),
            frame.len(),
            libc::MSG_DONTWAIT,
            (&raw const addr).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// One control connection is one port. The port goes away with the connection,
/// and every further line on it is a new set of rules.
fn serve_port(stream: UnixStream, shared: &Mutex<Shared>) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let a: Attach = serde_json::from_str(&line)?;
    let mac = parse_mac(&a.mac)?;
    let id = {
        let mut s = shared.lock().unwrap();
        if let Some(why) = &s.broken {
            (&stream).write_all(format!("{}\n", why.replace('\n', " ")).as_bytes())?;
            return Ok(());
        }
        s.next += 1;
        let (id, now) = (s.next, s.now_us());
        s.fabric.attach(id, mac, a.policy, now);
        s.by_path.insert(a.path.clone(), id);
        s.by_id.insert(id, a.path.clone());
        id
    };
    (&stream).write_all(b"ok\n")?;
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Ok(policy) = serde_json::from_str(&line) {
            let mut s = shared.lock().unwrap();
            let now = s.now_us();
            s.fabric.set_policy(id, policy, now);
        }
    }
    let mut s = shared.lock().unwrap();
    s.fabric.detach(id);
    s.by_id.remove(&id);
    if s.by_path.get(&a.path) == Some(&id) {
        s.by_path.remove(&a.path);
    }
    Ok(())
}

/// A VM's connection to a switch.
pub struct Port {
    /// Connected datagram socket: one Ethernet frame per message.
    pub socket: UnixDatagram,
    path: PathBuf,
    control: UnixStream,
}

impl Port {
    /// Changes the adapter's rules while the machine runs.
    pub fn set_policy(&self, policy: &PortPolicy) -> Result<()> {
        let mut msg = serde_json::to_string(policy)?;
        msg.push('\n');
        (&self.control).write_all(msg.as_bytes()).map_err(|e| Error::io("The switch does not answer", e))
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Plugs an adapter into a switch, starting the switch when needed.
pub fn plug(paths: &Paths, worker: &Path, switch: &Switch, nic: Uuid, mac: &str, policy: &PortPolicy) -> Result<Port> {
    let (control, data, lock) = sockets(paths, switch);
    let log = lock.with_extension("log");
    let start = || {
        let _ = std::fs::remove_file(&log);
        crate::ipc::spawn_detached(worker, worker, &["switch", &switch.id.to_string()], paths, Some(&log))
    };
    let mut process: Option<Ended> = None;
    // macOS can take its time with a program that it has not seen before.
    let deadline = Instant::now() + Duration::from_secs(20);
    let stream = loop {
        if let Ok(s) = UnixStream::connect(&control) {
            break s;
        }
        match &process {
            None => process = Some(start()?),
            Some(p) if p.has_failed() => {
                let log = std::fs::read_to_string(&log).unwrap_or_default();
                let why = log.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it gave no reason");
                return Err(Error::new("switch", format!("The switch did not start: {why}")));
            }
            // It met one that was just ending, after closing its sockets.
            Some(p) if p.is_over() => {
                std::thread::sleep(Duration::from_millis(100));
                process = Some(start()?);
            }
            Some(_) => {}
        }
        if Instant::now() > deadline {
            return Err(Error::new("switch", "The switch did not start within 20 seconds. Try again."));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let path = paths.run_dir().join(format!("n-{}.sock", &nic.simple().to_string()[..12]));
    let _ = std::fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path)?;
    socket.connect(&data)?;
    make_room(&socket);
    let mut msg = serde_json::to_string(&Attach { path: path.clone(), mac: mac.into(), policy: policy.clone() })?;
    msg.push('\n');
    (&stream).write_all(msg.as_bytes())?;
    let mut ok = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut ok)?;
    if ok.trim() != "ok" {
        let _ = std::fs::remove_file(&path);
        let why = if ok.trim().is_empty() { "The switch refused the adapter." } else { ok.trim() };
        return Err(Error::new("switch", why));
    }
    Ok(Port { socket, path, control: stream })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn external(interface: &str) -> Switch {
        let id = Uuid::from_u128(7);
        Switch { id, name: "Office".into(), notes: String::new(), kind: SwitchKind::External, interface: Some(interface.into()) }
    }

    /// An IPv4 frame with UDP between these ports.
    fn udp(from: u16, to: u16) -> Vec<u8> {
        let mut f = vec![0; 300];
        f[12..14].copy_from_slice(&[8, 0]);
        f[14] = 0x45;
        f[23] = 17;
        f[34..36].copy_from_slice(&from.to_be_bytes());
        f[36..38].copy_from_slice(&to.to_be_bytes());
        f
    }

    #[test]
    fn a_network_without_addresses_is_named_once() {
        let (s, start) = (external("en0"), Instant::now());
        let at = |secs| start + Duration::from_secs(secs);
        let (ask, answer, other) = (udp(68, 67), udp(67, 68), udp(5353, 5353));
        let mut w = Watch::default();
        w.see(true, &other, at(0));
        for t in [1, 5, 13] {
            w.see(false, &ask, at(t));
        }
        assert_eq!(w.complaint(&s, at(20)), None, "too early");
        let c = w.complaint(&s, at(21)).unwrap();
        assert!(c.contains("\"Office\"") && c.contains("3 times in 20 seconds") && c.contains("that en0 is the connection"), "{c}");
        assert_eq!(w.complaint(&s, at(60)), None, "once is enough");

        // An answer, and then none again while others can be heard.
        w.see(true, &answer, at(61));
        for t in [100, 104, 112, 128] {
            w.see(false, &ask, at(t));
            w.see(true, &other, at(t));
        }
        let c = w.complaint(&s, at(130)).unwrap();
        assert!(c.contains("(4 packets)") && c.contains("may refuse"), "{c}");

        // Everything is as it should be.
        let mut w = Watch::default();
        w.see(false, &ask, at(0));
        w.see(true, &answer, at(1));
        assert_eq!(w.complaint(&s, at(100)), None);
    }

    #[test]
    fn a_switch_with_another_connection_is_another_process() {
        let p = Paths::at("/x".into());
        let old = sockets(&p, &external("en3"));
        assert_ne!(sockets(&p, &external("en0")), old);
        assert_eq!(sockets(&p, &external("en3")), old);
        assert!(old.0.to_string_lossy().len() < 40);
    }
}

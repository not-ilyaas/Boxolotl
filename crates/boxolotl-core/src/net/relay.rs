//! Passes what comes in at a port of this Mac on to a machine.
//!
//! Apple's NAT has no such ports of its own. But this Mac can reach the machines
//! behind it, so the process of the machine stands in between.

use crate::model::{Forward, Protocol};
use crate::{Error, Result};
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where the machine may be, the likeliest first. With `true`, the last answer
/// did not help, so it is worth asking the machine again.
pub type Find = Arc<dyn Fn(bool) -> Vec<Ipv4Addr> + Send + Sync>;

/// More at once than this are turned away, so that nobody in the network can
/// use up what the machine's process needs.
const MOST: usize = 250;
const CONNECT: Duration = Duration::from_secs(4);
/// UDP has no goodbye. Whoever was silent for this long is gone.
const SILENT: Duration = Duration::from_secs(120);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn place(f: &Forward) -> SocketAddr {
    let ip = if f.local_only { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    (ip, f.mac_port).into()
}

fn refused(f: &Forward, e: &io::Error) -> Error {
    let port = f.mac_port;
    match e.kind() {
        ErrorKind::AddrInUse => {
            Error::new("port_in_use", format!("Another program or machine already uses port {port} of this Mac."))
        }
        // macOS gives them away, but only for all of its addresses together.
        ErrorKind::PermissionDenied if f.local_only => Error::new(
            "port_denied",
            format!("macOS does not give away port {port} for this Mac only. Choose a port from 1024 on."),
        ),
        ErrorKind::PermissionDenied => {
            Error::new("port_denied", format!("This Mac does not give away port {port}. Choose one from 1024 on."))
        }
        _ => Error::new("port", format!("Port {port} of this Mac cannot be used: {e}")),
    }
}

/// Says why the port cannot be used, if it cannot.
pub fn check(f: &Forward) -> Result<()> {
    let bind = |a: SocketAddr| match f.protocol {
        Protocol::Tcp => TcpListener::bind(a).map(drop),
        Protocol::Udp => UdpSocket::bind(a).map(drop),
    };
    // macOS lets two programs have the same port at different addresses. Then
    // it would depend on the visitor whom they meet.
    let all: [IpAddr; 4] = [
        Ipv4Addr::UNSPECIFIED.into(),
        Ipv4Addr::LOCALHOST.into(),
        Ipv6Addr::UNSPECIFIED.into(),
        Ipv6Addr::LOCALHOST.into(),
    ];
    for ip in all {
        if let Err(e) = bind((ip, f.mac_port).into())
            && e.kind() == ErrorKind::AddrInUse
        {
            return Err(refused(f, &e));
        }
    }
    bind(place(f)).map_err(|e| refused(f, &e))
}

/// An open port. It closes, with everything that goes through it, when this is
/// dropped.
pub struct Relay {
    shared: Arc<Shared>,
    main: JoinHandle<()>,
    /// UDP. Those who bring answers borrow it.
    socket: Weak<UdpSocket>,
}

struct Shared {
    rule: Forward,
    find: Find,
    closing: AtomicBool,
    trouble: Mutex<Option<String>>,
    busy: AtomicUsize,
    /// Both ends of every connection.
    open: Mutex<HashMap<u64, [Arc<TcpStream>; 2]>>,
    next: AtomicU64,
}

impl Relay {
    pub fn open(rule: &Forward, find: Find) -> Result<Self> {
        check(rule)?;
        let shared = Arc::new(Shared {
            rule: rule.clone(),
            find,
            closing: AtomicBool::new(false),
            trouble: Mutex::default(),
            busy: AtomicUsize::new(0),
            open: Mutex::default(),
            next: AtomicU64::new(0),
        });
        let s = shared.clone();
        let no = |e: io::Error| refused(rule, &e);
        let mut socket = Weak::new();
        let main = match rule.protocol {
            Protocol::Tcp => {
                let l = TcpListener::bind(place(rule)).map_err(no)?;
                std::thread::spawn(move || s.accept(&l))
            }
            Protocol::Udp => {
                let u = Arc::new(UdpSocket::bind(place(rule)).map_err(no)?);
                socket = Arc::downgrade(&u);
                std::thread::spawn(move || s.receive(&u))
            }
        };
        Ok(Self { shared, main, socket })
    }

    /// Why the last connection did not reach the machine.
    pub fn trouble(&self) -> Option<String> {
        lock(&self.shared.trouble).clone()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        for end in lock(&self.shared.open).values().flatten() {
            let _ = end.shutdown(Shutdown::Both);
        }
        // Whoever waits for a visitor only notices when one comes.
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, self.shared.rule.mac_port));
        let woken = match self.shared.rule.protocol {
            Protocol::Tcp => TcpStream::connect_timeout(&here, Duration::from_secs(1)).is_ok(),
            Protocol::Udp => UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|u| u.send_to(&[], here)).is_ok(),
        };
        // After this, the port is free for someone else. It may be looking for
        // the machine just now, which can take longer than anybody should wait.
        let end = Instant::now() + Duration::from_secs(1);
        let there = || !self.main.is_finished() || self.socket.strong_count() > 0;
        while woken && there() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Counts someone who is being served.
struct Turn(Arc<Shared>);
impl Turn {
    fn take(s: &Arc<Shared>) -> Option<Self> {
        let t = Self(s.clone());
        (s.busy.fetch_add(1, Ordering::SeqCst) < MOST).then_some(t)
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

/// These threads only copy, and there can be many.
fn small(f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new().stack_size(128 << 10).spawn(f).is_ok()
}

impl Shared {
    fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
    fn note(&self, trouble: Option<String>) {
        *lock(&self.trouble) = trouble;
    }

    fn why(&self, ip: Ipv4Addr, e: &io::Error) -> String {
        let port = self.rule.port;
        match e.kind() {
            ErrorKind::ConnectionRefused => format!("Nothing in the machine answers on port {port}."),
            ErrorKind::TimedOut | ErrorKind::WouldBlock => {
                format!("The machine at {ip} does not answer. Its firewall may block port {port}.")
            }
            ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::PermissionDenied => format!(
                "The machine at {ip} cannot be reached. Its firewall may block port {port}, or macOS does not let \
                 Boxolotl into the local network: see Privacy & Security in System Settings."
            ),
            _ => format!("The machine at {ip} cannot be reached: {e}"),
        }
    }

    // ---- TCP ---------------------------------------------------------------

    fn accept(self: &Arc<Self>, l: &TcpListener) {
        for c in l.incoming() {
            if self.closing() {
                return;
            }
            let Ok(client) = c else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            if let Some(turn) = Turn::take(self) {
                small(move || turn.0.pass_on(client));
            }
        }
    }

    /// Whether anything answers there. The port for SSH is one that firewalls
    /// often let through, and a refusal is an answer as well.
    fn is_there(ip: Ipv4Addr) -> bool {
        match TcpStream::connect_timeout(&(ip, 22).into(), Duration::from_secs(1)) {
            Ok(_) => true,
            Err(e) => e.kind() == ErrorKind::ConnectionRefused,
        }
    }

    fn reach(&self) -> std::result::Result<TcpStream, String> {
        let mut last = "The machine's address is not known. It may still be starting. If it stays like this, install the \
                        guest agent in it: qemu-guest-agent."
            .to_owned();
        let mut tried = Vec::new();
        for again in [false, true] {
            for ip in (self.find)(again) {
                if tried.contains(&ip) || self.closing() {
                    continue;
                }
                tried.push(ip);
                match TcpStream::connect_timeout(&(ip, self.rule.port).into(), CONNECT) {
                    Ok(s) => return Ok(s),
                    // It is there, but does not want to talk.
                    Err(e) if e.kind() == ErrorKind::ConnectionRefused => return Err(self.why(ip, &e)),
                    Err(_) if Self::is_there(ip) => {
                        let port = self.rule.port;
                        return Err(format!(
                            "The machine's firewall blocks port {port}. Allow it there. In Fedora, for example: \
                             sudo firewall-cmd --add-port={port}/tcp"
                        ));
                    }
                    Err(e) => last = self.why(ip, &e),
                }
            }
        }
        Err(last)
    }

    fn pass_on(&self, client: TcpStream) {
        let machine = match self.reach() {
            Ok(m) => m,
            Err(e) => return self.note(Some(e)),
        };
        self.note(None);
        let _ = (client.set_nodelay(true), machine.set_nodelay(true));
        notice_absence(&client);
        let ends = [Arc::new(client), Arc::new(machine)];
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.open).insert(id, ends.clone());
        if !self.closing() {
            let [a, b] = ends.clone();
            let (over, end) = std::sync::mpsc::channel::<()>();
            let there = small(move || {
                copy(&a, &b);
                drop(over);
            });
            if there {
                copy(&ends[1], &ends[0]);
                // Nothing is ever sent. This ends when the other side is done.
                let _ = end.recv();
            }
        }
        lock(&self.open).remove(&id);
    }

    // ---- UDP ---------------------------------------------------------------

    fn receive(self: &Arc<Self>, port: &Arc<UdpSocket>) {
        let guests: Arc<Mutex<HashMap<SocketAddr, Arc<Guest>>>> = Arc::default();
        let mut b = vec![0; 1 << 16];
        loop {
            let r = port.recv_from(&mut b);
            if self.closing() {
                return;
            }
            let Ok((n, from)) = r else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let known = lock(&guests).get(&from).cloned();
            // The machine may have another address by now.
            let now = (self.find)(false).first().copied();
            let guest = match known {
                Some(g) if now.is_none_or(|ip| ip == g.ip) => g,
                _ => match self.welcome(from, now, port, &guests) {
                    Some(g) => g,
                    None => continue,
                },
            };
            *lock(&guest.seen) = Instant::now();
            match guest.socket.send(&b[..n]) {
                Ok(_) => {}
                Err(e) => self.note(Some(self.why(guest.ip, &e))),
            }
        }
    }

    /// Every sender gets a socket of its own, so that answers find their way back.
    fn welcome(
        self: &Arc<Self>,
        from: SocketAddr,
        ip: Option<Ipv4Addr>,
        port: &Arc<UdpSocket>,
        guests: &Arc<Mutex<HashMap<SocketAddr, Arc<Guest>>>>,
    ) -> Option<Arc<Guest>> {
        let turn = Turn::take(self)?;
        let Some(ip) = ip.or_else(|| (self.find)(true).first().copied()) else {
            self.note(Some("The machine's address is not known.".into()));
            return None;
        };
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect((ip, self.rule.port)).ok()?;
        socket.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        self.note(None);
        let g = Arc::new(Guest { ip, socket, seen: Mutex::new(Instant::now()) });
        lock(guests).insert(from, g.clone());
        // Weak, so that the port is free as soon as nobody listens there.
        let (mine, port, all): (_, Weak<UdpSocket>, _) = (g.clone(), Arc::downgrade(port), guests.clone());
        small(move || {
            turn.0.answer(&mine, from, &port);
            let mut all = lock(&all);
            if all.get(&from).is_some_and(|g| Arc::ptr_eq(g, &mine)) {
                all.remove(&from);
            }
        });
        Some(g)
    }

    fn answer(&self, g: &Guest, to: SocketAddr, port: &Weak<UdpSocket>) {
        let mut b = vec![0; 1 << 16];
        while !self.closing() && lock(&g.seen).elapsed() < SILENT {
            match g.socket.recv(&mut b) {
                Ok(n) => {
                    *lock(&g.seen) = Instant::now();
                    let Some(p) = port.upgrade() else { return };
                    let _ = p.send_to(&b[..n], to);
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => {
                    self.note(Some(self.why(g.ip, &e)));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

/// Someone who sends to the port.
struct Guest {
    ip: Ipv4Addr,
    socket: UdpSocket,
    seen: Mutex<Instant>,
}

/// Until one side says that it is done. The other direction may go on.
fn copy(mut from: &TcpStream, mut to: &TcpStream) {
    let mut b = vec![0; 64 << 10];
    loop {
        match from.read(&mut b) {
            Ok(0) => {
                let _ = to.shutdown(Shutdown::Write);
                return;
            }
            Ok(n) if to.write_all(&b[..n]).is_ok() => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            _ => {
                let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
                return;
            }
        }
    }
}

/// A phone that left the network does not say goodbye.
fn notice_absence(s: &TcpStream) {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let on: libc::c_int = 1;
        // SAFETY: the socket is open, and the value is a c_int of the given size.
        unsafe {
            libc::setsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&raw const on).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(not(unix))]
    let _ = s;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Below those that the system gives to other tests at the same time.
    fn free(protocol: Protocol) -> u16 {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let n = std::process::id() as usize * 40 + NEXT.fetch_add(1, Ordering::Relaxed);
            let mac_port = 10_000 + (n % 20_000) as u16;
            if check(&Forward { protocol, mac_port, port: 1, local_only: false }).is_ok() {
                return mac_port;
            }
        }
    }
    fn rule(protocol: Protocol, port: u16) -> Forward {
        Forward { protocol, mac_port: free(protocol), port, local_only: true }
    }
    /// A program that another test is just starting has all our sockets for a
    /// moment.
    fn open(r: &Forward, find: Find) -> Relay {
        until("the port", || check(r).is_ok());
        Relay::open(r, find).unwrap()
    }
    fn here() -> Find {
        Arc::new(|_| vec![Ipv4Addr::LOCALHOST])
    }
    fn dial(r: &Forward) -> TcpStream {
        let s = TcpStream::connect((Ipv4Addr::LOCALHOST, r.mac_port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s
    }
    /// Reads everything first and answers then, like an old web server.
    fn serve(l: TcpListener) {
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut all = Vec::new();
                    s.read_to_end(&mut all).unwrap();
                    all.reverse();
                    let _ = s.write_all(&all);
                });
            }
        });
    }
    fn ask(r: &Forward, what: &[u8]) -> Vec<u8> {
        let mut s = dial(r);
        let mut answer = Vec::new();
        let _ = s.write_all(what).and_then(|()| s.shutdown(Shutdown::Write)).and_then(|()| s.read_to_end(&mut answer));
        answer
    }
    fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn connections_arrive_in_the_machine_and_answers_come_back() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let r = rule(Protocol::Tcp, l.local_addr().unwrap().port());
        serve(l);
        let relay = open(&r, here());
        assert_eq!(ask(&r, b"hello"), b"olleh");
        // Several at once, and more than fits into the buffers on the way.
        let big: Vec<u8> = (0..8 << 20).map(|i: u32| (i % 251) as u8).collect();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| assert!(ask(&r, &big).iter().rev().eq(&big)));
            }
        });
        assert_eq!(relay.trouble(), None);
        until("the connections to end", || relay.shared.busy.load(Ordering::SeqCst) == 0);
        assert!(lock(&relay.shared.open).is_empty());
    }

    #[test]
    fn it_says_why_nobody_gets_through() {
        let r = rule(Protocol::Tcp, free(Protocol::Tcp));
        let relay = open(&r, here());
        assert!(ask(&r, b"hello").is_empty());
        assert_eq!(relay.trouble().unwrap(), format!("Nothing in the machine answers on port {}.", r.port));
        // The program in the machine starts later.
        serve(TcpListener::bind((Ipv4Addr::LOCALHOST, r.port)).unwrap());
        assert_eq!(ask(&r, b"hello"), b"olleh");
        assert_eq!(relay.trouble(), None);
    }

    #[test]
    fn the_machine_is_asked_when_its_address_is_not_known() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let r = rule(Protocol::Tcp, l.local_addr().unwrap().port());
        serve(l);
        let slow: Find = Arc::new(|again| if again { vec![Ipv4Addr::LOCALHOST] } else { Vec::new() });
        let relay = open(&r, slow);
        assert_eq!(ask(&r, b"abc"), b"cba");
        drop(relay);
        let relay = open(&r, Arc::new(|_| Vec::new()));
        assert!(ask(&r, b"abc").is_empty());
        assert!(relay.trouble().unwrap().contains("address is not known"));
    }

    #[test]
    fn closing_a_port_ends_everything_and_frees_it() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let r = rule(Protocol::Tcp, l.local_addr().unwrap().port());
        serve(l);
        for _ in 0..3 {
            let relay = open(&r, here());
            let mut s = dial(&r);
            s.write_all(b"half of a").unwrap();
            until("the connection", || lock(&relay.shared.open).len() == 1);
            let begin = Instant::now();
            drop(relay);
            // Ended, in one way or the other, and not just silent.
            assert!(matches!(s.read(&mut [0; 9]), Ok(0) | Err(_)));
            assert!(begin.elapsed() < Duration::from_secs(2), "{:?}", begin.elapsed());
        }
        open(&r, here());
    }

    #[test]
    fn a_port_that_is_taken_is_named() {
        for p in [Protocol::Tcp, Protocol::Udp] {
            let r = rule(p, 80);
            let first = open(&r, here());
            for e in [check(&r).unwrap_err(), Relay::open(&r, here()).err().unwrap()] {
                assert_eq!(e.code, "port_in_use");
                assert!(e.message.contains(&format!("already uses port {}", r.mac_port)), "{}", e.message);
            }
            drop(first);
            open(&r, here());
        }
    }

    #[test]
    fn datagrams_find_their_way_back() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let r = rule(Protocol::Udp, server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let mut b = [0; 2000];
            while let Ok((n, from)) = server.recv_from(&mut b) {
                b[..n].reverse();
                let _ = server.send_to(&b[..n], from);
            }
        });
        let relay = open(&r, here());
        let clients: Vec<UdpSocket> = (0..5).map(|_| UdpSocket::bind("127.0.0.1:0").unwrap()).collect();
        for round in 0..3 {
            for (i, c) in clients.iter().enumerate() {
                c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                c.send_to(format!("{round}-{i}").as_bytes(), (Ipv4Addr::LOCALHOST, r.mac_port)).unwrap();
            }
            for (i, c) in clients.iter().enumerate() {
                let mut b = [0; 20];
                let (n, from) = c.recv_from(&mut b).unwrap();
                assert_eq!((&b[..n], from.port()), (format!("{i}-{round}").as_bytes(), r.mac_port));
            }
        }
        assert_eq!(relay.shared.busy.load(Ordering::SeqCst), 5);
        let begin = Instant::now();
        drop(relay);
        open(&r, here());
        assert!(begin.elapsed() < Duration::from_secs(2), "{:?}", begin.elapsed());
    }

    /// Needs a network where one port is blocked: BX_BLOCKED=8000.
    #[test]
    #[ignore = "needs a blocked port"]
    fn a_firewall_is_named() {
        let r = rule(Protocol::Tcp, std::env::var("BX_BLOCKED").unwrap().parse().unwrap());
        let relay = open(&r, here());
        assert!(ask(&r, b"hello").is_empty());
        let said = relay.trouble().unwrap();
        println!("{said}");
        assert!(said.starts_with(&format!("The machine's firewall blocks port {}.", r.port)));
    }

    #[test]
    fn nobody_can_open_connections_without_end() {
        let r = rule(Protocol::Tcp, 80);
        let relay = open(&r, here());
        let mut all: Vec<_> = (0..MOST).map(|_| Turn::take(&relay.shared).unwrap()).collect();
        assert!(Turn::take(&relay.shared).is_none());
        all.pop();
        assert!(Turn::take(&relay.shared).is_some());
    }
}

//! The conversation over a line without connections: the serial port between a
//! QEMU machine and this Mac.
//!
//! Nobody tells this end that the helper in the guest has ended or started again,
//! and half of what either side said may still be on its way then. So everything
//! goes in small packets, and each says which talk it belongs to. The guest
//! chooses a number for a talk and asks for it until this end agrees. Whatever
//! belongs to another talk is left out.

use crate::talk::{later, ready};
use crate::{Board, Gate, Side, run};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

const START: [u8; 4] = *b"BxSe";
/// The start, the kind, the number of the talk and the size of the rest.
const HEAD: usize = 11;
/// The most that a packet has, with its head. The driver in Windows takes and
/// gives one page at a time.
const PACKET: usize = 4096;

/// The guest wants a new talk.
const OPEN: u8 = 1;
/// This end agrees.
const OPENED: u8 = 2;
const DATA: u8 = 3;
/// This talk is over, or was never opened.
const GONE: u8 = 4;

/// More than this only waits when the guest asks a lot and never reads.
const MOST_WAITING: usize = 16 * PACKET;

/// The kind, the number of the talk and the rest.
type Packet<'a> = (u8, u32, &'a [u8]);

fn pack(kind: u8, talk: u32, data: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(HEAD + data.len());
    p.extend(START);
    p.push(kind);
    p.extend(talk.to_be_bytes());
    p.extend((data.len() as u16).to_be_bytes());
    p.extend(data);
    p
}

/// The next whole packet, and how much of `all` is used up with it. Leftovers of
/// an earlier talk come first, so it looks for the start of one.
fn unpack(all: &[u8]) -> (usize, Option<Packet<'_>>) {
    let mut at = 0;
    while let Some((head, rest)) = all[at..].split_at_checked(HEAD) {
        let size = u16::from_be_bytes([head[9], head[10]]) as usize;
        if head[..4] == START && size <= PACKET - HEAD {
            let Some(data) = rest.get(..size) else { break };
            let talk = u32::from_be_bytes([head[5], head[6], head[7], head[8]]);
            return (at + HEAD + size, Some((head[4], talk, data)));
        }
        at += 1;
    }
    (at, None)
}

struct Line<S> {
    port: S,
    inbox: Vec<u8>,
    /// Whole packets. A guest that got a part of one would take the next for the
    /// rest of it, so they are always sent to the end.
    outbox: Vec<u8>,
    sent: usize,
    talk: Option<u32>,
    /// The guest wants this one instead.
    wanted: Option<u32>,
    /// The guest has ended the talk.
    over: bool,
    /// The machine is off.
    ended: bool,
    refused: Option<Instant>,
}

impl<S: Read + Write + AsFd> Line<S> {
    fn new(port: S) -> Self {
        Self {
            port,
            inbox: Vec::new(),
            outbox: Vec::new(),
            sent: 0,
            talk: None,
            wanted: None,
            over: false,
            ended: false,
            refused: None,
        }
    }

    /// Reads what is there, but not more than `most`.
    fn fill(&mut self, most: usize) -> io::Result<()> {
        let before = self.inbox.len();
        self.inbox.resize(before + most, 0);
        let r = later(self.port.read(&mut self.inbox[before..]));
        self.inbox.truncate(before + r.as_ref().map_or(0, |n| n.unwrap_or(0)));
        self.ended |= matches!(r, Ok(Some(0)) | Err(_));
        r.map(drop)
    }

    fn tell(&mut self, kind: u8, talk: u32) {
        if self.outbox.len() < MOST_WAITING {
            self.outbox.extend(pack(kind, talk, &[]));
        }
    }

    /// Goes through what has arrived and returns what belongs to the talk.
    fn sort(&mut self) -> Vec<u8> {
        let inbox = std::mem::take(&mut self.inbox);
        let (mut at, mut data) = (0, Vec::new());
        loop {
            let (used, packet) = unpack(&inbox[at..]);
            at += used;
            let Some((kind, talk, d)) = packet else { break };
            let current = self.talk == Some(talk);
            match kind {
                // The answer came too late, or not at all.
                OPEN if current => self.tell(OPENED, talk),
                OPEN => self.wanted = Some(talk),
                DATA if current => data.extend(d),
                // The guest thinks they are still talking. One word is enough.
                DATA if self.talk.is_none() && self.refused.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) => {
                    self.refused = Some(Instant::now());
                    self.tell(GONE, talk);
                }
                GONE if current => self.over = true,
                _ => {}
            }
        }
        self.inbox = inbox[at..].to_vec();
        data
    }

    /// Waits until the guest wants to talk. `false` when it never will.
    fn wait(&mut self) -> io::Result<bool> {
        if let Some(t) = self.talk.take() {
            self.tell(GONE, t);
        }
        self.over = false;
        loop {
            if let Some(t) = self.wanted.take() {
                self.talk = Some(t);
                self.tell(OPENED, t);
                return Ok(true);
            }
            if self.ended {
                return Ok(false);
            }
            later(self.flush().map(|()| 0))?;
            let (read, _) = ready(self.port.as_fd(), !self.outbox.is_empty(), Duration::from_secs(60))?;
            if read {
                self.fill(1 << 16)?;
                self.sort();
            }
        }
    }
}

impl<S: AsFd> AsFd for Line<S> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.port.as_fd()
    }
}

/// The talk's own data, for [`run`].
impl<S: Read + Write + AsFd> Read for Line<S> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        // The start of a packet may be here already, and all has to fit.
        let most = to.len().checked_sub(PACKET).filter(|n| *n > 0).ok_or(io::ErrorKind::InvalidInput)?;
        self.fill(most)?;
        let data = self.sort();
        if self.wanted.is_some() {
            return Err(io::Error::new(io::ErrorKind::ConnectionReset, "The helper in the machine has started again."));
        }
        if self.over || self.ended {
            return Ok(0);
        }
        if data.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        to[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

impl<S: Read + Write + AsFd> Write for Line<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.flush()?;
        let Some(talk) = self.talk else { return Err(io::ErrorKind::NotConnected.into()) };
        let n = data.len().min(PACKET - HEAD);
        self.outbox = pack(DATA, talk, &data[..n]);
        later(self.flush().map(|()| 0))?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.sent < self.outbox.len() {
            match self.port.write(&self.outbox[self.sent..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.ended |= e.kind() != io::ErrorKind::WouldBlock;
                    return Err(e);
                }
            }
        }
        self.outbox.clear();
        self.sent = 0;
        Ok(())
    }
}

/// What happens on the line, for whoever shows it.
#[derive(Debug)]
pub enum News<'a> {
    /// With the version of the helper.
    Connected(u32),
    Gone(Option<&'a io::Error>),
}

/// Keeps both clipboards the same, with one helper after the other, until the
/// machine is off. `port` must not block.
pub fn serve<B: Board>(
    port: impl Read + Write + AsFd,
    side: &mut Side<B>,
    gate: &dyn Fn() -> Gate,
    news: &mut dyn FnMut(News),
) -> io::Result<()> {
    let mut line = Line::new(port);
    while line.wait()? {
        let r = run(&mut line, side, &|| Some(gate()), &mut |v| news(News::Connected(v)));
        news(News::Gone(r.as_ref().err()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Fake, text};
    use crate::{Clip, Kind, Message, Role, VERSION};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;

    /// The guest's end, which does what its helper does or what it should not.
    struct Guest {
        port: UnixStream,
        inbox: Vec<u8>,
    }
    impl Guest {
        fn say(&mut self, bytes: &[u8]) {
            self.port.write_all(bytes).unwrap();
        }
        fn send(&mut self, talk: u32, m: &Message) {
            for d in m.encode().chunks(PACKET - HEAD) {
                self.say(&pack(DATA, talk, d));
            }
        }
        /// The next packet that is not a sign of life.
        fn hear(&mut self) -> (u8, u32, Vec<u8>) {
            loop {
                let (used, found) = unpack(&self.inbox);
                let found = found.map(|(k, t, d)| (k, t, d.to_vec()));
                self.inbox.drain(..used);
                match found {
                    Some(p) if p.2 != Message::Ping.encode() => return p,
                    Some(_) => {}
                    None => {
                        let mut part = [0; 5000];
                        let n = self.port.read(&mut part).expect("an answer");
                        assert_ne!(n, 0, "the line has ended");
                        self.inbox.extend(&part[..n]);
                    }
                }
            }
        }
        fn message(&mut self, talk: u32) -> Message {
            let mut all = Vec::new();
            loop {
                let (kind, of, data) = self.hear();
                assert_eq!((kind, of), (DATA, talk));
                all.extend(data);
                if let Some(m) = Message::take(&mut all).unwrap() {
                    return m;
                }
            }
        }
        /// Opens a talk and greets, as the helper does.
        fn open(&mut self, talk: u32) {
            self.say(&pack(OPEN, talk, &[]));
            // What is left of an earlier talk comes first.
            while !matches!(self.hear(), (OPENED, t, _) if t == talk) {}
            self.send(talk, &Message::Hello(9));
            assert_eq!(self.message(talk), Message::Hello(VERSION));
        }
    }

    struct Mac {
        orders: mpsc::Sender<Option<Clip>>,
        news: mpsc::Receiver<String>,
        done: std::thread::JoinHandle<io::Result<()>>,
    }
    impl Mac {
        fn hears(&self, what: &str) {
            let n = self.news.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(n.contains(what), "{n} instead of {what}");
        }
    }

    fn start() -> (Mac, Guest) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        theirs.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let ((orders, take), (tell, news)) = (mpsc::channel(), mpsc::channel());
        let done = std::thread::spawn(move || {
            let board = Fake::default();
            let mut side = Side::new(board.clone(), Role::Mac);
            let last = std::cell::RefCell::new(None);
            let copied = tell.clone();
            serve(
                ours,
                &mut side,
                &|| {
                    if board.now() != *last.borrow() {
                        *last.borrow_mut() = board.now();
                        let size = board.now().unwrap().parts().map(|p| p.1.len()).sum::<usize>();
                        let _ = copied.send(format!("copied {size}"));
                    }
                    if let Ok(c) = take.try_recv() {
                        board.copy(c);
                        *last.borrow_mut() = board.now();
                    }
                    Gate::OPEN
                },
                &mut |n| {
                    let _ = tell.send(format!("{n:?}"));
                },
            )
        });
        (Mac { orders, news, done }, Guest { port: theirs, inbox: Vec::new() })
    }

    #[test]
    fn both_directions_and_the_end_of_the_machine() {
        let (mac, mut guest) = start();
        guest.open(7);
        mac.hears("Connected(9)");
        guest.send(7, &Message::Clip(text("from the guest")));
        assert_eq!(guest.message(7), Message::Got);
        mac.hears("copied 14");
        mac.orders.send(text("from the Mac")).unwrap();
        assert_eq!(guest.message(7), Message::Clip(text("from the Mac")));
        guest.send(7, &Message::Got);
        // More than one packet, and more than the line holds.
        let big = Clip::new(vec![(Kind::Text, vec![b'x'; 3 << 20])]);
        mac.orders.send(big.clone()).unwrap();
        assert_eq!(guest.message(7), Message::Clip(big));
        guest.send(7, &Message::Got);
        guest.send(7, &Message::Clip(Clip::new(vec![(Kind::Text, vec![b'y'; 2 << 20])])));
        assert_eq!(guest.message(7), Message::Got);
        mac.hears(&format!("copied {}", 2 << 20));
        drop(guest);
        mac.hears("Gone(None)");
        mac.done.join().unwrap().unwrap();
    }

    #[test]
    fn a_helper_that_was_ended_halfway_leaves_nothing_behind() {
        let (mac, mut guest) = start();
        guest.open(1);
        mac.hears("Connected");
        // It is ended in the middle of a packet of a large clip.
        let clip = Message::Clip(Clip::new(vec![(Kind::Text, vec![b'x'; 1 << 20])])).encode();
        guest.say(&pack(DATA, 1, &clip[..PACKET - HEAD]));
        guest.say(&pack(DATA, 1, &clip[..PACKET - HEAD])[..100]);
        // The next one starts with enough nothing to fill that packet.
        guest.say(&[0; PACKET]);
        mac.orders.send(text("for the next")).unwrap();
        guest.open(2);
        mac.hears("started again");
        mac.hears("Connected");
        assert_eq!(guest.message(2), Message::Clip(text("for the next")));
        guest.send(2, &Message::Clip(text("abc")));
        assert_eq!(guest.message(2), Message::Got);
        mac.hears("copied 3");
        // Asking twice changes nothing, and old packets do not matter.
        guest.say(&pack(OPEN, 2, &[]));
        assert_eq!(guest.hear().0, OPENED);
        guest.send(1, &Message::Clip(text("old")));
        guest.say(&pack(GONE, 1, &[]));
        guest.send(2, &Message::Clip(text("abcd")));
        assert_eq!(guest.message(2), Message::Got);
        mac.hears("copied 4");
        // It says that it goes.
        guest.say(&pack(GONE, 2, &[]));
        mac.hears("Gone(None)");
    }

    #[test]
    fn a_guest_that_talks_to_nobody_or_nonsense_hears_so() {
        let (mac, mut guest) = start();
        // As after a pause, when this end has given up.
        guest.send(5, &Message::Ping);
        guest.send(5, &Message::Ping);
        assert_eq!(guest.hear(), (GONE, 5, vec![]));
        guest.open(6);
        mac.hears("Connected");
        guest.say(&pack(DATA, 6, b"GET / HTTP/1.1"));
        mac.hears("something else than a clipboard");
        assert_eq!(guest.hear(), (GONE, 6, vec![]));
        // Bytes that only look like a packet do not stop the line for long.
        guest.say(b"BxSe\x03\0\0\0\x06\xff\xffBxS");
        guest.open(8);
        mac.hears("Connected");
    }

    #[test]
    fn packets_are_found_in_anything() {
        let p = pack(DATA, 0x0102_0304, b"abc");
        assert_eq!(p, b"BxSe\x03\x01\x02\x03\x04\0\x03abc");
        let found = (DATA, 0x0102_0304, &b"abc"[..]);
        assert_eq!(unpack(&p), (14, Some(found)));
        assert_eq!(unpack(&p[..13]), (0, None));
        let after = [b"BxBxS\0\0".as_slice(), &p, b"Bx"].concat();
        assert_eq!(unpack(&after), (21, Some(found)));
        assert_eq!(unpack(&after[21..]), (0, None));
        assert_eq!(unpack(&[0; 100]).0, 100 - HEAD + 1);
    }
}

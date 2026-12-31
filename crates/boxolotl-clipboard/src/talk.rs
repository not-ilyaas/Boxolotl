//! The conversation over one connection.

use crate::{Board, Gate, MOST, Message, Side, VERSION};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

/// How often to look at the clipboard.
const TICK: Duration = Duration::from_millis(150);
const PING: Duration = Duration::from_secs(3);
/// A machine that was saved, paused or reset leaves dead connections behind.
const SILENCE: Duration = Duration::from_secs(12);

/// Which of reading and writing would not wait, after at most `limit`.
pub(crate) fn ready(s: BorrowedFd, write: bool, limit: Duration) -> io::Result<(bool, bool)> {
    let events = libc::POLLIN | if write { libc::POLLOUT } else { 0 };
    let mut p = libc::pollfd { fd: s.as_raw_fd(), events, revents: 0 };
    // SAFETY: one entry, which is ours.
    if unsafe { libc::poll(&raw mut p, 1, limit.as_millis() as libc::c_int) } < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok((false, false)) } else { Err(e) };
    }
    // Reading tells what is wrong with the connection.
    Ok((p.revents & !libc::POLLOUT != 0, p.revents & libc::POLLOUT != 0))
}

pub(crate) fn later(r: io::Result<usize>) -> io::Result<Option<usize>> {
    match r {
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(None),
        r => r.map(Some),
    }
}

/// Keeps both clipboards the same until the connection ends, or until `gate`
/// returns `None`. `line` must not block. `hello` gets the other side's version.
pub fn run<B: Board>(
    mut line: impl Read + Write + AsFd,
    side: &mut Side<B>,
    gate: &dyn Fn() -> Option<Gate>,
    hello: &mut dyn FnMut(u32),
) -> io::Result<()> {
    side.connected();
    let mut inbox = Vec::new();
    // Both may send much at the same time, so neither may wait for the other.
    let (mut outbox, mut sent) = (Message::Hello(VERSION).encode(), 0);
    let mut part = vec![0; 1 << 16];
    let mut known = false;
    let (mut heard, mut pinged, mut looked) = (Instant::now(), Instant::now(), Instant::now());
    loop {
        if sent == outbox.len() {
            (outbox, sent) = (Vec::new(), 0);
        }
        let (read, write) = ready(line.as_fd(), !outbox.is_empty(), TICK)?;
        let Some(gate) = gate() else { return Ok(()) };
        if read && let Some(n) = later(line.read(&mut part))? {
            if n == 0 {
                return Ok(());
            }
            heard = Instant::now();
            inbox.extend(&part[..n]);
            while let Some(m) = Message::take(&mut inbox)? {
                match m {
                    Message::Hello(v) => {
                        if !std::mem::replace(&mut known, true) {
                            hello(v);
                        }
                    }
                    _ if !known => return Err(crate::broken()),
                    Message::Clip(c) => {
                        if let Some(c) = c {
                            side.incoming(c, gate);
                        }
                        outbox.extend(Message::Got.encode());
                    }
                    Message::Got => side.answered(),
                    Message::Ping => {}
                }
            }
        }
        // Someone who sends without end and never reads.
        if outbox.len() - sent > 2 * MOST {
            return Err(crate::broken());
        }
        if write && let Some(n) = later(line.write(&outbox[sent..]))? {
            sent += n;
        }
        if heard.elapsed() > SILENCE {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "The other side no longer answers."));
        }
        if sent < outbox.len() {
            continue;
        }
        later(line.flush().map(|()| 0))?;
        if known && looked.elapsed() >= TICK {
            if let Some(c) = side.outgoing(gate) {
                (outbox, sent) = (Message::Clip(Some(c)).encode(), 0);
            }
            // Asking can take long: macOS may want the user's permission.
            looked = Instant::now();
        }
        if outbox.is_empty() && pinged.elapsed() > PING {
            pinged = Instant::now();
            outbox = Message::Ping.encode();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Fake, text};
    use crate::{Clip, Kind, Role};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;

    fn pair() -> (UnixStream, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] {
            s.set_nonblocking(true).unwrap();
            // As little as macOS gives them, so that a large copy goes in many parts.
            for what in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                let size: libc::c_int = 8192;
                // SAFETY: the option is a number, which lives until the call is over.
                let r = unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, what, (&raw const size).cast(), 4) };
                assert_eq!(r, 0);
            }
        }
        (a, b)
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Runs one end in a thread, which does to its clipboard what it is told.
    struct End {
        copy: mpsc::Sender<Option<Clip>>,
        got: mpsc::Receiver<Clip>,
        done: std::thread::JoinHandle<io::Result<()>>,
    }
    fn end(line: UnixStream, role: Role) -> End {
        let ((copy, orders), (tell, got)) = (mpsc::channel(), mpsc::channel());
        let done = std::thread::spawn(move || {
            let board = Fake::default();
            let mut side = Side::new(board.clone(), role);
            let last = std::cell::Cell::new(0);
            run(
                line,
                &mut side,
                &|| {
                    // Called at every look, so it can act for the user here. That is
                    // thousands of times for a large copy, so it only compares numbers.
                    if last.replace(board.count()) != board.count() {
                        let _ = tell.send(board.now().unwrap());
                    }
                    if let Ok(c) = orders.try_recv() {
                        board.copy(c);
                        last.set(board.count());
                    }
                    Some(Gate::OPEN)
                },
                &mut |v| assert_eq!(v, VERSION),
            )
        });
        End { copy, got, done }
    }

    #[test]
    fn two_clipboards_stay_the_same() {
        let (a, b) = pair();
        let stop = a.try_clone().unwrap();
        let (mac, guest) = (end(a, Role::Mac), end(b, Role::Guest));
        let wait = Duration::from_secs(20);
        for (from, to, what) in [(&mac, &guest, "one"), (&guest, &mac, "two"), (&guest, &mac, "three"), (&mac, &guest, "four")] {
            from.copy.send(text(what)).unwrap();
            assert_eq!(to.got.recv_timeout(wait).unwrap(), text(what).unwrap());
        }
        // Both at once, and more than any buffer on the way holds. Whether they
        // cross is up to the clock, but both end up with the same.
        let big = |b: u8| Clip::new(vec![(Kind::Text, vec![b; MOST / 2])]).unwrap();
        mac.copy.send(Some(big(b'm'))).unwrap();
        guest.copy.send(Some(big(b'g'))).unwrap();
        // Until nothing has come for a while. If they had changed places, they
        // would never have the same.
        let (mut on_mac, mut on_guest) = (big(b'm'), big(b'g'));
        let (start, mut news) = (Instant::now(), Instant::now());
        while on_mac != on_guest || news.elapsed() < Duration::from_secs(2) {
            assert!(start.elapsed() < wait, "they changed places");
            for (e, last) in [(&mac, &mut on_mac), (&guest, &mut on_guest)] {
                if let Some(c) = e.got.try_iter().last() {
                    (*last, news) = (c, Instant::now());
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.shutdown(std::net::Shutdown::Both).unwrap();
        for e in [mac, guest] {
            assert!(e.got.try_recv().is_err(), "something came back");
            e.done.join().unwrap().unwrap();
        }
    }

    #[test]
    fn a_stranger_and_a_dead_connection_end_the_talk() {
        for (first, wanted) in [(&b"BxCl\x03\0\0\0\0"[..], io::ErrorKind::InvalidData), (b"SSH-2.0-x\r\n", io::ErrorKind::InvalidData)] {
            let (a, mut b) = pair();
            let e = end(a, Role::Mac);
            b.write_all(first).unwrap();
            until("the end", || e.done.is_finished());
            assert_eq!(e.done.join().unwrap().unwrap_err().kind(), wanted);
        }
    }
}

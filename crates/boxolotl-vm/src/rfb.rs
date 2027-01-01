//! Shows the screen of a QEMU machine, and asks for another size of it.
//!
//! QEMU offers its screens to VNC viewers only. The messages are those of
//! RFC 6143, and of the extensions that viewers and servers agreed on later.
//! QEMU's side of them is in its `ui/vnc.c`.

use boxolotl_core::{Error, Result};
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};

/// The numbers of the encodings. Packing the picture would only cost time here,
/// where it never leaves this Mac.
const RAW: i32 = 0;
const OLD_SIZE: i32 = -223;
const DESKTOP_SIZE: i32 = -308;
/// QEMU takes the numbers of keys, so that the guest's layout counts.
const KEY_NUMBERS: i32 = -258;
const POINTER: i32 = -314;

/// Larger pictures are a mistake.
const MOST_PIXELS: usize = 1 << 26;

/// What went wrong between the two.
enum Trouble {
    Link(io::Error),
    /// The server said something unexpected.
    Odd(&'static str),
    /// It cannot change the size.
    Refused,
}
impl Trouble {
    fn why(self) -> String {
        match self {
            Self::Link(e) => format!("QEMU did not answer ({e})."),
            Self::Odd(what) => format!("QEMU answered with {what}."),
            Self::Refused => "This screen has a fixed size.".into(),
        }
    }
}
impl From<io::Error> for Trouble {
    fn from(e: io::Error) -> Self {
        Self::Link(e)
    }
}

/// Speaks to a server that asks for no password. The guest gets the new size as
/// if somebody had changed the monitor. Whether it follows is up to its driver.
pub fn resize(link: impl Read + Write, width: u16, height: u16) -> Result<()> {
    talk(link, width, height).map_err(|t| Error::new("screen", format!("The screen size did not change. {}", t.why())))
}

fn take<const N: usize>(link: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    link.read_exact(&mut b)?;
    Ok(b)
}

fn skip(link: &mut impl Read, n: u64) -> io::Result<()> {
    if io::copy(&mut link.take(n), &mut io::sink())? == n { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
}

/// Becomes a viewer of the screen, and returns its size.
fn greet(link: &mut (impl Read + Write)) -> std::result::Result<[u16; 2], Trouble> {
    if !take::<12>(link)?.starts_with(b"RFB ") {
        return Err(Trouble::Odd("another protocol"));
    }
    link.write_all(b"RFB 003.008\n")?;
    let [kinds] = take(link)?;
    let mut offers = vec![0; kinds.into()];
    link.read_exact(&mut offers)?;
    if !offers.contains(&1) {
        return Err(Trouble::Odd("a question for a password"));
    }
    link.write_all(&[1])?;
    if take::<4>(link)? != [0; 4] {
        return Err(Trouble::Odd("a refusal"));
    }
    // 1: others may keep watching. With 0, the open window would lose its link.
    link.write_all(&[1])?;
    let [a, b, c, d] = take(link)?;
    // Colours, then the name.
    skip(link, 16)?;
    let name = u32::from_be_bytes(take(link)?);
    skip(link, name.into())?;
    Ok([[a, b], [c, d]].map(u16::from_be_bytes))
}

fn encodings(all: &[i32]) -> Vec<u8> {
    let mut m = vec![2, 0, 0, all.len() as u8];
    m.extend(all.iter().flat_map(|e| e.to_be_bytes()));
    m
}

/// A size, or whose wish it was and what became of it: see `talk`.
fn skip_monitors(link: &mut impl Read) -> io::Result<()> {
    let [monitors, ..] = take::<4>(link)?;
    skip(link, u64::from(monitors) * 16)
}

fn talk(mut link: impl Read + Write, width: u16, height: u16) -> std::result::Result<(), Trouble> {
    greet(&mut link)?;
    let mut m = encodings(&[DESKTOP_SIZE]);
    Say::Size { width, height }.write(&mut m);
    link.write_all(&m)?;

    loop {
        match take::<1>(&mut link)? {
            [0] => {
                let [_, a, b] = take(&mut link)?;
                for _ in 0..u16::from_be_bytes([a, b]) {
                    let r: [u8; 12] = take(&mut link)?;
                    if i32::from_be_bytes([r[8], r[9], r[10], r[11]]) != DESKTOP_SIZE {
                        return Err(Trouble::Odd("a picture nobody asked for"));
                    }
                    skip_monitors(&mut link)?;
                    // The first number tells whose wish this was, the second what
                    // became of it. 4: passed on to the guest.
                    match (u16::from_be_bytes([r[0], r[1]]), u16::from_be_bytes([r[2], r[3]])) {
                        (1, 0 | 4) => return Ok(()),
                        (1, _) => return Err(Trouble::Refused),
                        _ => {}
                    }
                }
            }
            // A bell.
            [2] => {}
            // Something was copied in the guest.
            [3] => skip_text(&mut link)?,
            _ => return Err(Trouble::Odd("an unknown message")),
        }
    }
}

fn skip_text(link: &mut impl Read) -> io::Result<()> {
    skip(link, 3)?;
    let n = i32::from_be_bytes(take(link)?);
    skip(link, n.unsigned_abs().into())
}

// ---- Watching the screen -------------------------------------------------------

/// Makes room for whole pictures, or a lot of a disk. macOS only gives such
/// connections 8 KB, and QEMU, which has other things to do, would have to come
/// back for each of them.
pub fn make_room<const N: usize>(ends: [&UnixStream; N]) {
    use std::os::fd::AsRawFd;
    let size: libc::c_int = 4 << 20;
    for end in ends {
        for option in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
            // SAFETY: `size` is a c_int, which is what both options expect.
            // Without them it is only slower.
            unsafe {
                libc::setsockopt(
                    end.as_raw_fd(),
                    libc::SOL_SOCKET,
                    option,
                    (&raw const size).cast(),
                    size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
    }
}

/// A picture with four bytes for each pixel: blue, green, red, and one that only
/// counts in pointers. Whoever shows it shares the memory, and the next change
/// goes to a copy.
#[derive(Clone)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub bytes: Arc<Vec<u8>>,
}

impl Picture {
    fn black(width: u16, height: u16) -> std::result::Result<Self, Trouble> {
        let (width, height) = (usize::from(width), usize::from(height));
        if width * height > MOST_PIXELS {
            return Err(Trouble::Odd("a screen that is too large"));
        }
        Ok(Self { width, height, bytes: Arc::new(vec![0; width * height * 4]) })
    }

    /// Takes a part of the picture. What does not fit was meant for a size that
    /// just changed, and is dropped.
    fn read(&mut self, link: &mut impl Read, [x, y, w, h]: [u16; 4]) -> io::Result<()> {
        let [x, y, w, h] = [x, y, w, h].map(usize::from);
        let row = self.width * 4;
        let all = Arc::make_mut(&mut self.bytes);
        if x == 0 && w == self.width && y + h <= self.height {
            return match all.get_mut(y * row..(y + h) * row) {
                Some(part) => link.read_exact(part),
                None => Ok(()),
            };
        }
        let fits = self.width.saturating_sub(x).min(w) * 4;
        for line in y..y + h {
            let at = line * row + x * 4;
            let mut left = w * 4;
            if line < self.height
                && let Some(part) = all.get_mut(at..at + fits)
            {
                link.read_exact(part)?;
                left -= fits;
            }
            skip(link, left as u64)?;
        }
        Ok(())
    }
}

/// How the guest wants the mouse pointer to look.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Pointer {
    pub picture: Picture,
    /// The point that clicks.
    pub hot: [u16; 2],
    /// The colours were not yet made darker where the pointer is transparent.
    /// The protocol has no word on it, and guests differ.
    pub straight: bool,
}

impl Pointer {
    fn read(link: &mut impl Read, [x, y, w, h]: [u16; 4]) -> std::result::Result<Self, Trouble> {
        if w > 1024 || h > 1024 {
            return Err(Trouble::Odd("a pointer that is too large"));
        }
        if i32::from_be_bytes(take(link)?) != RAW {
            return Err(Trouble::Odd("a pointer nobody can read"));
        }
        let mut picture = Picture::black(w, h)?;
        picture.read(link, [0, 0, w, h])?;
        let straight = picture.bytes.as_chunks::<4>().0.iter().any(|[b, g, r, a]| b.max(g).max(r) > a);
        Ok(Self { picture, hot: [x, y], straight })
    }
}

/// What a viewer tells QEMU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum Say {
    /// `code` is what a PC's keyboard sends. QEMU only looks at `sym` to keep
    /// Caps Lock and Num Lock as they are on this side.
    Key { code: u8, sym: u32, down: bool },
    /// Where the pointer is, and one bit for each button.
    Pointer { x: u16, y: u16, buttons: u8 },
    /// Asks the guest for another size of its screen.
    Size { width: u16, height: u16 },
    /// Asks for what changes from now on.
    More { width: u16, height: u16 },
}

impl Say {
    fn write(self, m: &mut Vec<u8>) {
        match self {
            Self::Key { code, sym, down } => {
                m.extend([255, 0, 0, down.into()]);
                m.extend(sym.to_be_bytes());
                m.extend(u32::from(code).to_be_bytes());
            }
            Self::Pointer { x, y, buttons } => {
                m.extend([5, buttons]);
                m.extend([x, y].map(u16::to_be_bytes).concat());
            }
            Self::Size { width, height } => {
                let size = [width, height].map(u16::to_be_bytes).concat();
                m.extend([251, 0]);
                m.extend(&size);
                // One monitor that fills the whole screen.
                m.extend([1, 0]);
                m.extend([0; 8]);
                m.extend(&size);
                m.extend([0; 4]);
            }
            Self::More { width, height } => {
                m.extend([3, 1, 0, 0, 0, 0]);
                m.extend([width, height].map(u16::to_be_bytes).concat());
            }
        }
    }

    /// Only the last of many positions counts, as long as no button changes.
    fn is_outdated_by(self, next: Self) -> bool {
        matches!((self, next), (Self::Pointer { buttons: a, .. }, Self::Pointer { buttons: b, .. }) if a == b)
    }
}

/// What came from QEMU since somebody last asked.
#[derive(Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct News {
    pub picture: Option<Picture>,
    pub pointer: Option<Pointer>,
    /// Why the connection is over.
    pub ended: Option<String>,
    told: bool,
}

struct Shared {
    news: Mutex<News>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn news(&self) -> MutexGuard<'_, News> {
        self.news.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Wakes the other side once, however much comes before it looks.
    fn tell(&self, change: impl FnOnce(&mut News)) {
        let known = {
            let mut n = self.news();
            change(&mut n);
            std::mem::replace(&mut n.told, true)
        };
        if !known {
            (self.wake)();
        }
    }
}

/// An open connection to a machine's screen. It ends when this is dropped, and
/// QEMU then lets go of all keys.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Viewer {
    link: UnixStream,
    say: Sender<Say>,
    shared: Arc<Shared>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Viewer {
    /// `wake` is called on another thread as soon as there is news.
    pub fn new(link: UnixStream, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let shared = Arc::new(Shared { news: Mutex::default(), wake: Box::new(wake) });
        let (say, rest) = channel();
        let (theirs, more, to) = (link.try_clone()?, say.clone(), shared.clone());
        std::thread::Builder::new().name("screen".into()).spawn(move || {
            let why = match watch(&theirs, &more, rest, &to) {
                Ok(never) => match never {},
                Err(t) => t.why(),
            };
            let _ = theirs.shutdown(Shutdown::Both);
            to.tell(|n| n.ended = Some(why));
        })?;
        Ok(Self { link, say, shared })
    }

    pub fn news(&self) -> News {
        std::mem::take(&mut *self.shared.news())
    }

    /// Never waits: QEMU can be busy, and the window must stay usable.
    pub fn say(&self, what: Say) {
        let _ = self.say.send(what);
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.link.shutdown(Shutdown::Both);
    }
}

enum Never {}

fn watch(link: &UnixStream, say: &Sender<Say>, rest: Receiver<Say>, to: &Shared) -> std::result::Result<Never, Trouble> {
    let mut both = link;
    let [width, height] = greet(&mut both)?;
    let mut screen = Picture::black(width, height)?;
    // The colours in the order in which this Mac draws them.
    let mut m = vec![0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];
    m.extend(encodings(&[RAW, DESKTOP_SIZE, OLD_SIZE, KEY_NUMBERS, POINTER]));
    // Everything once, whether it changed or not.
    m.extend([3, 0, 0, 0, 0, 0]);
    m.extend([width, height].map(u16::to_be_bytes).concat());
    both.write_all(&m)?;
    let writer = link.try_clone()?;
    std::thread::Builder::new().name("screen-input".into()).spawn(move || send(&writer, &rest))?;

    let mut link = BufReader::with_capacity(1 << 17, link);
    loop {
        match take::<1>(&mut link)? {
            [0] => {
                let [_, a, b] = take(&mut link)?;
                let (mut drawn, mut pointer) = (false, None);
                for _ in 0..u16::from_be_bytes([a, b]) {
                    let r: [u8; 12] = take(&mut link)?;
                    let part = [[r[0], r[1]], [r[2], r[3]], [r[4], r[5]], [r[6], r[7]]].map(u16::from_be_bytes);
                    let kind = i32::from_be_bytes([r[8], r[9], r[10], r[11]]);
                    match kind {
                        RAW => {
                            screen.read(&mut link, part)?;
                            drawn = true;
                        }
                        OLD_SIZE | DESKTOP_SIZE => {
                            if kind == DESKTOP_SIZE {
                                skip_monitors(&mut link)?;
                            }
                            let [_, _, w, h] = part;
                            // The whole picture follows by itself, so nobody has
                            // to see a black one.
                            if (screen.width, screen.height) != (w.into(), h.into()) {
                                screen = Picture::black(w, h)?;
                            }
                        }
                        KEY_NUMBERS => {}
                        POINTER => pointer = Some(Pointer::read(&mut link, part)?),
                        _ => return Err(Trouble::Odd("a picture nobody asked for")),
                    }
                }
                if drawn || pointer.is_some() {
                    to.tell(|n| {
                        if drawn {
                            n.picture = Some(screen.clone());
                        }
                        if pointer.is_some() {
                            n.pointer = pointer;
                        }
                    });
                }
                let _ = say.send(Say::More { width: screen.width as u16, height: screen.height as u16 });
            }
            // A bell.
            [2] => {}
            [3] => skip_text(&mut link)?,
            _ => return Err(Trouble::Odd("an unknown message")),
        }
    }
}

/// Sends what the viewer has to say, as much at once as there is.
fn send(mut link: &UnixStream, rest: &Receiver<Say>) {
    let mut m = Vec::new();
    while let Ok(mut now) = rest.recv() {
        while m.len() < 4096
            && let Ok(next) = rest.try_recv()
        {
            if !now.is_outdated_by(next) {
                now.write(&mut m);
            }
            now = next;
        }
        now.write(&mut m);
        if link.write_all(&m).is_err() {
            return;
        }
        m.clear();
    }
}

/// The other side, for tests: lets a viewer in, whose screen has this size.
#[cfg(test)]
fn let_in(link: &mut UnixStream, size: [u16; 2]) {
    link.write_all(b"RFB 003.008\n").unwrap();
    assert_eq!(&take::<12>(link).unwrap(), b"RFB 003.008\n");
    link.write_all(&[1, 1]).unwrap();
    assert_eq!(take(link).unwrap(), [1], "no password");
    link.write_all(&[0; 4]).unwrap();
    assert_eq!(take(link).unwrap(), [1], "shared");
    link.write_all(&size.map(u16::to_be_bytes).concat()).unwrap();
    link.write_all(&[0; 16]).unwrap();
    link.write_all(b"\0\0\0\x04QEMU").unwrap();
}

/// The other side, for tests. It returns the size it was asked for. Those who
/// want to see something get a picture of 16 x 4 pixels that are all red.
#[cfg(test)]
pub fn serve(mut link: UnixStream, result: u16) -> [u16; 2] {
    let link = &mut link;
    let_in(link, [16, 4]);
    let m: [u8; 8] = take(link).unwrap();
    let watches = m[0] == 0;
    if watches {
        // The rest of the colours, five encodings and the first request.
        take::<{ 12 + 24 + 10 }>(link).unwrap();
        link.write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 16, 0, 4, 0, 0, 0, 0]).unwrap();
        link.write_all(&[0, 0, 255, 0].repeat(64)).unwrap();
    } else {
        assert_eq!(m, [2, 0, 0, 1, 0xff, 0xff, 0xfe, 0xcc]);
    }
    let mut kind: [u8; 1] = take(link).unwrap();
    // Those who watch ask for more, before or after the size.
    while watches && kind == [3] {
        take::<9>(link).unwrap();
        kind = take(link).unwrap();
    }
    let mut m = [251; 24];
    m[1..].copy_from_slice(&take::<23>(link).unwrap());
    assert_eq!((kind, m[6]), ([251], 1));
    assert_eq!(m[2..6], m[16..20], "the monitor fills the screen");
    // Things that can come in between: a bell, copied text, another size.
    link.write_all(&[2, 3, 0, 0, 0, 0, 0, 0, 2, b'h', b'i']).unwrap();
    for (whose, result) in [(0, 0), (1, result)] {
        let mut answer = vec![0, 0, 0, 1];
        answer.extend([whose, result, 1280, 800].map(u16::to_be_bytes).concat());
        answer.extend(DESKTOP_SIZE.to_be_bytes());
        answer.extend([1, 0, 0, 0]);
        answer.extend([0; 16]);
        link.write_all(&answer).unwrap();
    }
    [[m[2], m[3]], [m[4], m[5]]].map(u16::from_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn ask(server: impl FnOnce(UnixStream) + Send + 'static) -> Result<()> {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let t = std::thread::spawn(|| server(theirs));
        let r = resize(&ours, 1600, 1000);
        // The server may still wait for more.
        drop(ours);
        t.join().unwrap();
        r
    }

    #[test]
    fn the_size_arrives() {
        ask(|s| assert_eq!(serve(s, 4), [1600, 1000])).unwrap();
        let e = ask(|s| assert_eq!(serve(s, 3), [1600, 1000])).unwrap_err();
        assert!(e.message.contains("fixed size"), "{}", e.message);
    }

    #[test]
    fn a_server_that_hangs_up_or_talks_nonsense_is_an_error() {
        assert!(ask(drop).unwrap_err().message.contains("did not answer"));
        for (said, about) in [(&b"HTTP/1.1 400"[..], "protocol"), (b"RFB 003.008\n\x01\x02", "password")] {
            let e = ask(move |mut s| {
                s.write_all(said).unwrap();
                let _ = s.read(&mut [0; 12]);
            });
            let e = e.unwrap_err();
            assert!(e.message.contains(about), "{}", e.message);
        }
    }

    /// What a viewer says before anything else.
    fn hear_wishes(link: &mut UnixStream, size: [u16; 2]) {
        assert_eq!(take(link).unwrap(), [0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
        let [kind, _, a, b] = take(link).unwrap();
        assert_eq!((kind, u16::from_be_bytes([a, b])), (2, 5));
        let all: [u8; 20] = take(link).unwrap();
        let all: Vec<_> = all.chunks(4).map(|c| i32::from_be_bytes(c.try_into().unwrap())).collect();
        assert_eq!(all, [0, -308, -223, -258, -314]);
        assert_eq!(take::<6>(link).unwrap(), [3, 0, 0, 0, 0, 0], "everything once");
        assert_eq!(take::<4>(link).unwrap().to_vec(), size.map(u16::to_be_bytes).concat());
    }

    fn part(at: [u16; 4], kind: i32, data: &[u8]) -> Vec<u8> {
        let mut m = at.map(u16::to_be_bytes).concat();
        m.extend(kind.to_be_bytes());
        m.extend(data);
        m
    }
    fn update(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut m = vec![0, 0, 0, parts.len() as u8];
        m.extend(parts.concat());
        m
    }
    /// Says that a screen has this size, for the reason that QEMU gives.
    fn sized(why: [u16; 2], size: [u16; 2]) -> Vec<u8> {
        part([why[0], why[1], size[0], size[1]], DESKTOP_SIZE, &[&[1u8, 0, 0, 0][..], &[0; 16]].concat())
    }

    struct Watched {
        viewer: Viewer,
        woken: Receiver<()>,
        seen: News,
    }
    impl Watched {
        fn new(link: UnixStream) -> Self {
            let (tx, woken) = channel();
            let viewer = Viewer::new(link, move || tx.send(()).unwrap_or(())).unwrap();
            Self { viewer, woken, seen: News::default() }
        }
        fn until(&mut self, done: impl Fn(&News) -> bool) -> &News {
            while !done(&self.seen) {
                self.woken.recv_timeout(Duration::from_secs(5)).expect("nothing more came");
                let n = self.viewer.news();
                self.seen.picture = n.picture.or(self.seen.picture.take());
                self.seen.pointer = n.pointer.or(self.seen.pointer.take());
                self.seen.ended = n.ended.or(self.seen.ended.take());
            }
            &self.seen
        }
    }

    const RED: [u8; 4] = [0, 0, 255, 0];
    const BLUE: [u8; 4] = [255, 0, 0, 0];

    #[test]
    fn the_picture_arrives_in_parts_and_changes_its_size() {
        let (ours, mut link) = UnixStream::pair().unwrap();
        let mut v = Watched::new(ours);
        // QEMU says a rounded width first.
        let_in(&mut link, [16, 4]);
        hear_wishes(&mut link, [16, 4]);
        let more = |link: &mut UnixStream, size: [u8; 2]| {
            assert_eq!(take(link).unwrap(), [3, 1, 0, 0, 0, 0, 0, size[0], 0, size[1]]);
        };
        link.write_all(&update(&[sized([0, 0], [10, 4]), part([0, 0, 10, 4], KEY_NUMBERS, &[])])).unwrap();
        more(&mut link, [10, 4]);
        assert!(v.viewer.news().picture.is_none(), "nobody sees the black picture");
        // One part over the whole width, one inside, and one that reaches out.
        link.write_all(&[2, 3, 0, 0, 0, 0, 0, 0, 2, b'h', b'i']).unwrap();
        link.write_all(&update(&[
            part([0, 0, 10, 4], RAW, &RED.repeat(40)),
            part([2, 1, 3, 2], RAW, &BLUE.repeat(6)),
            part([8, 3, 4, 3], RAW, &BLUE.repeat(12)),
        ]))
        .unwrap();
        more(&mut link, [10, 4]);
        let p = v.until(|n| n.picture.is_some()).picture.clone().unwrap();
        let at = |p: &Picture, x: usize, y: usize| p.bytes[(y * p.width + x) * 4..][..4].to_vec();
        assert_eq!((p.width, p.height, p.bytes.len()), (10, 4, 160));
        for (x, y, c) in [(0, 0, RED), (1, 1, RED), (2, 1, BLUE), (4, 2, BLUE), (5, 2, RED), (7, 3, RED), (8, 3, BLUE), (9, 3, BLUE)] {
            assert_eq!(at(&p, x, y), c, "{x} {y}");
        }
        // Another size, the same one again, and a refused wish.
        v.seen.picture = None;
        link.write_all(&update(&[sized([0, 0], [6, 2])])).unwrap();
        more(&mut link, [6, 2]);
        link.write_all(&update(&[sized([0, 0], [6, 2]), sized([1, 3], [6, 2])])).unwrap();
        more(&mut link, [6, 2]);
        link.write_all(&update(&[part([0, 0, 6, 2], RAW, &BLUE.repeat(12))])).unwrap();
        let q = v.until(|n| n.picture.is_some()).picture.clone().unwrap();
        assert_eq!((q.width, q.height), (6, 2));
        assert_eq!(at(&q, 5, 1), BLUE);
        assert_eq!(at(&p, 5, 2), RED, "the shown picture stays as it was");
        // The machine goes away.
        drop(link);
        assert!(v.until(|n| n.ended.is_some()).ended.as_ref().unwrap().contains("did not answer"));
    }

    #[test]
    fn the_guest_chooses_the_pointer() {
        let (ours, mut link) = UnixStream::pair().unwrap();
        let mut v = Watched::new(ours);
        let_in(&mut link, [16, 4]);
        hear_wishes(&mut link, [16, 4]);
        for (pixel, straight) in [([255, 255, 255, 128], true), ([100, 100, 100, 128], false), ([0; 4], false)] {
            v.seen.pointer = None;
            let data = [&RAW.to_be_bytes()[..], &pixel.repeat(6)].concat();
            link.write_all(&update(&[part([1, 2, 3, 2], POINTER, &data)])).unwrap();
            let p = v.until(|n| n.pointer.is_some()).pointer.as_ref().unwrap();
            assert_eq!((p.hot, p.straight, p.picture.width, p.picture.height), ([1, 2], straight, 3, 2));
            assert_eq!(p.picture.bytes[20..], pixel);
        }
        assert!(v.seen.picture.is_none());
    }

    #[test]
    fn keys_and_the_mouse_reach_the_machine_in_order() {
        let (ours, mut link) = UnixStream::pair().unwrap();
        let v = Watched::new(ours);
        // Said before the machine listens, so that it all goes at once.
        for x in 0..50 {
            v.viewer.say(Say::Pointer { x, y: 7, buttons: 0 });
        }
        v.viewer.say(Say::Pointer { x: 300, y: 7, buttons: 1 });
        v.viewer.say(Say::Key { code: 0xdb, sym: 0, down: true });
        v.viewer.say(Say::Pointer { x: 301, y: 7, buttons: 1 });
        v.viewer.say(Say::Pointer { x: 301, y: 7, buttons: 0 });
        v.viewer.say(Say::Size { width: 1600, height: 1000 });
        let_in(&mut link, [16, 4]);
        hear_wishes(&mut link, [16, 4]);
        assert_eq!(take(&mut link).unwrap(), [5, 0, 0, 49, 0, 7], "only the last of the moves");
        assert_eq!(take(&mut link).unwrap(), [5, 1, 1, 44, 0, 7]);
        assert_eq!(take(&mut link).unwrap(), [255, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0xdb]);
        assert_eq!(take(&mut link).unwrap(), [5, 1, 1, 45, 0, 7]);
        assert_eq!(take(&mut link).unwrap(), [5, 0, 1, 45, 0, 7]);
        let size: [u8; 24] = take(&mut link).unwrap();
        assert_eq!(size[..10], [251, 0, 6, 64, 3, 232, 1, 0, 0, 0]);
        assert_eq!(size[16..20], [6, 64, 3, 232]);
        // Closing the window hangs up.
        drop(v);
        assert_eq!(link.read(&mut [0; 8]).unwrap(), 0);
    }

    #[test]
    fn nonsense_ends_the_connection_and_nothing_else() {
        let pointer = |size: u16, kind: i32| update(&[part([0, 0, size, size], POINTER, &kind.to_be_bytes())]);
        let cases = [
            (vec![9], "unknown message"),
            (update(&[part([0, 0, 8, 8], 16, &[])]), "nobody asked for"),
            (update(&[sized([0, 0], [65535, 65535])]), "too large"),
            (pointer(2000, 0), "too large"),
            (pointer(2, 5), "nobody can read"),
        ];
        for (said, about) in cases {
            let (ours, mut link) = UnixStream::pair().unwrap();
            let mut v = Watched::new(ours);
            let_in(&mut link, [16, 4]);
            hear_wishes(&mut link, [16, 4]);
            link.write_all(&said).unwrap();
            let why = v.until(|n| n.ended.is_some()).ended.clone().unwrap();
            assert!(why.contains(about), "{why}");
            v.viewer.say(Say::Pointer { x: 0, y: 0, buttons: 0 });
        }
    }

    /// Large and constantly moving pictures, as fast as they go.
    #[test]
    fn a_film_in_full_size_is_no_trouble() {
        let (ours, mut link) = UnixStream::pair().unwrap();
        let mut v = Watched::new(ours);
        let server = std::thread::spawn(move || {
            let_in(&mut link, [2560, 1600]);
            hear_wishes(&mut link, [2560, 1600]);
            for n in 0..30u8 {
                link.write_all(&update(&[part([0, 0, 2560, 1600], RAW, &[n; 4].repeat(2560 * 1600))])).unwrap();
                take::<10>(&mut link).unwrap();
            }
            link
        });
        let begin = Instant::now();
        v.until(|n| n.picture.as_ref().is_some_and(|p| p.bytes.last() == Some(&29)));
        eprintln!("30 pictures of 16 MB took {:?}", begin.elapsed());
        drop(server.join().unwrap());
    }
}

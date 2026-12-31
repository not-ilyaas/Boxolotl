//! One clipboard for a Mac and a virtual machine.
//!
//! Apple shares the clipboard with Linux guests only. For macOS guests, a small
//! helper runs in the guest and talks to the machine's process through a socket
//! between the two, which no network sees. Both ends run the code in here. The
//! helper for Windows says the same through a [`serial`] port. It is part of
//! `boxolotl_core::windows`.
//!
//! The Mac gives and takes only while the machine's window is in use: see
//! [`Gate`]. Nothing the guest sends is trusted.

use std::io;

#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(unix)]
pub mod serial;
#[cfg(unix)]
mod talk;
#[cfg(unix)]
pub use talk::run;

/// The files on the disc for the virtual Mac, next to the helper itself.
pub const SCRIPTS: [(&str, &str); 2] = [
    ("Install Clipboard.command", include_str!("../disc/install.sh")),
    ("Remove Clipboard.command", include_str!("../disc/remove.sh")),
];
/// The helper's name, on the disc and in the app.
pub const HELPER: &str = "boxolotl-clipboard";

/// The helper calls the Mac at this port.
pub const PORT: u32 = 45_253;
/// Of the helper. With a higher one, Boxolotl offers the installation again.
pub const VERSION: u32 = 1;
/// The most that goes over at once.
pub const MOST: usize = 32 << 20;

const START: [u8; 4] = *b"BxCl";
const HEAD: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Text = 1,
    Html = 2,
    Rtf = 3,
    Png = 4,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Text, Self::Html, Self::Rtf, Self::Png];

    /// Apple's name for it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn apple(self) -> &'static str {
        match self {
            Self::Text => "public.utf8-plain-text",
            Self::Html => "public.html",
            Self::Rtf => "public.rtf",
            Self::Png => "public.png",
        }
    }

    fn fits(self, data: &[u8]) -> bool {
        match self {
            Self::Text => std::str::from_utf8(data).is_ok(),
            Self::Png => data.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Rtf => data.starts_with(b"{\\rtf"),
            Self::Html => true,
        }
    }
}

/// Pictures that programs on a Mac copy, by Apple's names for them. A screenshot
/// in HDR is only there as HEIC.
const PICTURES: [&str; 8] = [
    "public.heic",
    "public.heif",
    "public.avif",
    "public.tiff",
    "public.jpeg",
    "org.webmproject.webp",
    "com.microsoft.bmp",
    "com.compuserve.gif",
];

/// What to take out of a Mac's clipboard.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Choice<'a> {
    kinds: Vec<Kind>,
    /// Instead of a PNG.
    picture: Option<&'a str>,
    /// Something in the Finder was copied.
    file: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn choose(types: &[String]) -> Choice<'_> {
    let there = |t: &str| types.iter().find(|x| *x == t).map(String::as_str);
    // A copied file is its name and its icon here. The name is of use.
    let file = there("public.file-url").is_some();
    let kinds: Vec<Kind> =
        Kind::ALL.into_iter().filter(|k| there(k.apple()).is_some() && (!file || *k == Kind::Text)).collect();
    let picture = if file || kinds.contains(&Kind::Png) { None } else { PICTURES.into_iter().find_map(there) };
    Choice { kinds, picture, file }
}

/// By its name, as the Finder does it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_picture(p: &std::path::Path) -> bool {
    const ENDINGS: [&str; 11] = ["png", "jpg", "jpeg", "heic", "heif", "avif", "tif", "tiff", "webp", "bmp", "gif"];
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| ENDINGS.contains(&e.to_lowercase().as_str()))
}

/// What was copied, in one or more forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip(Vec<(Kind, Vec<u8>)>);

impl Clip {
    /// Leaves out the largest forms until the rest is small enough.
    pub fn new(mut parts: Vec<(Kind, Vec<u8>)>) -> Option<Self> {
        parts.retain(|(k, d)| !d.is_empty() && k.fits(d));
        parts.sort_by_key(|p| p.0);
        parts.dedup_by_key(|p| p.0);
        while parts.iter().map(|p| p.1.len()).sum::<usize>() > MOST {
            let largest = (0..parts.len()).max_by_key(|i| parts[*i].1.len())?;
            parts.remove(largest);
        }
        (!parts.is_empty()).then_some(Self(parts))
    }

    pub fn parts(&self) -> impl Iterator<Item = (Kind, &[u8])> {
        self.0.iter().map(|(k, d)| (*k, d.as_slice()))
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.iter().map(|p| p.1.len() + 5).sum());
        for (k, d) in &self.0 {
            out.push(*k as u8);
            out.extend((d.len() as u32).to_be_bytes());
            out.extend(d);
        }
        out
    }

    /// `None` when nothing in it is of use here.
    fn decode(mut all: &[u8]) -> io::Result<Option<Self>> {
        let mut parts = Vec::new();
        while !all.is_empty() {
            let (head, rest) = all.split_at_checked(5).ok_or_else(broken)?;
            let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let (data, rest) = rest.split_at_checked(size).ok_or_else(broken)?;
            // A newer version may know more kinds.
            if let Some(k) = Kind::ALL.into_iter().find(|k| *k as u8 == head[0]) {
                parts.push((k, data.to_vec()));
            }
            all = rest;
        }
        Ok(Self::new(parts))
    }
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The other side sent something else than a clipboard.")
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
enum Message {
    /// The first message in both directions, with the sender's version.
    Hello(u32),
    Clip(Option<Clip>),
    /// The last clip has arrived.
    Got,
    /// Still there.
    Ping,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl Message {
    fn encode(&self) -> Vec<u8> {
        let (kind, body) = match self {
            Self::Hello(v) => (1, v.to_be_bytes().to_vec()),
            Self::Clip(c) => (2, c.as_ref().map(Clip::encode).unwrap_or_default()),
            Self::Got => (3, Vec::new()),
            Self::Ping => (4, Vec::new()),
        };
        let mut out = Vec::with_capacity(HEAD + body.len());
        out.extend(START);
        out.push(kind);
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
        out
    }

    /// Takes the first whole message out of what has arrived so far.
    fn take(inbox: &mut Vec<u8>) -> io::Result<Option<Self>> {
        loop {
            let Some((head, rest)) = inbox.split_at_checked(HEAD) else { return Ok(None) };
            let size = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
            if head[..4] != START || size > MOST + 5 * Kind::ALL.len() {
                return Err(broken());
            }
            let Some(body) = rest.get(..size) else { return Ok(None) };
            let message = match head[4] {
                1 => Some(Self::Hello(u32::from_be_bytes(body.try_into().map_err(|_| broken())?))),
                2 => Some(Self::Clip(Clip::decode(body)?)),
                3 => Some(Self::Got),
                4 => Some(Self::Ping),
                _ => None,
            };
            inbox.drain(..HEAD + size);
            if message.is_some() {
                return Ok(message);
            }
        }
    }
}

/// A clipboard of the system.
pub trait Board {
    /// Another number after every change, by whomever.
    fn count(&self) -> i64;
    /// `None` when there is nothing to share.
    fn read(&self) -> Option<Clip>;
    /// Returns the number after this change.
    fn write(&self, clip: &Clip) -> i64;
    /// The other side now has everything that it gets, up to this number.
    fn settled(&self, _count: i64) {}
}

/// What the clipboard may do at the moment.
#[derive(Debug, Clone, Copy)]
pub struct Gate {
    /// The other side may get what was copied here.
    pub give: bool,
    /// What the other side copied may go to the clipboard here.
    pub take: bool,
}

impl Gate {
    pub const OPEN: Self = Self { give: true, take: true };
}

/// Which end this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The real Mac. A guest that starts again gets its clipboard again.
    Mac,
    /// The virtual one. It keeps its own copy when both copied at once.
    Guest,
}

/// One end. It outlives connections, so that nothing is sent twice.
pub struct Side<B> {
    board: B,
    role: Role,
    /// The clipboard's number when both sides had the same.
    seen: Option<i64>,
    /// The clipboard's number after it got something from the other side.
    theirs: Option<i64>,
    /// Arrived while the gate was closed.
    waiting: Option<Clip>,
    /// Clips on their way.
    unanswered: u32,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl<B: Board> Side<B> {
    pub fn new(board: B, role: Role) -> Self {
        let seen = (role == Role::Guest).then(|| board.count());
        Self { board, role, seen, theirs: None, waiting: None, unanswered: 0 }
    }

    fn put(&mut self, clip: &Clip) {
        self.waiting = None;
        let count = self.board.write(clip);
        self.theirs = Some(count);
        self.seen = self.theirs;
        self.board.settled(count);
    }

    /// What the other side should get. The latest copy wins.
    fn outgoing(&mut self, gate: Gate) -> Option<Clip> {
        if !gate.give {
            return None;
        }
        let count = self.board.count();
        if self.seen != Some(count) {
            self.seen = Some(count);
            self.waiting = None;
            let Some(clip) = self.board.read() else {
                self.board.settled(count);
                return None;
            };
            self.unanswered += 1;
            return Some(clip);
        }
        if let Some(c) = self.waiting.take() {
            self.put(&c);
        }
        None
    }

    fn incoming(&mut self, clip: Clip, gate: Gate) {
        // It left before the other side saw what this one has just sent.
        if self.role == Role::Guest && self.unanswered > 0 {
            return;
        }
        if gate.take {
            self.put(&clip);
        } else {
            self.waiting = Some(clip);
        }
    }

    fn answered(&mut self) {
        self.unanswered = self.unanswered.saturating_sub(1);
        if let Some(count) = self.seen.filter(|_| self.unanswered == 0) {
            self.board.settled(count);
        }
    }

    /// Something may have been lost with the last connection, or the guest has
    /// started again and has an empty clipboard.
    fn connected(&mut self) {
        let lost = std::mem::take(&mut self.unanswered) > 0;
        if lost || (self.role == Role::Mac && self.seen != self.theirs) {
            self.seen = None;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// A clipboard in memory. It can be looked at from outside.
    #[derive(Clone, Default)]
    pub struct Fake(Rc<Memory>);
    #[derive(Default)]
    struct Memory {
        count: Cell<i64>,
        clip: RefCell<Option<Clip>>,
        reads: Cell<u32>,
        settled: Cell<i64>,
    }
    impl Fake {
        pub fn copy(&self, c: Option<Clip>) {
            self.0.count.set(self.0.count.get() + 1);
            *self.0.clip.borrow_mut() = c;
        }
        pub fn now(&self) -> Option<Clip> {
            self.0.clip.borrow().clone()
        }
        pub fn reads(&self) -> u32 {
            self.0.reads.get()
        }
    }
    impl Board for Fake {
        fn count(&self) -> i64 {
            self.0.count.get()
        }
        fn read(&self) -> Option<Clip> {
            self.0.reads.set(self.reads() + 1);
            self.now()
        }
        fn write(&self, c: &Clip) -> i64 {
            self.copy(Some(c.clone()));
            self.count()
        }
        fn settled(&self, count: i64) {
            self.0.settled.set(count);
        }
    }

    pub fn text(s: &str) -> Option<Clip> {
        Clip::new(vec![(Kind::Text, s.into())])
    }
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and the rest";
    const SHUT: Gate = Gate { give: false, take: false };

    #[test]
    fn messages_survive_any_way_of_being_cut() {
        let clip = Clip::new(vec![(Kind::Png, PNG.to_vec()), (Kind::Text, "żółw 🦎".into()), (Kind::Html, b"<b>x</b>".to_vec())]);
        let all = [Message::Hello(7), Message::Clip(clip), Message::Got, Message::Ping];
        let bytes: Vec<u8> = all.iter().flat_map(Message::encode).collect();
        for step in [1, 2, 7, bytes.len()] {
            let (mut inbox, mut out) = (Vec::new(), Vec::new());
            for part in bytes.chunks(step) {
                inbox.extend(part);
                while let Some(m) = Message::take(&mut inbox).unwrap() {
                    out.push(m);
                }
            }
            assert!(inbox.is_empty());
            assert_eq!(out, all);
        }
    }

    #[test]
    fn nonsense_from_the_guest_is_refused() {
        let take = |b: &[u8]| Message::take(&mut b.to_vec());
        assert!(take(b"GET / HTTP/1.1").is_err());
        // A size that nobody would send, before any of it has arrived.
        assert!(take(b"BxCl\x02\xff\xff\xff\xff").is_err());
        // A part that says it is longer than the message.
        assert!(take(b"BxCl\x02\0\0\0\x06\x01\0\0\0\x09a").is_err());
        assert!(take(b"BxCl\x01\0\0\0\x01a").is_err());
        // Things that are not what they say they are never reach a clipboard.
        let mut lie = b"BxCl\x02\0\0\0\x0c".to_vec();
        lie.extend(b"\x04\0\0\0\x01a\x01\0\0\0\x01\xff");
        assert_eq!(take(&lie).unwrap(), Some(Message::Clip(None)));
        // Kinds of a later version are left out.
        let mut new = b"BxCl\x63\0\0\0\x02hi".to_vec();
        new.extend(b"BxCl\x02\0\0\0\x0c\x63\0\0\0\x01a\x01\0\0\0\x01b");
        assert_eq!(take(&new).unwrap(), Some(Message::Clip(text("b"))));
    }

    /// Paste in the menu waits for it.
    #[test]
    fn it_is_known_when_the_machine_has_everything() {
        let board = Fake::default();
        let mut side = Side::new(board.clone(), Role::Mac);
        let settled = || board.0.settled.get();
        board.copy(text("one"));
        side.connected();
        assert!(side.outgoing(Gate::OPEN).is_some());
        board.copy(text("two"));
        assert!(side.outgoing(Gate::OPEN).is_some());
        side.answered();
        assert_eq!(settled(), 0, "the second is still on its way");
        side.answered();
        assert_eq!(settled(), 2);
        // Nothing in there that could go over.
        board.copy(None);
        assert!(side.outgoing(Gate::OPEN).is_none());
        assert_eq!(settled(), 3);
        // What comes from the machine is there already.
        side.incoming(text("three").unwrap(), Gate::OPEN);
        assert_eq!(settled(), 4);
        // A helper that starts again gets the last copy again.
        board.copy(text("four"));
        assert!(side.outgoing(Gate::OPEN).is_some());
        side.connected();
        assert_eq!(settled(), 4);
        assert!(side.outgoing(Gate::OPEN).is_some());
        side.answered();
        assert_eq!(settled(), 5);
    }

    #[test]
    fn a_mac_copies_pictures_in_many_ways() {
        let all = |t: &[&str]| t.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        // A screenshot in HDR, and a usual one.
        let hdr = all(&["public.heic"]);
        assert_eq!(choose(&hdr), Choice { kinds: vec![], picture: Some("public.heic"), file: false });
        let usual = all(&["public.png", "Apple PNG pasteboard type", "public.tiff"]);
        assert_eq!(choose(&usual), Choice { kinds: vec![Kind::Png], picture: None, file: false });
        // From a browser, with where it comes from.
        let web = all(&["public.html", "public.tiff"]);
        assert_eq!(choose(&web), Choice { kinds: vec![Kind::Html], picture: Some("public.tiff"), file: false });
        // In the Finder, the pictures are only the icon of the file.
        let finder = all(&["public.file-url", "public.utf8-plain-text", "com.apple.icns", "public.tiff", "public.png"]);
        assert_eq!(choose(&finder), Choice { kinds: vec![Kind::Text], picture: None, file: true });
        assert_eq!(choose(&all(&["public.file-url"])).kinds, vec![]);
        assert_eq!(choose(&[]), Choice { kinds: vec![], picture: None, file: false });
        assert!(is_picture("/a/Screenshot 2026-12-31 at 12.18.42.PNG".as_ref()));
        assert!(!is_picture("/a/notes.txt".as_ref()) && !is_picture("/a/png".as_ref()));
    }

    #[test]
    fn too_much_loses_its_largest_form() {
        let c = Clip::new(vec![(Kind::Html, vec![b'x'; MOST]), (Kind::Text, b"x".to_vec())]);
        assert_eq!(c, text("x"));
        assert_eq!(Clip::new(vec![(Kind::Html, vec![b'x'; MOST + 1])]), None);
        assert_eq!(Clip::new(vec![(Kind::Text, vec![])]), None);
    }

    #[test]
    fn the_latest_copy_wins_and_nothing_echoes() {
        let mac = Fake::default();
        mac.copy(text("before"));
        let mut side = Side::new(mac.clone(), Role::Mac);
        // Nobody uses the machine, so nobody even looks at the clipboard.
        assert_eq!(side.outgoing(SHUT), None);
        assert_eq!(mac.reads(), 0);
        assert_eq!(side.outgoing(Gate::OPEN), text("before"));
        assert_eq!(side.outgoing(Gate::OPEN), None);

        side.incoming(text("guest").unwrap(), Gate::OPEN);
        assert_eq!(mac.now(), text("guest"));
        assert_eq!(side.outgoing(Gate::OPEN), None, "it must not go back");

        // Copied in the guest in the background: waits for the window.
        side.incoming(text("late").unwrap(), SHUT);
        assert_eq!(mac.now(), text("guest"));
        assert_eq!(side.outgoing(Gate::OPEN), None);
        assert_eq!(mac.now(), text("late"));

        // The same, but the Mac has something newer by then.
        side.incoming(text("older").unwrap(), SHUT);
        mac.copy(text("newer"));
        assert_eq!(side.outgoing(Gate::OPEN), text("newer"));
        assert_eq!(side.outgoing(Gate::OPEN), None);
        assert_eq!(mac.now(), text("newer"));

        // Something that cannot be shared changes nothing.
        mac.copy(None);
        assert_eq!(side.outgoing(Gate::OPEN), None);
    }

    #[test]
    fn what_a_broken_connection_lost_goes_again() {
        let guest = Fake::default();
        let mut side = Side::new(guest.clone(), Role::Guest);
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), None, "old things stay");
        guest.copy(text("a"));
        assert!(side.outgoing(Gate::OPEN).is_some());
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), text("a"));
        side.answered();
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), None);
    }

    #[test]
    fn a_guest_that_starts_again_gets_the_macs_clipboard_again() {
        let mac = Fake::default();
        mac.copy(text("a"));
        let mut side = Side::new(mac.clone(), Role::Mac);
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), text("a"));
        side.answered();
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), text("a"));
        side.answered();
        // What the guest copied does not come back to it: it may have more
        // of it than what went over, such as the file behind a name.
        side.incoming(text("b").unwrap(), Gate::OPEN);
        side.connected();
        assert_eq!(side.outgoing(Gate::OPEN), None);
    }

    #[test]
    fn copies_at_the_same_time_do_not_change_places() {
        let (mac, guest) = (Fake::default(), Fake::default());
        let (mut m, mut g) = (Side::new(mac.clone(), Role::Mac), Side::new(guest.clone(), Role::Guest));
        mac.copy(text("m"));
        guest.copy(text("g"));
        let (from_mac, from_guest) = (m.outgoing(Gate::OPEN).unwrap(), g.outgoing(Gate::OPEN).unwrap());
        m.incoming(from_guest, Gate::OPEN);
        g.incoming(from_mac, Gate::OPEN);
        g.answered();
        m.answered();
        assert_eq!((mac.now(), guest.now()), (text("g"), text("g")));
        g.incoming(text("later").unwrap(), Gate::OPEN);
        assert_eq!(guest.now(), text("later"));
    }
}

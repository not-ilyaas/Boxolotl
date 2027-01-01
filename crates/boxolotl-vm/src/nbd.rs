//! Serves an open drive to QEMU over NBD, the Network Block Device protocol:
//! <https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md>
//!
//! QEMU can also be handed open files, but not a whole disk of a Mac. It sets
//! the flags of every file that it gets. macOS passes that on to the disk, which
//! refuses, and then QEMU hangs up its control channel.
//!
//! Only as much of the protocol is here as QEMU uses.

use crate::rfb::make_room;
use boxolotl_core::{Error, Result};
use std::fs::{File, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub struct Disk {
    pub file: File,
    pub size: u64,
    /// It only reads and writes whole sectors.
    pub sector: u32,
    pub read_only: bool,
}

/// A drive that one QEMU can reach. That ends with this value.
pub struct Served {
    way: Arc<Mutex<Way>>,
    thread: Option<JoinHandle<()>>,
}

enum Way {
    Waiting,
    Open(UnixStream),
    Over,
}

/// How long QEMU may take to connect.
const PATIENCE: Duration = Duration::from_secs(20);

/// Lets the process `to`, and nobody else, have the drive through a socket.
pub fn serve(socket: &Path, to: u32, disk: Disk) -> Result<Served> {
    let _ = std::fs::remove_file(socket);
    let failed = |e| Error::io("The USB drive could not be offered to QEMU", e);
    let door = UnixListener::bind(socket).map_err(failed)?;
    std::fs::set_permissions(socket, Permissions::from_mode(0o600)).map_err(failed)?;
    door.set_nonblocking(true).map_err(failed)?;
    let way = Arc::new(Mutex::new(Way::Waiting));
    let (path, shared) = (socket.to_path_buf(), way.clone());
    let thread = std::thread::spawn(move || {
        let link = wait_for(&door, to, &shared);
        drop(door);
        let _ = std::fs::remove_file(path);
        let Some(link) = link else { return };
        if let Err(e) = talk(&link, &disk) {
            eprintln!("The connection between QEMU and the USB drive ended. {e}");
        }
        // QEMU would wait for an answer while the connection is open. On a Mac
        // that is as long as there is any handle of it, so the other one goes too.
        let _ = link.shutdown(std::net::Shutdown::Both);
        *shared.lock().unwrap() = Way::Over;
        drop(link);
        if !disk.read_only {
            let _ = flush(&disk.file);
        }
    });
    Ok(Served { way, thread: Some(thread) })
}

impl Served {
    pub fn is_over(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Way::Open(link) = std::mem::replace(&mut *self.way.lock().unwrap(), Way::Over) {
            let _ = link.shutdown(std::net::Shutdown::Both);
        }
        // The Mac can only have the drive back when it is closed here. But one
        // that hangs must not hold up everything else.
        let end = Instant::now() + Duration::from_secs(10);
        while !self.is_over() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn wait_for(door: &UnixListener, to: u32, way: &Mutex<Way>) -> Option<UnixStream> {
    let end = Instant::now() + PATIENCE;
    while Instant::now() < end {
        if let Ok((link, _)) = door.accept()
            && peer(&link).is_ok_and(|p| p == to)
        {
            // It takes after the door on a Mac.
            link.set_nonblocking(false).ok()?;
            make_room([&link]);
            let mut way = way.lock().unwrap();
            if matches!(*way, Way::Over) {
                return None;
            }
            *way = Way::Open(link.try_clone().ok()?);
            return Some(link);
        }
        if matches!(*way.lock().unwrap(), Way::Over) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// The process at the other end.
fn peer(link: &UnixStream) -> io::Result<u32> {
    #[cfg(target_os = "macos")]
    let (level, name, mut who) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID, 0 as libc::pid_t);
    #[cfg(not(target_os = "macos"))]
    let (level, name, mut who) = (libc::SOL_SOCKET, libc::SO_PEERCRED, libc::ucred { pid: 0, uid: 0, gid: 0 });
    let mut size = size_of_val(&who) as libc::socklen_t;
    // SAFETY: `who` is what the system writes for this question, and `size` says
    // how large it is.
    let r = unsafe { libc::getsockopt(link.as_raw_fd(), level, name, (&raw mut who).cast(), &raw mut size) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(not(target_os = "macos"))]
    let who = who.pid;
    u32::try_from(who).map_err(io::Error::other)
}

const HELLO: u64 = 0x4e42_444d_4147_4943;
const OPTION: u64 = 0x4948_4156_454f_5054;
const OPTION_REPLY: u64 = 0x0003_e889_0455_65a9;
const REQUEST: u32 = 0x2560_9513;
const REPLY: u32 = 0x6744_6698;

/// Of the handshake.
const FIXED_NEWSTYLE: u16 = 1;
const GO: u32 = 7;
const ABORT: u32 = 2;
const ACK: u32 = 1;
const INFO: u32 = 3;
const UNSUPPORTED: u32 = (1 << 31) + 1;
const ABOUT_EXPORT: u16 = 0;
const ABOUT_BLOCKS: u16 = 3;

/// Of the drive: there are flags, it is only to read, and it knows how to flush
/// by itself and as part of writing.
const HAS_FLAGS: u16 = 1;
const READ_ONLY: u16 = 1 << 1;
const CAN_FLUSH: u16 = 1 << 2;
const CAN_WRITE_THROUGH: u16 = 1 << 3;

const READ: u16 = 0;
const WRITE: u16 = 1;
const DISCONNECT: u16 = 2;
const FLUSH: u16 = 3;
const WRITE_THROUGH: u16 = 1;

const NOT_ALLOWED: u32 = 1;
const FAILED: u32 = 5;
const INVALID: u32 = 22;
const FULL: u32 = 28;

/// The most that QEMU may read or write at once.
const MOST: u32 = 4 << 20;
/// Where data in memory starts that a disk reads and writes directly.
const PAGE: usize = 16 << 10;

fn bad(what: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("QEMU sent {what}."))
}

fn read<const N: usize>(mut link: &UnixStream) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    link.read_exact(&mut b)?;
    Ok(b)
}

/// Takes numbers off the front.
fn split<const N: usize>(b: &mut &[u8]) -> [u8; N] {
    let (a, rest) = b.split_first_chunk().expect("enough bytes");
    *b = rest;
    *a
}

/// Answers QEMU until it leaves.
fn talk(mut link: &UnixStream, d: &Disk) -> io::Result<()> {
    if !greet(link, d)? {
        return Ok(());
    }
    let mut space = vec![0u8; MOST as usize + PAGE];
    let start = space.as_ptr().align_offset(PAGE);
    let space = &mut space[start..][..MOST as usize];
    loop {
        let head: [u8; 28] = match read(link) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            r => r?,
        };
        let b = &mut &head[..];
        if u32::from_be_bytes(split(b)) != REQUEST {
            return Err(bad("something that is no request"));
        }
        let flags = u16::from_be_bytes(split(b));
        let kind = u16::from_be_bytes(split(b));
        let cookie: [u8; 8] = split(b);
        let offset = u64::from_be_bytes(split(b));
        let length = u32::from_be_bytes(split(b));

        let sector = d.sector.max(1);
        let fits = length <= MOST
            && length.is_multiple_of(sector)
            && offset.is_multiple_of(sector.into())
            && offset.checked_add(length.into()).is_some_and(|end| end <= d.size);
        let mut data: &[u8] = &[];
        let result = match kind {
            READ if fits => {
                let part = &mut space[..length as usize];
                d.file.read_exact_at(part, offset).map_err(|e| number(&e)).map(|()| data = part)
            }
            WRITE => {
                // The data comes in any case, and the next request after it.
                let part = space.get_mut(..length as usize).ok_or_else(|| bad("too much at once"))?;
                link.read_exact(part)?;
                if d.read_only {
                    Err(NOT_ALLOWED)
                } else if fits {
                    let r = d.file.write_all_at(part, offset);
                    r.and_then(|()| if flags & WRITE_THROUGH == 0 { Ok(()) } else { flush(&d.file) }).map_err(|e| number(&e))
                } else {
                    Err(INVALID)
                }
            }
            DISCONNECT => return Ok(()),
            FLUSH if d.read_only => Ok(()),
            FLUSH => flush(&d.file).map_err(|e| number(&e)),
            _ => Err(INVALID),
        };
        let mut answer = [0; 16];
        answer[..4].copy_from_slice(&REPLY.to_be_bytes());
        answer[4..8].copy_from_slice(&result.err().unwrap_or(0).to_be_bytes());
        answer[8..].copy_from_slice(&cookie);
        link.write_all(&answer)?;
        link.write_all(data)?;
    }
}

/// Agrees on how to talk. `false`: QEMU changed its mind.
fn greet(mut link: &UnixStream, d: &Disk) -> io::Result<bool> {
    let mut hello = Vec::new();
    hello.extend(HELLO.to_be_bytes());
    hello.extend(OPTION.to_be_bytes());
    hello.extend(FIXED_NEWSTYLE.to_be_bytes());
    link.write_all(&hello)?;
    let _flags: [u8; 4] = read(link)?;
    loop {
        if u64::from_be_bytes(read(link)?) != OPTION {
            return Err(bad("something that is no option"));
        }
        let option = u32::from_be_bytes(read(link)?);
        let length = u32::from_be_bytes(read(link)?);
        if length > 8192 {
            return Err(bad("an option that is too long"));
        }
        link.read_exact(&mut vec![0; length as usize])?;
        let reply = |kind: u32, data: &[u8]| {
            let mut r = Vec::new();
            r.extend(OPTION_REPLY.to_be_bytes());
            r.extend(option.to_be_bytes());
            r.extend(kind.to_be_bytes());
            r.extend((data.len() as u32).to_be_bytes());
            r.extend(data);
            (&*link).write_all(&r)
        };
        match option {
            // There is only one drive, so its name does not matter.
            GO => {
                let can = if d.read_only { READ_ONLY } else { CAN_FLUSH | CAN_WRITE_THROUGH };
                let mut export = ABOUT_EXPORT.to_be_bytes().to_vec();
                export.extend(d.size.to_be_bytes());
                export.extend((HAS_FLAGS | can).to_be_bytes());
                reply(INFO, &export)?;
                let mut blocks = ABOUT_BLOCKS.to_be_bytes().to_vec();
                for n in [d.sector, d.sector.max(4096), MOST] {
                    blocks.extend(n.to_be_bytes());
                }
                reply(INFO, &blocks)?;
                reply(ACK, &[])?;
                return Ok(true);
            }
            ABORT => {
                let _ = reply(ACK, &[]);
                return Ok(false);
            }
            // QEMU asks for newer ways to talk first, and can do without.
            _ => reply(UNSUPPORTED, &[])?,
        }
    }
}

/// The protocol has its own numbers for errors.
fn number(e: &io::Error) -> u32 {
    match e.raw_os_error() {
        Some(libc::ENOSPC) => FULL,
        Some(libc::EPERM | libc::EACCES | libc::EROFS) => NOT_ALLOWED,
        _ => FAILED,
    }
}

/// Waits until the drive has really written everything.
fn flush(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // `DKIOCSYNCHRONIZECACHE` of sys/disk.h: _IO('d', 22).
        const SYNCHRONIZE: libc::c_ulong = 0x2000_0000 | (b'd' as libc::c_ulong) << 8 | 22;
        // SAFETY: this request has no data.
        if unsafe { libc::ioctl(file.as_raw_fd(), SYNCHRONIZE) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            // A drive that keeps nothing back.
            Some(libc::ENOTSUP | libc::EOPNOTSUPP) => return Ok(()),
            // No disk, but a file.
            Some(libc::ENOTTY) => {}
            _ => return Err(e),
        }
    }
    file.sync_data()
}

/// QEMU's side, for the tests.
#[cfg(test)]
pub mod client {
    use super::*;

    pub struct Client {
        link: UnixStream,
        pub size: u64,
        pub flags: u16,
        /// The least, the best and the most at once.
        pub blocks: [u32; 3],
    }

    impl Client {
        /// Asks in the same order as QEMU 11.
        pub fn connect(socket: &Path) -> io::Result<Self> {
            let mut link = UnixStream::connect(socket)?;
            // A test that waits forever does not say what is wrong.
            link.set_read_timeout(Some(PATIENCE))?;
            link.set_write_timeout(Some(PATIENCE))?;
            let mut c = Self { link: link.try_clone()?, size: 0, flags: 0, blocks: [0; 3] };
            assert_eq!(read::<8>(&link)?, *b"NBDMAGIC");
            assert_eq!(read::<8>(&link)?, *b"IHAVEOPT");
            assert_eq!(u16::from_be_bytes(read(&link)?) & 1, 1);
            link.write_all(&1u32.to_be_bytes())?;
            // Extended headers and structured replies, then the drive itself
            // with its block sizes.
            for (option, data) in [(11u32, &[][..]), (8, &[]), (GO, &[0, 0, 0, 0, 0, 1, 0, 3])] {
                link.write_all(b"IHAVEOPT")?;
                link.write_all(&option.to_be_bytes())?;
                link.write_all(&(data.len() as u32).to_be_bytes())?;
                link.write_all(data)?;
                loop {
                    assert_eq!(u64::from_be_bytes(read(&link)?), OPTION_REPLY);
                    assert_eq!(u32::from_be_bytes(read(&link)?), option);
                    let kind = u32::from_be_bytes(read(&link)?);
                    let mut data = vec![0; u32::from_be_bytes(read(&link)?) as usize];
                    link.read_exact(&mut data)?;
                    if option != GO {
                        assert_eq!((kind, data.len()), (UNSUPPORTED, 0));
                        break;
                    }
                    if kind == ACK {
                        return Ok(c);
                    }
                    assert_eq!(kind, INFO);
                    let b = &mut &data[..];
                    match u16::from_be_bytes(split(b)) {
                        0 => (c.size, c.flags) = (u64::from_be_bytes(split(b)), u16::from_be_bytes(split(b))),
                        3 => c.blocks = [split(b), split(b), split(b)].map(u32::from_be_bytes),
                        n => panic!("info {n}"),
                    }
                    assert!(b.is_empty());
                }
            }
            unreachable!()
        }

        fn ask(&mut self, kind: u16, flags: u16, offset: u64, length: u32, data: &[u8]) -> io::Result<u32> {
            let mut r = REQUEST.to_be_bytes().to_vec();
            r.extend(flags.to_be_bytes());
            r.extend(kind.to_be_bytes());
            r.extend(*b"a cookie");
            r.extend(offset.to_be_bytes());
            r.extend(length.to_be_bytes());
            r.extend(data);
            self.link.write_all(&r)?;
            assert_eq!(u32::from_be_bytes(read(&self.link)?), REPLY);
            let error = u32::from_be_bytes(read(&self.link)?);
            assert_eq!(read::<8>(&self.link)?, *b"a cookie");
            Ok(error)
        }
        /// The error is the protocol's number.
        pub fn read(&mut self, offset: u64, length: u32) -> std::result::Result<Vec<u8>, u32> {
            match self.ask(READ, 0, offset, length, &[]).unwrap() {
                0 => {
                    let mut b = vec![0; length as usize];
                    self.link.read_exact(&mut b).unwrap();
                    Ok(b)
                }
                e => Err(e),
            }
        }
        pub fn write(&mut self, offset: u64, data: &[u8], through: bool) -> io::Result<u32> {
            self.ask(WRITE, through.into(), offset, data.len() as u32, data)
        }
        pub fn flush(&mut self) -> u32 {
            self.ask(FLUSH, 0, 0, 0, &[]).unwrap()
        }
        pub fn other(&mut self, kind: u16) -> u32 {
            self.ask(kind, 0, 0, 512, &[]).unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::client::Client;
    use super::*;
    use std::path::PathBuf;

    struct Place(PathBuf);
    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Place {
        /// With a drive of 8 MiB, where every sector has another content.
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("bxn-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let all: Vec<u8> = (0..16384u32).flat_map(|n| n.to_be_bytes().repeat(128)).collect();
            std::fs::write(root.join("drive"), all).unwrap();
            Self(root)
        }
        fn socket(&self) -> PathBuf {
            self.0.join("s")
        }
        fn drive(&self) -> Vec<u8> {
            std::fs::read(self.0.join("drive")).unwrap()
        }
        fn serve(&self, read_only: bool, to: u32) -> Served {
            let file = File::options().read(true).write(!read_only).open(self.0.join("drive")).unwrap();
            serve(&self.socket(), to, Disk { file, size: 8 << 20, sector: 512, read_only }).unwrap()
        }
    }

    fn soon(f: impl Fn() -> bool) -> bool {
        (0..1000).any(|_| f() || (std::thread::sleep(Duration::from_millis(5)), false).1)
    }

    #[test]
    fn reads_and_writes_arrive() {
        let p = Place::new("io");
        let before = p.drive();
        let s = p.serve(false, std::process::id());
        let mut c = Client::connect(&p.socket()).unwrap();
        assert_eq!((c.size, c.flags, c.blocks), (8 << 20, 0b1101, [512, 4096, 4 << 20]));
        assert!(soon(|| !p.socket().exists()), "nobody else can come in");
        // One sector, the most at once, and the very end.
        for (at, n) in [(512u64, 512u32), (1 << 20, 4 << 20), ((8 << 20) - 512, 512)] {
            assert_eq!(c.read(at, n).unwrap(), before[at as usize..][..n as usize]);
        }
        assert_eq!(c.write(1024, &[7; 1024], false).unwrap(), 0);
        assert_eq!(c.write(4 << 20, &vec![8; 4 << 20], true).unwrap(), 0);
        assert_eq!(c.flush(), 0);
        let after = p.drive();
        assert_eq!(after[..1024], before[..1024]);
        assert_eq!(after[1024..2048], [7; 1024]);
        assert_eq!(after[2048..4 << 20], before[2048..4 << 20]);
        assert!(after[4 << 20..].iter().all(|b| *b == 8));
        assert!(!s.is_over());
        drop(c);
        assert!(soon(|| s.is_over()));
    }

    #[test]
    fn what_cannot_be_is_refused_and_the_rest_goes_on() {
        let p = Place::new("bad");
        let before = p.drive();
        let s = p.serve(false, std::process::id());
        let mut c = Client::connect(&p.socket()).unwrap();
        // Behind the end, no whole sectors, a sum that does not fit, too much.
        for (at, n) in [(8 << 20, 512), ((8 << 20) - 512, 1024), (100, 512), (0, 100), (u64::MAX - 511, 512), (0, (4 << 20) + 512)] {
            assert_eq!(c.read(at, n), Err(INVALID), "{at} {n}");
        }
        assert_eq!(c.write(8 << 20, &[1; 512], false).unwrap(), INVALID);
        assert_eq!(c.write(1, &[1; 512], false).unwrap(), INVALID);
        assert_eq!(c.other(4), INVALID);
        assert_eq!(c.read(0, 512).unwrap(), before[..512]);
        assert_eq!(p.drive(), before);
        // Nobody knows where the next request starts after this one.
        let e = c.write(0, &vec![1; (4 << 20) + 512], false).unwrap_err();
        assert!(!matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut), "{e}");
        assert_eq!(p.drive(), before);
        assert!(soon(|| s.is_over()));
        // A Mac only tells the other end when no handle is left here.
        assert!(matches!(*s.way.lock().unwrap(), Way::Over));
    }

    #[test]
    fn a_drive_that_is_only_to_read_stays_as_it_is() {
        let p = Place::new("ro");
        let before = p.drive();
        let _s = p.serve(true, std::process::id());
        let mut c = Client::connect(&p.socket()).unwrap();
        assert_eq!(c.flags, 0b11);
        assert_eq!(c.write(0, &[1; 512], false).unwrap(), NOT_ALLOWED);
        assert_eq!(c.flush(), 0);
        assert_eq!(c.read(0, 512).unwrap(), before[..512]);
        assert_eq!(p.drive(), before);
    }

    #[test]
    fn only_one_process_gets_it_and_only_while_it_is_offered() {
        let p = Place::new("who");
        // Somebody else, who comes before QEMU.
        let s = p.serve(false, 1);
        assert!(Client::connect(&p.socket()).is_err());
        assert!(!s.is_over(), "QEMU can still come");
        drop(s);
        assert!(!p.socket().exists());
        // One that is connected loses it.
        let s = p.serve(false, std::process::id());
        let mut c = Client::connect(&p.socket()).unwrap();
        c.read(0, 512).unwrap();
        drop(s);
        assert!(c.write(0, &[1; 512], false).is_err());
    }
}

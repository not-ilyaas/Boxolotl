//! Sends the files of a machine to another Mac, and only the blocks that the
//! other side does not have yet. Replication and moving both use it.
//!
//! The sender leads. It writes messages of one JSON line each, some followed by
//! data, to `boxolotl receive` on the other Mac. The receiver collects all
//! files in a folder of its own and puts them in place in one step at the end,
//! so a broken connection never harms the copy it already has.

use crate::disk::{BlockSource, Progress, RawDisk, clone_file, is_zero, zero};
use crate::model::VmConfig;
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub const VERSION: u32 = 1;
const BLOCK: usize = 128 * 1024;
const MAX_LINE: u64 = 16 << 20;

/// Half of a block's SHA-256. All zeros stand for a block of zeros.
pub type Sum = [u8; 16];
const ZERO: Sum = [0; 16];

fn sum(block: &[u8]) -> Sum {
    if is_zero(block) {
        return ZERO;
    }
    let mut s = ZERO;
    s.copy_from_slice(&Sha256::digest(block)[..16]);
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Replica,
    Move,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Offer {
    pub version: u32,
    pub purpose: Purpose,
    pub id: Uuid,
    pub name: String,
    /// The version of the replica that the sender believes is there.
    pub generation: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Welcome {
    /// The version that is really there.
    pub generation: Option<Uuid>,
}

/// Everything about the machine that is not a file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub config: VmConfig,
    /// The names of the adapters' switches, which have other ids elsewhere.
    pub switches: Vec<Option<String>>,
    pub generation: Uuid,
    /// The name of the sending Mac.
    pub from: String,
    pub points: u32,
}

/// What a file starts as on the other side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Base {
    Nothing,
    /// The copy from the last replication. The sender knows its sums.
    Current,
    /// The same, but the receiver has to tell the sums.
    CurrentWithSums,
    /// As it was sent earlier over this connection.
    Staged,
    /// Another file that was sent over this connection.
    Other(String),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    Open(Offer),
    File { name: String, size: u64, base: Base },
    /// `len` bytes follow.
    Data { at: u64, len: usize, sum: String },
    Zero { at: u64, len: u64 },
    End,
    Commit(Box<Package>),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Ok(Value),
    Error(Error),
}

fn hex(s: &Sum) -> String {
    s.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_line(r: &mut impl BufRead) -> Result<Option<String>> {
    let mut s = String::new();
    match r.take(MAX_LINE).read_line(&mut s)? {
        0 => Ok(None),
        _ if s.ends_with('\n') => Ok(Some(s)),
        _ => Err(Error::new("closed", "The connection to the other Mac ended too early.")),
    }
}

// ---- Sending -------------------------------------------------------------------

pub struct Sender<R: Read, W: Write> {
    from: BufReader<R>,
    to: BufWriter<W>,
    /// Bytes of file content that really went over the network.
    pub sent: u64,
}

impl<R: Read, W: Write> Sender<R, W> {
    pub fn open(from: R, to: W, offer: Offer) -> Result<(Self, Welcome)> {
        let mut s = Self { from: BufReader::new(from), to: BufWriter::with_capacity(1 << 20, to), sent: 0 };
        let w = s.ask(&Op::Open(offer))?;
        Ok((s, w))
    }

    fn tell(&mut self, op: &Op, data: &[u8]) -> Result<()> {
        let r = (|| {
            serde_json::to_writer(&mut self.to, op).map_err(std::io::Error::from)?;
            self.to.write_all(b"\n")?;
            self.to.write_all(data)
        })();
        // The other side explains itself before it hangs up.
        r.map_err(|e: std::io::Error| self.reply::<Value>().err().unwrap_or_else(|| e.into()))
    }

    fn reply<T: DeserializeOwned>(&mut self) -> Result<T> {
        let line = read_line(&mut self.from)?
            .ok_or_else(|| Error::new("closed", "The connection to the other Mac ended too early."))?;
        match serde_json::from_str(&line)? {
            Reply::Ok(v) => Ok(serde_json::from_value(v)?),
            Reply::Error(e) => Err(e),
        }
    }

    fn ask<T: DeserializeOwned>(&mut self, op: &Op) -> Result<T> {
        self.tell(op, &[])?;
        if let Err(e) = self.to.flush() {
            return Err(self.reply::<Value>().err().unwrap_or_else(|| e.into()));
        }
        self.reply()
    }

    /// Makes `name` on the other side equal to `path`. `known` are the sums of
    /// what it starts as; blocks it does not cover are zeros. Returns the sums
    /// of what is there now. `step` hears about every byte that was looked at.
    pub fn file(
        &mut self,
        path: &Path,
        name: &str,
        base: Base,
        known: &[Sum],
        step: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Vec<Sum>> {
        let f = File::open(path).map_err(|e| Error::io(format!("Could not open {}", path.display()), e))?;
        let mut src = RawDisk::new(f)?;
        let size = src.size();
        let ask = base == Base::CurrentWithSums;
        let there: usize = self.ask(&Op::File { name: name.into(), size, base })?;
        let mut told = Vec::new();
        if ask {
            if there as u64 > size.div_ceil(BLOCK as u64) {
                return Err(Error::corrupt("The other Mac gave a wrong answer."));
            }
            let mut raw = vec![0; there * 16];
            self.from.read_exact(&mut raw)?;
            told = raw.as_chunks::<16>().0.to_vec();
        }
        let known = if ask { &told[..] } else { known };

        let mut now = Vec::with_capacity(size.div_ceil(BLOCK as u64) as usize);
        let mut buf = vec![0u8; BLOCK];
        let mut zeros: Option<(u64, u64)> = None;
        let mut data_at = 0;
        let mut at = 0;
        while at < size {
            let len = (size - at).min(BLOCK as u64);
            if data_at < at + len {
                data_at = src.next_data(at)?.unwrap_or(u64::MAX);
            }
            let s = if data_at >= at + len {
                ZERO
            } else {
                src.read_at(at, &mut buf[..len as usize])?;
                sum(&buf[..len as usize])
            };
            if s != known.get(now.len()).copied().unwrap_or(ZERO) {
                if s == ZERO {
                    // Joined to one message, because there may be many.
                    match &mut zeros {
                        Some((from, n)) if *from + *n == at => *n += len,
                        z => {
                            if let Some((at, len)) = z.replace((at, len)) {
                                self.tell(&Op::Zero { at, len }, &[])?;
                            }
                        }
                    }
                } else {
                    self.tell(&Op::Data { at, len: len as usize, sum: hex(&s) }, &buf[..len as usize])?;
                    self.sent += len;
                }
            }
            now.push(s);
            at += len;
            step(len)?;
        }
        if let Some((at, len)) = zeros {
            self.tell(&Op::Zero { at, len }, &[])?;
        }
        self.ask::<Value>(&Op::End)?;
        Ok(now)
    }

    pub fn commit(&mut self, p: Package) -> Result<Vec<String>> {
        self.ask(&Op::Commit(Box::new(p)))
    }
}

pub fn save_sums(path: &Path, sums: &[Sum]) -> Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(path, sums.as_flattened()).map_err(Into::into)
}
pub fn load_sums(path: &Path) -> Option<Vec<Sum>> {
    let b = fs::read(path).ok()?;
    let (sums, rest) = b.as_chunks::<16>();
    rest.is_empty().then(|| sums.to_vec())
}

// ---- Receiving -----------------------------------------------------------------

/// The part of receiving that knows about machines.
pub trait Target {
    /// Checks the offer. Returns the version that is here, an empty folder to
    /// collect files in, and the folder of the present copy.
    fn open(&mut self, offer: &Offer) -> Result<(Welcome, PathBuf, Option<PathBuf>)>;
    /// Puts the collected files in place. Returns what the user should know.
    fn commit(&mut self, offer: &Offer, staged: &Path, p: Package) -> Result<Vec<String>>;
}

/// Names come from another computer and must stay inside the folder.
fn place(dir: &Path, name: &str) -> Result<PathBuf> {
    let p = Path::new(name);
    let plain = !name.is_empty() && !name.contains(['\\', ':']) && p.components().all(|c| matches!(c, Component::Normal(_)));
    if plain { Ok(dir.join(p)) } else { Err(Error::invalid(format!("\"{name}\" is not a valid file name."))) }
}

/// Answers one sender until it is done.
pub fn receive(from: impl Read, mut to: impl Write, target: &mut dyn Target) -> Result<()> {
    let mut from = BufReader::with_capacity(1 << 20, from);
    let mut staged = None;
    let r = serve(&mut from, &mut to, target, &mut staged);
    if let Some(s) = staged {
        let _ = fs::remove_dir_all(s);
    }
    if let Err(e) = &r {
        let _ = answer(&mut to, &Reply::Error(e.clone()));
    }
    r
}

fn answer(to: &mut impl Write, r: &Reply) -> Result<()> {
    let mut line = serde_json::to_vec(r)?;
    line.push(b'\n');
    to.write_all(&line)?;
    to.flush().map_err(Into::into)
}

fn serve(
    from: &mut impl BufRead,
    to: &mut impl Write,
    target: &mut dyn Target,
    staged: &mut Option<PathBuf>,
) -> Result<()> {
    let gone = || Error::new("closed", "The other Mac ended the connection.");
    let bad = || Error::new("bad_request", "The other Mac sent something unexpected.");
    let Op::Open(offer) = serde_json::from_str(&read_line(from)?.ok_or_else(gone)?)? else { return Err(bad()) };
    if offer.version != VERSION {
        return Err(Error::unsupported("The two Macs have different versions of Boxolotl. Update both of them."));
    }
    let (welcome, dir, current) = target.open(&offer)?;
    *staged = Some(dir.clone());
    answer(to, &Reply::Ok(serde_json::to_value(welcome)?))?;
    let mut open: Option<(File, u64)> = None;
    let mut buf = vec![0u8; BLOCK];
    loop {
        match serde_json::from_str(&read_line(from)?.ok_or_else(gone)?)? {
            Op::Open(_) => return Err(bad()),
            Op::File { name, size, base } => {
                let path = place(&dir, &name)?;
                let old = match &base {
                    Base::Nothing | Base::Staged => None,
                    Base::Other(o) => Some(place(&dir, o)?),
                    Base::Current | Base::CurrentWithSums => {
                        current.as_ref().map(|c| place(c, &name)).transpose()?.filter(|p| p.is_file())
                    }
                };
                match (&old, &base) {
                    (Some(old), _) => clone_file(old, &path)?,
                    (None, Base::Current) => {
                        return Err(Error::new("replica_gone", format!("{name} is missing on the other Mac.")));
                    }
                    (None, Base::Staged) => {}
                    (None, _) => drop(crate::disk::create_new(&path)?),
                }
                let mut f = OpenOptions::new().read(true).write(true).open(&path)?;
                crate::disk::mark_sparse(&f);
                f.set_len(size)?;
                if base == Base::CurrentWithSums && old.is_some() {
                    let sums = sums_of(&mut f, size)?;
                    answer(to, &Reply::Ok(sums.len().into()))?;
                    to.write_all(sums.as_flattened())?;
                    to.flush()?;
                } else {
                    answer(to, &Reply::Ok(0.into()))?;
                }
                open = Some((f, size));
            }
            Op::Data { at, len, sum: expected } => {
                let (f, size) = open.as_mut().ok_or_else(bad)?;
                if len > BLOCK || at.checked_add(len as u64).is_none_or(|e| e > *size) {
                    return Err(bad());
                }
                from.read_exact(&mut buf[..len])?;
                if hex(&sum(&buf[..len])) != expected {
                    return Err(Error::corrupt("Data was damaged on the way to the other Mac."));
                }
                f.seek(SeekFrom::Start(at))?;
                f.write_all(&buf[..len])?;
            }
            Op::Zero { at, len } => {
                let (f, size) = open.as_mut().ok_or_else(bad)?;
                if at.checked_add(len).is_none_or(|e| e > *size) {
                    return Err(bad());
                }
                zero(f, at, len)?;
            }
            Op::End => {
                let (f, _) = open.take().ok_or_else(bad)?;
                f.sync_all()?;
                answer(to, &Reply::Ok(Value::Null))?;
            }
            Op::Commit(p) => {
                if open.is_some() || p.config.id != offer.id {
                    return Err(bad());
                }
                let notes = target.commit(&offer, &dir, *p)?;
                return answer(to, &Reply::Ok(serde_json::to_value(notes)?));
            }
        }
    }
}

fn sums_of(f: &mut File, size: u64) -> Result<Vec<Sum>> {
    let mut src = RawDisk::new(f.try_clone()?)?;
    let mut all = Vec::with_capacity(size.div_ceil(BLOCK as u64) as usize);
    let mut buf = vec![0u8; BLOCK];
    let mut at = 0;
    while at < size {
        let len = (size - at).min(BLOCK as u64);
        if src.next_data(at)?.is_none_or(|d| d >= at + len) {
            all.push(ZERO);
        } else {
            src.read_at(at, &mut buf[..len as usize])?;
            all.push(sum(&buf[..len as usize]));
        }
        at += len;
    }
    Ok(all)
}

/// Turns a job's progress into steps of bytes.
pub fn steps<'a>(p: &'a mut Progress<'_>, total: u64) -> impl FnMut(u64) -> Result<()> + 'a {
    let mut done = 0;
    move |n| {
        done += n;
        p.step(done.min(total), total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder {
        staging: PathBuf,
        current: PathBuf,
        generation: Option<Uuid>,
    }
    impl Target for Folder {
        fn open(&mut self, _: &Offer) -> Result<(Welcome, PathBuf, Option<PathBuf>)> {
            fs::create_dir_all(&self.staging)?;
            Ok((Welcome { generation: self.generation }, self.staging.clone(), Some(self.current.clone())))
        }
        fn commit(&mut self, _: &Offer, staged: &Path, p: Package) -> Result<Vec<String>> {
            let _ = fs::remove_dir_all(&self.current);
            fs::rename(staged, &self.current)?;
            self.generation = Some(p.generation);
            Ok(vec!["done".into()])
        }
    }

    fn root(name: &str) -> PathBuf {
        let r = std::env::temp_dir().join(format!("boxolotl-transfer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&r);
        fs::create_dir_all(&r).unwrap();
        r
    }
    fn package(id: Uuid) -> Package {
        let config = serde_json::from_value(serde_json::json!({
            "version": 1, "id": id, "name": "x", "created_ms": 1, "guest": "linux",
            "engine": "apple", "arch": "arm64", "boot": {"kind": "efi"},
        }))
        .unwrap();
        Package { config, switches: vec![], generation: Uuid::new_v4(), from: "a".into(), points: 0 }
    }
    type Out = Sender<std::io::PipeReader, std::io::PipeWriter>;
    fn session<T>(t: &mut Folder, id: Uuid, f: impl FnOnce(&mut Out) -> T) -> (T, Result<()>) {
        let (a_in, b_out) = std::io::pipe().unwrap();
        let (b_in, a_out) = std::io::pipe().unwrap();
        std::thread::scope(|s| {
            let h = s.spawn(move || receive(b_in, b_out, t));
            let offer = Offer { version: VERSION, purpose: Purpose::Move, id, name: "x".into(), generation: None };
            let (mut out, _) = Sender::open(a_in, a_out, offer).unwrap();
            let v = f(&mut out);
            drop(out);
            (v, h.join().unwrap())
        })
    }
    fn quiet(_: u64) -> Result<()> {
        Ok(())
    }

    #[test]
    fn only_changes_travel() {
        let r = root("changes");
        let mut t = Folder { staging: r.join("new"), current: r.join("now"), generation: None };
        let id = Uuid::new_v4();
        let src = r.join("disk");
        // Three blocks and a bit: data, zeros, data, data.
        let mut data = vec![7u8; BLOCK * 3 + 1000];
        data[BLOCK..BLOCK * 2].fill(0);
        data[BLOCK * 2..].iter_mut().enumerate().for_each(|(i, b)| *b = (i / 7) as u8);
        fs::write(&src, &data).unwrap();
        let (sums, end) = session(&mut t, id, |o| {
            let s = o.file(&src, "Disks/a.img", Base::Nothing, &[], &mut quiet).unwrap();
            assert_eq!(o.sent, (BLOCK * 2 + 1000) as u64);
            // A checkpoint's disk starts as a copy of the main one.
            let mut old = data.clone();
            old[5] = 1;
            fs::write(r.join("old"), &old).unwrap();
            o.file(&r.join("old"), "Checkpoints/1/a.disk", Base::Other("Disks/a.img".into()), &s, &mut quiet).unwrap();
            assert_eq!(o.sent, (BLOCK * 3 + 1000) as u64);
            assert_eq!(o.commit(package(id)).unwrap(), ["done"]);
            s
        });
        end.unwrap();
        assert!(fs::read(r.join("now/Disks/a.img")).unwrap() == data);
        assert_eq!(fs::read(r.join("now/Checkpoints/1/a.disk")).unwrap()[..8], [7, 7, 7, 7, 7, 1, 7, 7]);
        assert_eq!(sums[1], ZERO);

        // The next round: one block became zeros, and the disk grew.
        data[..BLOCK].fill(0);
        data.resize(BLOCK * 5, 0);
        data[BLOCK * 4 + 3] = 9;
        fs::write(&src, &data).unwrap();
        for base in [Base::Current, Base::CurrentWithSums] {
            let known = if base == Base::Current { &sums[..] } else { &[] };
            let (sent, end) = session(&mut t, id, |o| {
                o.file(&src, "Disks/a.img", base.clone(), known, &mut quiet).unwrap();
                // Without a commit, nothing changes over there.
                if base == Base::CurrentWithSums {
                    o.file(&src, "Disks/a.img", Base::Staged, &[], &mut quiet).unwrap();
                    o.commit(package(id)).unwrap();
                }
                o.sent
            });
            assert_eq!(end.is_ok(), base == Base::CurrentWithSums);
            // The old last block is longer now, so it counts as changed.
            assert!(sent >= BLOCK as u64 * 2 && sent <= BLOCK as u64 * 4, "{sent}");
            assert!(!r.join("new").exists());
        }
        assert!(fs::read(r.join("now/Disks/a.img")).unwrap() == data);
        fs::remove_dir_all(&r).unwrap();
    }

    #[test]
    fn nothing_escapes_the_folder() {
        let r = root("escape");
        fs::write(r.join("f"), "x").unwrap();
        for name in ["../f", "/etc/f", "a/../../f", "", "a\\b", "c:f"] {
            let mut t = Folder { staging: r.join("new"), current: r.join("now"), generation: None };
            let (e, _) = session(&mut t, Uuid::new_v4(), |o| {
                o.file(&r.join("f"), name, Base::Nothing, &[], &mut quiet).unwrap_err()
            });
            assert_eq!(e.code, "invalid", "{name}");
        }
        fs::remove_dir_all(&r).unwrap();
    }
}

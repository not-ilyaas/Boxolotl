//! Virtual disks.
//!
//! VMs run from raw images, which macOS stores sparsely and can clone in
//! constant time. VHD and VHDX disks can be made, changed and converted, so
//! disks can move to and from Hyper-V.

mod edit;
pub mod iso;
pub mod media;
pub(crate) mod qcow2;
mod raw;
pub mod vhd;
pub mod vhdx;

pub use edit::{NewDisk, Writer, compact, create_as, merge, parent_of, reconnect, resize};
pub(crate) use raw::{mark_sparse, zero};
pub use raw::{RawDisk, allocated_bytes, clone_file};

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

pub const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
/// The largest disk Hyper-V accepts, which is a sane limit here as well.
pub const MAX_DISK: u64 = 64 << 40;
const MAX_CHAIN: usize = 32;

/// Random-access reads of a disk's *contents*, whatever the file format.
pub trait BlockSource: Send {
    fn size(&self) -> u64;
    /// Fills `buf` from `offset`. The range must be inside the disk.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// The next offset at or after `offset` that may hold non-zero data, or
    /// `None` when the rest of the disk is empty. Lets copies skip holes.
    fn next_data(&mut self, offset: u64) -> Result<Option<u64>> {
        Ok((offset < self.size()).then_some(offset))
    }
}

/// A disk file whose own contents can go into another one, and back.
trait Mergeable {
    /// Hands over everything this file holds itself, without its parents.
    fn each_own(&mut self, progress: &mut Progress, take: &mut dyn FnMut(u64, &[u8]) -> Result<()>) -> Result<()>;
    /// Writes whole sectors. The file is only complete after `finish`.
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()>;
    /// `id` is what differencing disks recognise this file by from now on.
    fn finish(&mut self, id: Uuid) -> Result<()>;
}

/// How a differencing disk finds its parent, in Windows' notation.
struct ParentPaths {
    relative: Option<String>,
    absolute: Option<String>,
}

/// The runs of numbers below `n` that `has` selects.
fn runs(n: u64, has: impl Fn(u64) -> bool) -> Vec<(u64, u64)> {
    let mut all: Vec<(u64, u64)> = Vec::new();
    for i in (0..n).filter(|&i| has(i)) {
        match all.last_mut() {
            Some((_, end)) if *end == i => *end += 1,
            _ => all.push((i, i + 1)),
        }
    }
    all
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Raw,
    Vhd,
    Vhdx,
    Qcow2,
    Iso,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    Fixed,
    Dynamic,
    Differencing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfo {
    pub path: PathBuf,
    pub format: Format,
    pub layout: Layout,
    /// The size the guest sees.
    pub virtual_size: u64,
    /// The space the file takes on this computer.
    pub allocated: u64,
    pub block_size: Option<u32>,
    pub logical_sector: u32,
    pub physical_sector: u32,
    /// The parent's file name, for a differencing disk.
    pub parent: Option<String>,
    /// Boxolotl can attach it to a VM without converting it first.
    pub attachable: bool,
}

/// Reports progress and carries a cancel request for long copies.
pub struct Progress<'a> {
    pub cancel: &'a AtomicBool,
    pub report: &'a mut dyn FnMut(u64, u64),
}

impl Progress<'_> {
    pub fn step(&mut self, done: u64, total: u64) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::new("cancelled", "Cancelled."));
        }
        (self.report)(done, total);
        Ok(())
    }
}

pub(crate) fn read_exact_at(f: &mut File, offset: u64, buf: &mut [u8]) -> Result<()> {
    f.seek(SeekFrom::Start(offset))?;
    f.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::corrupt("The disk file ends too early; it may be incomplete.")
        } else {
            e.into()
        }
    })
}

pub(crate) fn is_zero(b: &[u8]) -> bool {
    // SAFETY: every bit pattern is a valid u128 and `align_to` handles alignment.
    let (head, mid, tail) = unsafe { b.align_to::<u128>() };
    head.iter().all(|&x| x == 0) && mid.iter().all(|&x| x == 0) && tail.iter().all(|&x| x == 0)
}

fn open_file(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| Error::io(format!("Could not open {}", path.display()), e))
}

fn detect(path: &Path, f: &mut File) -> Result<Format> {
    let len = f.metadata()?.len();
    let mut head = [0u8; 8];
    if len >= 8 {
        read_exact_at(f, 0, &mut head)?;
    }
    if &head == b"vhdxfile" {
        return Ok(Format::Vhdx);
    }
    if &head[..4] == b"QFI\xfb" {
        return Ok(Format::Qcow2);
    }
    if len >= 512 {
        let mut foot = [0u8; 8];
        read_exact_at(f, len - 512, &mut foot)?;
        if &foot == b"conectix" || &head == b"conectix" {
            return Ok(Format::Vhd);
        }
    }
    if len >= 0x8006 {
        let mut iso = [0u8; 5];
        read_exact_at(f, 0x8001, &mut iso)?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if &iso == b"CD001" && ext.eq_ignore_ascii_case("iso") {
            return Ok(Format::Iso);
        }
    }
    Ok(Format::Raw)
}

/// Opens a disk for reading, following the parents of a differencing disk.
pub fn open(path: &Path) -> Result<Box<dyn BlockSource>> {
    open_chain(path, 0)
}

fn open_chain(path: &Path, depth: usize) -> Result<Box<dyn BlockSource>> {
    if depth > MAX_CHAIN {
        return Err(Error::corrupt("The chain of parent disks is too long or loops."));
    }
    let mut f = open_file(path)?;
    match detect(path, &mut f)? {
        Format::Raw | Format::Iso => Ok(Box::new(RawDisk::new(f)?)),
        Format::Vhd => {
            let mut d = vhd::VhdDisk::new(f)?;
            if d.layout() == Layout::Differencing {
                let p = find_parent(path, d.parent_paths(), &|p| Ok(vhd::unique_id(p)? == d.parent_id()))?;
                d.set_parent(open_chain(&p, depth + 1)?);
            }
            Ok(Box::new(d))
        }
        Format::Vhdx => {
            let mut d = vhdx::VhdxDisk::new(f)?;
            if d.layout() == Layout::Differencing {
                let p = find_parent(path, &d.parent_paths(), &|p| Ok(d.parent_matches(vhdx::data_write_id(p)?)))?;
                d.set_parent(open_chain(&p, depth + 1)?);
            }
            Ok(Box::new(d))
        }
        Format::Qcow2 => Ok(Box::new(qcow2::Qcow2Disk::new(f)?)),
    }
}

/// The last component of a Windows or Unix path.
fn file_name_of(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// Looks next to the child first, because disks usually travel together, and
/// then where the child says. The identifiers have to agree, so a disk from
/// somebody else cannot pull in a file it does not know.
fn find_parent(child: &Path, names: &[String], fits: &dyn Fn(&Path) -> Result<bool>) -> Result<PathBuf> {
    let dir = child.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut places: Vec<PathBuf> = Vec::new();
    for n in names {
        let file = file_name_of(n);
        if !file.is_empty() && file != "." && file != ".." {
            places.push(dir.join(file));
        }
    }
    let name = places.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let name = name.ok_or_else(|| Error::corrupt("The differencing disk names no usable parent."))?;
    places.extend(names.iter().map(|n| if cfg!(windows) { dir.join(n) } else { dir.join(n.replace('\\', "/")) }));
    let mut other = None;
    for p in places {
        if p.is_file() {
            if fits(&p).unwrap_or(false) {
                return Ok(p);
            }
            other.get_or_insert(p);
        }
    }
    Err(other.map_or_else(
        || {
            Error::new(
                "parent_missing",
                format!("This is a differencing disk. Put its parent, \"{name}\", in the same folder, or reconnect it."),
            )
        },
        |p| wrong_parent(&p),
    ))
}

fn wrong_parent(p: &Path) -> Error {
    Error::new(
        "parent_mismatch",
        format!("{} is not the disk that this one was made from, or it was changed since. They do not fit together.", p.display()),
    )
}

pub fn inspect(path: &Path) -> Result<DiskInfo> {
    let mut f = open_file(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(Error::invalid(format!("{} is not a file.", path.display())));
    }
    let format = detect(path, &mut f)?;
    let allocated = allocated_bytes(&meta);
    let mut info = DiskInfo {
        path: path.to_path_buf(),
        format,
        layout: Layout::Fixed,
        virtual_size: meta.len(),
        allocated,
        block_size: None,
        logical_sector: 512,
        physical_sector: 4096,
        parent: None,
        attachable: matches!(format, Format::Raw | Format::Iso),
    };
    match format {
        Format::Raw => {
            if allocated < meta.len() {
                info.layout = Layout::Dynamic;
            }
        }
        Format::Iso => {
            info.logical_sector = 2048;
            info.physical_sector = 2048;
        }
        Format::Vhd => {
            let d = vhd::VhdDisk::new(f)?;
            info.layout = d.layout();
            info.virtual_size = d.size();
            info.block_size = d.block_size();
            info.physical_sector = 512;
            info.parent = d.parent_paths().first().map(|n| file_name_of(n).to_owned());
        }
        Format::Vhdx => {
            let d = vhdx::VhdxDisk::new(f)?;
            info.layout = d.layout();
            info.virtual_size = d.size();
            info.block_size = Some(d.block_size());
            info.logical_sector = d.logical_sector();
            info.physical_sector = d.physical_sector();
            info.parent = d.parent_paths().first().map(|n| file_name_of(n).to_owned());
        }
        Format::Qcow2 => {
            let mut b = [0u8; 32];
            read_exact_at(&mut f, 0, &mut b)?;
            info.layout = if b[8..16] == [0; 8] { Layout::Dynamic } else { Layout::Differencing };
            info.virtual_size = u64::from_be_bytes(b[24..32].try_into().unwrap());
            info.block_size = 1u32.checked_shl(u32::from_be_bytes(b[20..24].try_into().unwrap()));
        }
    }
    Ok(info)
}

fn check_size(size: u64) -> Result<()> {
    if !(MIB..=MAX_DISK).contains(&size) || !size.is_multiple_of(512) {
        return Err(Error::invalid("A disk can be from 1 MB to 64 TB, in whole sectors."));
    }
    Ok(())
}

/// Creates the file and refuses to replace an existing one.
pub(crate) fn create_new(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::io(format!("Could not create {}", dir.display()), e))?;
    }
    let f = OpenOptions::new().read(true).write(true).create_new(true).open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Error::new("exists", format!("{} already exists. Choose another name.", path.display()))
        } else {
            Error::io(format!("Could not create {}", path.display()), e)
        }
    })?;
    Ok(f)
}

/// Removes a half-written file unless the work finished.
pub(crate) struct Unfinished<'a>(pub Option<&'a Path>);
impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Creates an empty raw disk. `fixed` reserves all of its space right away.
pub fn create(path: &Path, size: u64, fixed: bool, progress: &mut Progress) -> Result<()> {
    check_size(size)?;
    let mut f = create_new(path)?;
    let mut guard = Unfinished(Some(path));
    if fixed {
        let chunk = vec![0u8; 4 * MIB as usize];
        let mut done = 0;
        while done < size {
            let n = (size - done).min(chunk.len() as u64);
            f.write_all(&chunk[..n as usize])?;
            done += n;
            progress.step(done, size)?;
        }
    } else {
        raw::mark_sparse(&f);
        f.set_len(size)?;
        progress.step(size, size)?;
    }
    f.sync_all()?;
    guard.0 = None;
    Ok(())
}

/// Copies any readable disk into a new file of the given format. This also
/// flattens a differencing disk together with all of its parents.
pub fn convert(from: &Path, to: &Path, format: Format, progress: &mut Progress) -> Result<()> {
    let layout = if format == Format::Vhd { Layout::Fixed } else { Layout::Dynamic };
    convert_to(from, to, format, layout, progress)
}

pub fn convert_to(from: &Path, to: &Path, format: Format, layout: Layout, progress: &mut Progress) -> Result<()> {
    if layout == Layout::Differencing {
        return Err(Error::invalid("A copy is a whole disk. Create a differencing disk instead."));
    }
    let mut src = open(from)?;
    let size = src.size().next_multiple_of(512);
    check_size(size)?;
    if format == Format::Vhd && size > vhd::MAX_SIZE {
        return Err(Error::invalid("A VHD can be 2040 GB at most. Use VHDX instead."));
    }
    let mut f = create_new(to)?;
    let mut guard = Unfinished(Some(to));
    match (format, layout) {
        (Format::Raw, Layout::Fixed) => copy_all(&mut *src, &mut f, progress)?,
        (Format::Raw, _) => {
            raw::mark_sparse(&f);
            copy_to_raw(&mut *src, f, progress)?;
        }
        (Format::Vhd, Layout::Fixed) => {
            copy_all(&mut *src, &mut f, progress)?;
            f.write_all(&vhd::footer(size, layout, Uuid::new_v4()))?;
            f.sync_all()?;
        }
        (Format::Vhd, _) => vhd::write_from(&mut *src, f, progress)?,
        (Format::Vhdx, _) => vhdx::write_from(&mut *src, layout, f, progress)?,
        (Format::Qcow2 | Format::Iso, _) => {
            return Err(Error::unsupported("Boxolotl writes raw, VHD and VHDX disks."));
        }
    }
    guard.0 = None;
    Ok(())
}

/// Writes every byte, so the file has all of its space from the start.
fn copy_all(src: &mut dyn BlockSource, out: &mut File, progress: &mut Progress) -> Result<()> {
    let size = src.size();
    let mut buf = vec![0u8; 4 * MIB as usize];
    let mut at = 0;
    while at < size {
        let n = (size - at).min(buf.len() as u64) as usize;
        src.read_at(at, &mut buf[..n])?;
        buf[n..].fill(0);
        out.write_all(&buf[..n.next_multiple_of(512)])?;
        at += n as u64;
        progress.step(at, size)?;
    }
    out.sync_all()?;
    Ok(())
}

fn copy_to_raw(src: &mut dyn BlockSource, mut out: File, progress: &mut Progress) -> Result<()> {
    let size = src.size();
    if out.metadata()?.len() < size {
        out.set_len(size)?;
    }
    let mut buf = vec![0u8; 4 * MIB as usize];
    let mut at = 0;
    while let Some(next) = src.next_data(at)? {
        at = next;
        let n = (size - at).min(buf.len() as u64) as usize;
        src.read_at(at, &mut buf[..n])?;
        // Skip zeros in small pieces so the copy stays sparse.
        for (i, piece) in buf[..n].chunks(64 << 10).enumerate() {
            if !is_zero(piece) {
                out.seek(SeekFrom::Start(at + (i as u64) * (64 << 10)))?;
                out.write_all(piece)?;
            }
        }
        at += n as u64;
        progress.step(at, size)?;
        if at >= size {
            break;
        }
    }
    out.sync_all()?;
    progress.step(size, size)
}

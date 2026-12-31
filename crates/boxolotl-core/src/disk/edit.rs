//! Making and changing disks of every format Hyper-V has.

use super::vhd::{self, VhdDisk};
use super::vhdx::{self, VhdxDisk};
use super::{
    DiskInfo, Format, Layout, MIB, Mergeable, ParentPaths, Progress, Unfinished, check_size, clone_file,
    create_new, find_parent, inspect, open, open_file, raw,
};
use crate::{Error, Result};
use serde::Deserialize;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize)]
pub struct NewDisk {
    pub format: Format,
    pub layout: Layout,
    /// Differencing disks take the size of their parent.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub parent: Option<PathBuf>,
}

fn open_rw(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::io(format!("Could not open {}", path.display()), e))
}

/// Creates an empty disk.
pub fn create_as(path: &Path, new: &NewDisk, progress: &mut Progress) -> Result<()> {
    if new.layout == Layout::Differencing {
        let parent = new.parent.as_deref().ok_or_else(|| Error::invalid("Choose the parent disk."))?;
        return create_child(path, new.format, parent, progress);
    }
    check_size(new.size)?;
    let fixed = new.layout == Layout::Fixed;
    match new.format {
        Format::Raw => return super::create(path, new.size, fixed, progress),
        Format::Vhd if new.size > vhd::MAX_SIZE => {
            return Err(Error::invalid("A VHD can be 2040 GB at most. Use VHDX instead."));
        }
        Format::Vhd if fixed => {
            super::create(path, new.size, true, progress)?;
            let mut guard = Unfinished(Some(path));
            let mut f = OpenOptions::new().append(true).open(path)?;
            f.write_all(&vhd::footer(new.size, Layout::Fixed, Uuid::new_v4()))?;
            f.sync_all()?;
            guard.0 = None;
            return Ok(());
        }
        Format::Vhd | Format::Vhdx => {}
        Format::Qcow2 | Format::Iso => return Err(Error::unsupported("Boxolotl creates raw, VHD and VHDX disks.")),
    }
    let f = create_new(path)?;
    let mut guard = Unfinished(Some(path));
    if new.format == Format::Vhd {
        vhd::write(new.size, Uuid::new_v4(), None, f, &mut |_, _| Ok(false), progress)?;
    } else {
        let s = vhdx::Spec::new(new.size, new.layout);
        let mut empty = |_, _: &mut [u8], _: &mut [u8]| Ok(if fixed { vhdx::Piece::Full } else { vhdx::Piece::Absent });
        vhdx::write(&s, f, &mut empty, progress)?;
    }
    guard.0 = None;
    Ok(())
}

fn create_child(path: &Path, format: Format, parent: &Path, progress: &mut Progress) -> Result<()> {
    let info = inspect(parent)?;
    if !matches!(format, Format::Vhd | Format::Vhdx) {
        return Err(Error::unsupported("Only VHD and VHDX disks can be differencing disks."));
    }
    if info.format != format {
        return Err(Error::invalid("A differencing disk and its parent need the same format."));
    }
    // The whole chain has to be readable.
    open(parent)?;
    let f = create_new(path)?;
    let mut guard = Unfinished(Some(path));
    if format == Format::Vhd {
        let p = vhd_parent(path, parent)?;
        vhd::write(info.virtual_size, Uuid::new_v4(), Some(&p), f, &mut |_, _| Ok(false), progress)?;
    } else {
        let mut s = vhdx::Spec::new(info.virtual_size, Layout::Differencing);
        (s.logical, s.physical) = (info.logical_sector, info.physical_sector);
        s.locator = vhdx::locator(vhdx::data_write_id(parent)?, &parent_paths(path, parent)?);
        vhdx::write(&s, f, &mut |_, _, _| Ok(vhdx::Piece::Absent), progress)?;
    }
    guard.0 = None;
    Ok(())
}

fn vhd_parent(child: &Path, parent: &Path) -> Result<vhd::Parent> {
    let changed = std::fs::metadata(parent)?.modified()?;
    let ms = changed.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    Ok(vhd::Parent {
        id: vhd::unique_id(parent)?,
        stamp: vhd::stamp(ms),
        name: parent.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        paths: parent_paths(child, parent)?,
    })
}

/// The way from the child's folder to the parent, as Windows writes it.
fn parent_paths(child: &Path, parent: &Path) -> Result<ParentPaths> {
    let dir = child.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (from, to) = (dir.canonicalize()?, parent.canonicalize()?);
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let shared = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    // Two Windows drives have no way between them.
    let relative = (shared > 0 && !matches!(a.get(shared), Some(Component::Prefix(_)))).then(|| {
        let mut p = String::from(".");
        p.push_str(&"\\..".repeat(a.len() - shared));
        for c in &b[shared..] {
            p.push('\\');
            p.push_str(&c.as_os_str().to_string_lossy());
        }
        p
    });
    let absolute = cfg!(windows).then(|| to.to_string_lossy().trim_start_matches(r"\\?\").to_owned());
    Ok(ParentPaths { relative, absolute })
}

/// Works on a new file next to `path`, which only takes its place when it is
/// complete. Whatever goes wrong, the disk stays as it was.
fn replace(path: &Path, work: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    // Left behind if Boxolotl was stopped halfway; it was never a whole disk.
    let _ = std::fs::remove_file(&tmp);
    let mut guard = Unfinished(Some(&tmp));
    work(&tmp)?;
    std::fs::set_permissions(&tmp, std::fs::metadata(path)?.permissions())?;
    std::fs::rename(&tmp, path).map_err(|e| Error::io(format!("Could not replace {}", path.display()), e))?;
    guard.0 = None;
    Ok(())
}

fn rebuild(path: &Path, info: &DiskInfo, size: u64, progress: &mut Progress) -> Result<()> {
    replace(path, |tmp| {
        let f = open_file(path)?;
        match info.format {
            Format::Vhd => {
                let mut d = VhdDisk::new(f)?;
                let parent = match info.layout {
                    Layout::Differencing => Some(vhd_parent(path, &parent_of(path)?)?),
                    _ => None,
                };
                d.rebuild(size, parent.as_ref(), create_new(tmp)?, progress)
            }
            _ => VhdxDisk::new(f)?.rebuild(size, create_new(tmp)?, progress),
        }
    })
}

/// The disk directly below a differencing one.
pub fn parent_of(child: &Path) -> Result<PathBuf> {
    let f = open_file(child)?;
    match inspect(child)? {
        DiskInfo { layout: Layout::Differencing, format: Format::Vhd, .. } => {
            let d = VhdDisk::new(f)?;
            find_parent(child, d.parent_paths(), &|p| Ok(vhd::unique_id(p)? == d.parent_id()))
        }
        DiskInfo { layout: Layout::Differencing, format: Format::Vhdx, .. } => {
            let d = VhdxDisk::new(f)?;
            find_parent(child, &d.parent_paths(), &|p| Ok(d.parent_matches(vhdx::data_write_id(p)?)))
        }
        _ => Err(Error::invalid("Only a differencing disk (VHD or VHDX) has a parent.")),
    }
}

/// Makes a disk larger or smaller. Shrinking refuses to cut into data.
pub fn resize(path: &Path, size: u64, progress: &mut Progress) -> Result<()> {
    check_size(size)?;
    let info = inspect(path)?;
    match info.format {
        Format::Raw => return raw::resize_raw(path, size),
        Format::Vhd | Format::Vhdx => {}
        Format::Qcow2 | Format::Iso => return Err(Error::unsupported("This kind of disk cannot be resized.")),
    }
    if info.layout == Layout::Differencing {
        return Err(Error::invalid("A differencing disk has the size of its parent. Merge it first."));
    }
    if !size.is_multiple_of(u64::from(info.logical_sector)) {
        return Err(Error::invalid("The size has to be a whole number of sectors."));
    }
    if size == info.virtual_size {
        return Ok(());
    }
    let smaller = size < info.virtual_size;
    if smaller {
        raw::require_free(&mut *open(path)?, info.logical_sector, size)?;
    }
    match info.format {
        Format::Vhd if !smaller || info.layout == Layout::Fixed => {
            VhdDisk::new(open_rw(path)?)?.resize(size, progress)
        }
        Format::Vhdx if !smaller => VhdxDisk::new(open_rw(path)?)?.grow(size, progress),
        _ => rebuild(path, &info, size, progress),
    }
}

/// Gives space the disk no longer needs back to this computer. Returns bytes.
pub fn compact(path: &Path, progress: &mut Progress) -> Result<u64> {
    let info = inspect(path)?;
    match (info.format, info.layout) {
        (Format::Raw, _) => return raw::compact_raw(path, progress),
        (Format::Qcow2 | Format::Iso, _) => return Err(Error::unsupported("This kind of disk cannot be compacted.")),
        (_, Layout::Fixed) => {
            return Err(Error::invalid("A fixed disk always takes all of its space. Convert it to a dynamic one."));
        }
        _ => {}
    }
    rebuild(path, &info, info.virtual_size, progress)?;
    Ok(info.allocated.saturating_sub(inspect(path)?.allocated))
}

/// Moves the changes in a differencing disk into its parent, and returns the
/// parent. The child is no longer needed then, but stays where it is.
pub fn merge(child: &Path, progress: &mut Progress) -> Result<PathBuf> {
    let parent = parent_of(child)?;
    let (c, p) = (inspect(child)?, inspect(&parent)?);
    if c.virtual_size < p.virtual_size || (c.virtual_size > p.virtual_size && p.layout == Layout::Differencing) {
        return Err(Error::unsupported("The two disks have different sizes. Convert the newer one instead."));
    }
    if c.logical_sector != p.logical_sector {
        return Err(Error::unsupported("The two disks have different sectors. Convert the newer one instead."));
    }
    // On APFS the copy is instant and only takes the space of what changes.
    replace(&parent, |tmp| {
        clone_file(&parent, tmp)?;
        if c.virtual_size > p.virtual_size {
            resize(tmp, c.virtual_size, progress)?;
        }
        let f = open_file(child)?;
        // Disks on top of the child fit onto the merged parent, and no others.
        let (mut from, mut to, id): (Box<dyn Mergeable>, Box<dyn Mergeable>, Uuid) = if c.format == Format::Vhd {
            let d = VhdDisk::new(f)?;
            let id = d.unique_id();
            (Box::new(d), Box::new(VhdDisk::new(open_rw(tmp)?)?), id)
        } else {
            let d = VhdxDisk::new(f)?;
            let id = d.data_write();
            (Box::new(d), Box::new(VhdxDisk::new(open_rw(tmp)?)?), id)
        };
        from.each_own(progress, &mut |at, data| {
            data.chunks(4 * MIB as usize).enumerate().try_for_each(|(i, b)| to.write_at(at + i as u64 * 4 * MIB, b))
        })?;
        to.finish(id)
    })?;
    Ok(parent)
}

/// Tells a differencing disk where its parent is now. Unless `any` is set, it
/// has to be the disk the child was made from.
pub fn reconnect(child: &Path, parent: &Path, any: bool) -> Result<()> {
    let (c, p) = (inspect(child)?, inspect(parent)?);
    if c.layout != Layout::Differencing || !matches!(c.format, Format::Vhd | Format::Vhdx) {
        return Err(Error::invalid("Only a differencing disk (VHD or VHDX) has a parent."));
    }
    if c.format != p.format {
        return Err(Error::invalid("A differencing disk and its parent need the same format."));
    }
    if child.canonicalize()? == parent.canonicalize()? {
        return Err(Error::invalid("A disk cannot be its own parent."));
    }
    let mut above = parent.to_path_buf();
    while let Ok(next) = parent_of(&above) {
        if next.canonicalize()? == child.canonicalize()? {
            return Err(Error::invalid("The chosen parent is itself built on this disk."));
        }
        above = next;
    }
    if p.virtual_size > c.virtual_size {
        return Err(Error::invalid("The parent is larger than the differencing disk, so they do not fit together."));
    }
    let wrong = || super::wrong_parent(parent);
    if c.format == Format::Vhd {
        let mut d = VhdDisk::new(open_rw(child)?)?;
        let link = vhd_parent(child, parent)?;
        if !any && link.id != d.parent_id() {
            return Err(wrong());
        }
        d.set_locator(&link)
    } else {
        let mut d = VhdxDisk::new(open_rw(child)?)?;
        let id = vhdx::data_write_id(parent)?;
        if !any && !d.parent_matches(id) {
            return Err(wrong());
        }
        d.set_locator(&vhdx::locator(id, &parent_paths(child, parent)?))
    }
}

/// Changes the contents of a disk of any format that can be written.
pub struct Writer {
    disk: Box<dyn Mergeable>,
}

struct Raw(File);
impl Mergeable for Raw {
    fn each_own(&mut self, _: &mut Progress, _: &mut dyn FnMut(u64, &[u8]) -> Result<()>) -> Result<()> {
        Err(Error::invalid("A raw disk has no parent."))
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        self.0.seek(SeekFrom::Start(offset))?;
        self.0.write_all(data)?;
        Ok(())
    }
    fn finish(&mut self, _: Uuid) -> Result<()> {
        self.0.sync_all().map_err(Into::into)
    }
}

impl Writer {
    pub fn open(path: &Path) -> Result<Self> {
        let format = inspect(path)?.format;
        let f = open_rw(path)?;
        Ok(Self {
            disk: match format {
                Format::Raw => Box::new(Raw(f)),
                Format::Vhd => Box::new(VhdDisk::new(f)?),
                Format::Vhdx => Box::new(VhdxDisk::new(f)?),
                Format::Qcow2 | Format::Iso => return Err(Error::unsupported("This kind of disk cannot be changed.")),
            },
        })
    }

    /// Writes whole sectors.
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        self.disk.write_at(offset, data)
    }

    /// The disk is only complete after this.
    pub fn finish(mut self) -> Result<()> {
        self.disk.finish(Uuid::new_v4())
    }
}

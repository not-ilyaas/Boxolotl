use super::{BlockSource, MIB, Progress, is_zero, read_exact_at};
use crate::{Error, Result};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

pub struct RawDisk {
    f: File,
    size: u64,
}

impl RawDisk {
    pub fn new(f: File) -> Result<Self> {
        let size = f.metadata()?.len();
        Ok(Self { f, size })
    }
}

impl BlockSource for RawDisk {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        read_exact_at(&mut self.f, offset, buf)
    }
    #[cfg(unix)]
    fn next_data(&mut self, offset: u64) -> Result<Option<u64>> {
        use std::os::fd::AsRawFd;
        if offset >= self.size {
            return Ok(None);
        }
        // SAFETY: plain system call on a descriptor we own.
        let r = unsafe { libc::lseek(self.f.as_raw_fd(), offset as libc::off_t, libc::SEEK_DATA) };
        if r >= 0 {
            return Ok(Some((r as u64).max(offset)));
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENXIO) => Ok(None),
            // The file system cannot tell; read everything.
            _ => Ok(Some(offset)),
        }
    }
    #[cfg(windows)]
    fn next_data(&mut self, offset: u64) -> Result<Option<u64>> {
        Ok(if offset >= self.size { None } else { windows::next_data(&self.f, offset, self.size) })
    }
}

/// macOS leaves holes in files by itself; NTFS wants to be asked. Without this
/// the previews on Windows would reserve the full size of every disk. Never use
/// it for VHD and VHDX: Windows refuses to open them when they are sparse.
#[cfg(not(windows))]
pub(crate) fn mark_sparse(_: &File) {}

#[cfg(windows)]
pub(crate) use windows::mark_sparse;

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            file: *mut c_void,
            code: u32,
            input: *const c_void,
            input_size: u32,
            output: *mut c_void,
            output_size: u32,
            returned: *mut u32,
            overlapped: *const c_void,
        ) -> i32;
    }
    const SET_SPARSE: u32 = 0x900C4;
    const QUERY_ALLOCATED_RANGES: u32 = 0x940CF;

    pub(crate) fn mark_sparse(f: &File) {
        let mut n = 0;
        // SAFETY: a plain request without buffers. Failing only costs space.
        unsafe { DeviceIoControl(f.as_raw_handle(), SET_SPARSE, null(), 0, null_mut(), 0, &mut n, null()) };
    }

    pub(super) fn is_sparse(p: &std::path::Path) -> bool {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
        std::fs::metadata(p).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0)
    }

    /// The first place with data at or after `offset`.
    pub(super) fn next_data(f: &File, offset: u64, size: u64) -> Option<u64> {
        let ask = [offset, size - offset];
        let mut found = [0u64; 2];
        let mut n = 0;
        // SAFETY: both buffers are pairs of 64-bit numbers, as the call wants.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle(),
                QUERY_ALLOCATED_RANGES,
                ask.as_ptr().cast(),
                16,
                found.as_mut_ptr().cast(),
                16,
                &mut n,
                null(),
            )
        };
        match (ok, n) {
            // Nothing found, and no error.
            (1.., 0) => None,
            (_, 16) => Some(found[0].max(offset)),
            // The file system cannot tell; read everything.
            _ => Some(offset),
        }
    }
}

/// The space a file really takes, which is less than its length when sparse.
pub fn allocated_bytes(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

/// Copies a file. On APFS this is a clone: instant, and it takes no space
/// until one of the copies changes. Elsewhere, at least the holes stay holes.
pub fn clone_file(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        return Err(Error::new("exists", format!("{} already exists.", to.display())));
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let failed = |e| Error::io(format!("Could not copy {}", from.display()), e);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| failed(e.into()));
        let (a, b) = (c(from)?, c(to)?);
        // SAFETY: both are valid C strings for the duration of the call.
        if unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), 0) } == 0 {
            return Ok(());
        }
    }
    #[cfg(windows)]
    let sparse = windows::is_sparse(from);
    #[cfg(not(windows))]
    let sparse = from.metadata().is_ok_and(|m| allocated_bytes(&m) < m.len());
    if sparse {
        let mut src = RawDisk::new(File::open(from).map_err(failed)?)?;
        let out = super::create_new(to)?;
        mark_sparse(&out);
        let no = std::sync::atomic::AtomicBool::new(false);
        let mut quiet = Progress { cancel: &no, report: &mut |_, _| {} };
        return super::copy_to_raw(&mut src, out, &mut quiet);
    }
    std::fs::copy(from, to).map(|_| ()).map_err(failed)
}

/// Grows or shrinks a raw disk. Shrinking refuses to cut into data.
pub fn resize_raw(path: &Path, size: u64) -> Result<()> {
    super::check_size(size)?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::io(format!("Could not open {}", path.display()), e))?;
    let old = f.metadata()?.len();
    if size < old {
        require_free(&mut RawDisk::new(f.try_clone()?)?, 512, size)?;
    }
    f.set_len(size)?;
    f.sync_all()?;
    Ok(())
}

/// Refuses to cut a disk down to `size` when something is behind that.
pub(super) fn require_free(d: &mut dyn BlockSource, sector: u32, size: u64) -> Result<()> {
    let end = data_end(d, u64::from(sector))?;
    if size >= end {
        return Ok(());
    }
    Err(Error::new(
        "in_use",
        format!(
            "The disk is in use up to {:.1} GB. Shrink the partition inside the VM first.",
            end as f64 / super::GIB as f64
        ),
    ))
}

/// Where the used part of the disk ends. With a GPT that is the end of the last
/// partition plus room for the backup table; otherwise the last non-zero byte.
fn data_end(d: &mut dyn BlockSource, sector: u64) -> Result<u64> {
    if let Some(end) = gpt_end(d, sector)? {
        return Ok(end);
    }
    let mut spots = Vec::new();
    let mut at = 0;
    while let Some(next) = d.next_data(at)? {
        let start = next / MIB * MIB;
        spots.push(start);
        at = start + MIB;
    }
    let mut buf = vec![0u8; MIB as usize];
    for start in spots.into_iter().rev() {
        let n = (d.size() - start).min(MIB) as usize;
        d.read_at(start, &mut buf[..n])?;
        if let Some(last) = buf[..n].iter().rposition(|&b| b != 0) {
            return Ok((start + last as u64 + 1).next_multiple_of(512));
        }
    }
    Ok(0)
}

fn gpt_end(d: &mut dyn BlockSource, sector: u64) -> Result<Option<u64>> {
    let len = d.size();
    if len < 34 * sector {
        return Ok(None);
    }
    let mut h = [0u8; 512];
    d.read_at(sector, &mut h)?;
    if &h[..8] != b"EFI PART" {
        return Ok(None);
    }
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let (table, count, esize) = (u64_at(&h, 72), u32_at(&h, 80), u32_at(&h, 84));
    if !(128..=4096).contains(&esize) || count > 1024 {
        return Ok(None);
    }
    let bytes = u64::from(count) * u64::from(esize);
    let Some(at) = table.checked_mul(sector).filter(|a| a.checked_add(bytes).is_some_and(|e| e <= len)) else {
        return Ok(None);
    };
    let mut t = vec![0u8; bytes as usize];
    d.read_at(at, &mut t)?;
    let spare = 1 + bytes.div_ceil(sector);
    let last = t
        .chunks_exact(esize as usize)
        .filter(|e| !is_zero(&e[..16]))
        .map(|e| u64_at(e, 40))
        .max()
        .unwrap_or(1 + spare);
    // The backup table and header follow the last partition.
    Ok(last.checked_add(1 + spare).and_then(|s| s.checked_mul(sector)))
}

/// Gives the space of zero-filled ranges back to the Mac. Returns bytes freed.
pub fn compact_raw(path: &Path, progress: &mut Progress) -> Result<u64> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::io(format!("Could not open {}", path.display()), e))?;
    let before = allocated_bytes(&f.metadata()?);
    let mut disk = RawDisk::new(f.try_clone()?)?;
    let size = disk.size();
    const PIECE: u64 = 64 << 10;
    let mut buf = vec![0u8; MIB as usize];
    let mut at = 0;
    while let Some(next) = disk.next_data(at)? {
        at = next / PIECE * PIECE;
        let n = (size - at).min(MIB) as usize;
        disk.read_at(at, &mut buf[..n])?;
        for (i, piece) in buf[..n].chunks(PIECE as usize).enumerate() {
            if piece.len() as u64 == PIECE && is_zero(piece) {
                punch(&f, at + i as u64 * PIECE, PIECE)?;
            }
        }
        at += n as u64;
        progress.step(at, size)?;
        if at >= size {
            break;
        }
    }
    f.sync_all()?;
    progress.step(size, size)?;
    Ok(before.saturating_sub(allocated_bytes(&f.metadata()?)))
}

#[cfg(target_os = "macos")]
fn punch(f: &File, offset: u64, len: u64) -> Result<()> {
    use std::os::fd::AsRawFd;
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: offset as libc::off_t,
        fp_length: len as libc::off_t,
    };
    // SAFETY: `hole` is a valid fpunchhole_t for the duration of the call.
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_PUNCHHOLE, &hole) } == -1 {
        return Err(Error::io("Could not free unused space", std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn punch(f: &File, offset: u64, len: u64) -> Result<()> {
    use std::os::fd::AsRawFd;
    let mode = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
    // SAFETY: plain system call on a descriptor we own.
    if unsafe { libc::fallocate(f.as_raw_fd(), mode, offset as libc::off_t, len as libc::off_t) } == -1 {
        return Err(Error::io("Could not free unused space", std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn punch(_: &File, _: u64, _: u64) -> Result<()> {
    Ok(())
}

/// Makes a part of a file zeros, and frees its space where that is possible.
pub(crate) fn zero(f: &mut File, offset: u64, len: u64) -> Result<()> {
    // File systems only free whole blocks, at most 64 KB large.
    const WHOLE: u64 = 64 * 1024;
    if cfg!(any(target_os = "macos", target_os = "linux"))
        && offset.is_multiple_of(WHOLE)
        && len.is_multiple_of(WHOLE)
        && punch(f, offset, len).is_ok()
    {
        return Ok(());
    }
    let zeros = vec![0u8; (1 << 20).min(len as usize)];
    f.seek(SeekFrom::Start(offset))?;
    let mut left = len;
    while left > 0 {
        let n = left.min(zeros.len() as u64);
        f.write_all(&zeros[..n as usize])?;
        left -= n;
    }
    Ok(())
}

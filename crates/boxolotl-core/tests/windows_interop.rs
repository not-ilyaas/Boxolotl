//! Checks our VHD and VHDX code against the one in Windows itself.
#![cfg(windows)]

use boxolotl_core::disk::{self, Format, Layout, NewDisk, Progress, Writer};
use std::ffi::c_void;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);
const MICROSOFT: Guid = Guid(0xec984aec, 0xa0f9, 0x47e9, [0x90, 0x1f, 0x71, 0x41, 0x5a, 0x66, 0x34, 0x5b]);
const VHD: u32 = 2;
const VHDX: u32 = 3;

#[repr(C)]
struct StorageType {
    device: u32,
    vendor: Guid,
}
/// CREATE_VIRTUAL_DISK_PARAMETERS, version 2.
#[repr(C)]
struct CreateV2 {
    version: u32,
    unique_id: Guid,
    maximum_size: u64,
    block_size: u32,
    sector_size: u32,
    physical_sector_size: u32,
    parent: *const u16,
    source: *const u16,
    open_flags: u32,
    parent_type: StorageType,
    source_type: StorageType,
    resiliency: Guid,
}

#[link(name = "virtdisk")]
unsafe extern "system" {
    fn CreateVirtualDisk(
        kind: *const StorageType,
        path: *const u16,
        access: u32,
        security: *const c_void,
        flags: u32,
        provider_flags: u32,
        parameters: *const CreateV2,
        overlapped: *const c_void,
        handle: *mut *mut c_void,
    ) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CloseHandle(h: *mut c_void) -> i32;
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Lets Windows make a disk: empty, on top of a parent, or copied from a source.
fn windows_makes(kind: u32, to: &Path, size: u64, parent: Option<&Path>, source: Option<&Path>) {
    let t = StorageType { device: kind, vendor: MICROSOFT };
    let zero = Guid(0, 0, 0, [0; 8]);
    let (to, parent, source) = (wide(to), parent.map(wide), source.map(wide));
    let p = CreateV2 {
        version: 2,
        unique_id: zero,
        maximum_size: size,
        block_size: 0,
        sector_size: if parent.is_some() { 0 } else { 512 },
        physical_sector_size: 0,
        parent: parent.as_ref().map_or(null(), |p| p.as_ptr()),
        source: source.as_ref().map_or(null(), |p| p.as_ptr()),
        open_flags: 0,
        parent_type: StorageType { device: 0, vendor: zero },
        source_type: StorageType { device: 0, vendor: zero },
        resiliency: zero,
    };
    let mut h = null_mut();
    // SAFETY: all strings end in zero and outlive the call.
    let r = unsafe { CreateVirtualDisk(&t, to.as_ptr(), 0, null(), 0, 0, &p, null(), &mut h) };
    assert_eq!(r, 0, "Windows refused, error {r}");
    // SAFETY: a handle we just got.
    unsafe { CloseHandle(h) };
}

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("boxolotl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn at(&self, n: &str) -> PathBuf {
        self.0.join(n)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SIZE: u64 = 100 << 20;

/// A sparse disk with data at places that cross block and sector-map borders.
fn sample(p: &Path) {
    let mut f = File::create(p).unwrap();
    f.set_len(SIZE).unwrap();
    let spots = [0, 511, (2 << 20) - 700, (32 << 20) - 3, (64 << 20) + 4096, SIZE - 1000];
    for (i, at) in spots.into_iter().enumerate() {
        let data: Vec<u8> = (0..1000u32).map(|n| (n.wrapping_mul(31) >> 3) as u8 ^ (i as u8 + 1)).collect();
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(&data).unwrap();
    }
}

fn convert(from: &Path, to: &Path, format: Format) {
    let no = AtomicBool::new(false);
    disk::convert(from, to, format, &mut Progress { cancel: &no, report: &mut |_, _| {} }).unwrap();
}

/// Reads a disk through our code and compares its contents with a raw file.
fn same(raw: &Path, other: &Path) {
    let want = std::fs::read(raw).unwrap();
    let mut d = disk::open(other).unwrap();
    assert_eq!(d.size(), want.len() as u64);
    let mut got = vec![0; 1 << 20];
    for (i, w) in want.chunks(1 << 20).enumerate() {
        d.read_at((i << 20) as u64, &mut got[..w.len()]).unwrap();
        assert!(got[..w.len()] == *w, "contents differ in MiB {i}");
    }
}

#[test]
fn windows_reads_our_fixed_vhd() {
    let t = Temp::new("vhd");
    sample(&t.at("a.img"));
    convert(&t.at("a.img"), &t.at("ours.vhd"), Format::Vhd);
    // Windows reads our VHD and writes a VHDX of its own.
    windows_makes(VHDX, &t.at("theirs.vhdx"), 0, None, Some(&t.at("ours.vhd")));
    same(&t.at("a.img"), &t.at("theirs.vhdx"));
}

#[test]
fn windows_reads_our_vhdx() {
    let t = Temp::new("vhdx");
    sample(&t.at("a.img"));
    convert(&t.at("a.img"), &t.at("ours.vhdx"), Format::Vhdx);
    windows_makes(VHD, &t.at("theirs.vhd"), 0, None, Some(&t.at("ours.vhdx")));
    same(&t.at("a.img"), &t.at("theirs.vhd"));
    let i = disk::inspect(&t.at("theirs.vhd")).unwrap();
    assert_eq!((i.format, i.layout), (Format::Vhd, Layout::Dynamic));
}

#[test]
fn we_read_windows_differencing_disks() {
    let t = Temp::new("diff");
    sample(&t.at("a.img"));
    convert(&t.at("a.img"), &t.at("base.vhdx"), Format::Vhdx);
    windows_makes(VHDX, &t.at("child.vhdx"), 0, Some(&t.at("base.vhdx")), None);
    windows_makes(VHDX, &t.at("grandchild.vhdx"), 0, Some(&t.at("child.vhdx")), None);
    let i = disk::inspect(&t.at("grandchild.vhdx")).unwrap();
    assert_eq!((i.layout, i.parent.as_deref()), (Layout::Differencing, Some("child.vhdx")));
    same(&t.at("a.img"), &t.at("grandchild.vhdx"));
}

#[test]
fn we_read_windows_empty_disks() {
    let t = Temp::new("empty");
    for (kind, name) in [(VHD, "e.vhd"), (VHDX, "e.vhdx")] {
        windows_makes(kind, &t.at(name), SIZE, None, None);
        let mut d = disk::open(&t.at(name)).unwrap();
        assert_eq!((d.size(), d.next_data(0).unwrap()), (SIZE, None), "{name}");
    }
}

fn quiet<T>(f: impl FnOnce(&mut Progress) -> T) -> T {
    let no = AtomicBool::new(false);
    f(&mut Progress { cancel: &no, report: &mut |_, _| {} })
}

fn make(path: &Path, format: Format, layout: Layout, parent: Option<PathBuf>) {
    quiet(|p| disk::create_as(path, &NewDisk { format, layout, size: SIZE, parent }, p)).unwrap();
}

/// Windows copies the disk, and the copy has to hold what `raw` holds.
fn windows_agrees(t: &Temp, raw: &Path, ours: &Path) {
    let copy = t.at("copy-by-windows.vhdx");
    let _ = std::fs::remove_file(&copy);
    windows_makes(VHDX, &copy, 0, None, Some(ours));
    same(raw, &copy);
}

/// Changes a disk and a raw copy of it in the same way.
fn change(raw: &Path, disk: &Path, seed: u8, spots: &[u64]) {
    let mut w = Writer::open(disk).unwrap();
    let mut f = File::options().write(true).open(raw).unwrap();
    for (i, &at) in spots.iter().enumerate() {
        let data = vec![seed + i as u8; 1536];
        w.write_at(at, &data).unwrap();
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(&data).unwrap();
    }
    w.finish().unwrap();
}

const KINDS: [(Format, u32, &str); 2] = [(Format::Vhd, VHD, "vhd"), (Format::Vhdx, VHDX, "vhdx")];
const SPOTS: [u64; 5] = [1024, (2 << 20) - 512, (33 << 20) + 512, 64 << 20, SIZE - 1536];

#[test]
fn windows_accepts_every_kind_we_create_and_change() {
    let t = Temp::new("create");
    for (format, _, ext) in KINDS {
        for layout in [Layout::Fixed, Layout::Dynamic] {
            let (d, raw) = (t.at(&format!("{layout:?}.{ext}")), t.at(&format!("{layout:?}-{ext}.img")));
            make(&d, format, layout, None);
            File::create(&raw).unwrap().set_len(SIZE).unwrap();
            let i = disk::inspect(&d).unwrap();
            assert_eq!((i.format, i.layout, i.virtual_size), (format, layout, SIZE));
            windows_agrees(&t, &raw, &d);
            change(&raw, &d, 1, &SPOTS);
            windows_agrees(&t, &raw, &d);
            same(&raw, &d);
        }
    }
}

#[test]
fn windows_reads_our_chains_and_our_merges() {
    let t = Temp::new("chain");
    for (format, kind, ext) in KINDS {
        let (raw, base) = (t.at(&format!("{ext}.img")), t.at(&format!("base.{ext}")));
        sample(&raw);
        // Windows makes the first disk, we make the next, Windows the last one.
        windows_makes(kind, &base, SIZE, None, None);
        let (one, two) = (t.at(&format!("one.{ext}")), t.at(&format!("two.{ext}")));
        let empty = t.at(&format!("{ext}-empty.img"));
        File::create(&empty).unwrap().set_len(SIZE).unwrap();
        change(&empty, &base, 1, &SPOTS);
        make(&one, format, Layout::Differencing, Some(base.clone()));
        windows_agrees(&t, &empty, &one);
        change(&empty, &one, 100, &[0, 2048, 40 << 20, (64 << 20) + 512]);
        windows_agrees(&t, &empty, &one);
        windows_makes(kind, &two, 0, Some(&one), None);
        change(&empty, &two, 200, &[512, 41 << 20, SIZE - 1536]);
        same(&empty, &two);
        windows_agrees(&t, &empty, &two);

        // Compacting a differencing disk keeps the chain together.
        quiet(|p| disk::compact(&one, p)).unwrap();
        windows_agrees(&t, &empty, &two);

        // Two into one: one is a differencing disk itself.
        assert_eq!(quiet(|p| disk::merge(&two, p)).unwrap(), one);
        same(&empty, &one);
        windows_agrees(&t, &empty, &one);
        // One into the base Windows made.
        assert_eq!(quiet(|p| disk::merge(&one, p)).unwrap(), base);
        assert_eq!(disk::inspect(&base).unwrap().layout, Layout::Dynamic);
        same(&empty, &base);
        windows_agrees(&t, &empty, &base);
    }
}

#[test]
fn windows_reads_disks_we_resize_and_compact() {
    let t = Temp::new("resize");
    for (format, kind, ext) in KINDS {
        for layout in [Layout::Fixed, Layout::Dynamic] {
            let (raw, d) = (t.at(&format!("{layout:?}-{ext}.img")), t.at(&format!("{layout:?}.{ext}")));
            File::create(&raw).unwrap().set_len(SIZE).unwrap();
            if layout == Layout::Dynamic {
                windows_makes(kind, &d, SIZE, None, None);
            } else {
                make(&d, format, layout, None);
            }
            change(&raw, &d, 7, &[0, 50 << 20]);
            // An odd size, then one that needs a larger table.
            for size in [SIZE + 3 * 512, if layout == Layout::Fixed { 150 << 20 } else { 300 << 30 }] {
                quiet(|p| disk::resize(&d, size, p)).unwrap();
                assert_eq!(disk::inspect(&d).unwrap().virtual_size, size);
            }
            // Something at the very end has to stop the shrinking.
            let size = disk::inspect(&d).unwrap().virtual_size;
            let mut w = Writer::open(&d).unwrap();
            w.write_at(size - 512, &[9; 512]).unwrap();
            w.finish().unwrap();
            assert_eq!(quiet(|p| disk::resize(&d, SIZE, p)).unwrap_err().code, "in_use");
            let mut w = Writer::open(&d).unwrap();
            w.write_at(size - 512, &[0; 512]).unwrap();
            w.finish().unwrap();
            quiet(|p| disk::resize(&d, SIZE, p)).unwrap();
            windows_agrees(&t, &raw, &d);
            same(&raw, &d);
        }
    }
    let d = t.at("Dynamic.vhdx");
    let raw = t.at("Dynamic-vhdx.img");
    // Zeros over old data free their blocks.
    let mut w = Writer::open(&d).unwrap();
    w.write_at(50 << 20, &[0; 1536]).unwrap();
    w.finish().unwrap();
    let mut f = File::options().write(true).open(&raw).unwrap();
    f.seek(SeekFrom::Start(50 << 20)).unwrap();
    f.write_all(&[0; 1536]).unwrap();
    assert!(quiet(|p| disk::compact(&d, p)).unwrap() >= 2 << 20);
    windows_agrees(&t, &raw, &d);
}

#[test]
fn differencing_disks_can_be_reconnected() {
    let t = Temp::new("reconnect");
    for (format, _, ext) in KINDS {
        let (raw, base, child) = (t.at(&format!("{ext}.img")), t.at(&format!("base.{ext}")), t.at(&format!("child.{ext}")));
        sample(&raw);
        convert(&raw, &base, format);
        make(&child, format, Layout::Differencing, Some(base.clone()));
        std::fs::create_dir_all(t.at("else where")).unwrap();
        let moved = t.at("else where").join(format!("renamed.{ext}"));
        std::fs::rename(&base, &moved).unwrap();
        assert_eq!(disk::open(&child).err().unwrap().code, "parent_missing");
        disk::reconnect(&child, &moved, false).unwrap();
        same(&raw, &child);
        windows_agrees(&t, &raw, &child);
        // A parent that changed since does not fit, unless the user insists.
        change(&raw, &moved, 50, &[4096]);
        assert_eq!(disk::open(&child).err().unwrap().code, "parent_mismatch");
        assert_eq!(disk::reconnect(&child, &moved, false).unwrap_err().code, "parent_mismatch");
        disk::reconnect(&child, &moved, true).unwrap();
        windows_agrees(&t, &raw, &child);
        assert!(disk::reconnect(&child, &child, true).is_err());
    }
}

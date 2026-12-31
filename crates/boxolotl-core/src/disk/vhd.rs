//! The older Hyper-V format (VHD): fixed, dynamic and differencing.
//! All numbers in the file are big-endian.

use super::{BlockSource, Layout, MIB, Mergeable, ParentPaths, Progress, is_zero, read_exact_at, runs};
use crate::{Error, Result};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use uuid::Uuid;

pub const MAX_SIZE: u64 = 2040 << 30;
const NONE: u32 = u32::MAX;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

/// One's complement of the byte sum, leaving out the checksum field itself.
fn checksum(b: &[u8], field: usize) -> u32 {
    !b.iter()
        .enumerate()
        .filter(|(i, _)| !(field..field + 4).contains(i))
        .fold(0u32, |s, (_, &x)| s.wrapping_add(u32::from(x)))
}

fn read_footer(f: &mut File) -> Result<[u8; 512]> {
    let len = f.metadata()?.len();
    let mut b = [0u8; 512];
    let mut places = vec![0];
    if len >= 512 {
        places.insert(0, len - 512);
    }
    for at in places {
        if at + 512 <= len {
            read_exact_at(f, at, &mut b)?;
            if &b[..8] == b"conectix" && be32(&b, 64) == checksum(&b, 64) {
                return Ok(b);
            }
        }
    }
    Err(Error::corrupt("The VHD's footer is damaged."))
}

/// The identifier a differencing disk uses to recognise its parent.
pub fn unique_id(path: &Path) -> Result<Uuid> {
    let b = read_footer(&mut File::open(path)?)?;
    Ok(Uuid::from_bytes(b[68..84].try_into().unwrap()))
}

pub struct VhdDisk {
    f: File,
    size: u64,
    layout: Layout,
    block: u64,
    bitmap: u64,
    table: Vec<u32>,
    parent_paths: Vec<String>,
    parent: Option<Box<dyn BlockSource>>,
    footer: [u8; 512],
    header: Vec<u8>,
}

impl VhdDisk {
    pub fn new(mut f: File) -> Result<Self> {
        let b = read_footer(&mut f)?;
        let size = be64(&b, 48);
        let layout = match be32(&b, 60) {
            2 => Layout::Fixed,
            3 => Layout::Dynamic,
            4 => Layout::Differencing,
            t => return Err(Error::unsupported(format!("Unknown VHD type {t}."))),
        };
        if size == 0 || size > MAX_SIZE || !size.is_multiple_of(512) {
            return Err(Error::corrupt("The VHD states an impossible size."));
        }
        let mut d = Self {
            f,
            size,
            layout,
            block: 0,
            bitmap: 0,
            table: Vec::new(),
            parent_paths: Vec::new(),
            parent: None,
            footer: b,
            header: Vec::new(),
        };
        if layout == Layout::Fixed {
            if d.f.metadata()?.len() < size {
                return Err(Error::corrupt("The VHD is shorter than the disk it describes."));
            }
            return Ok(d);
        }
        let mut h = vec![0u8; 1024];
        read_exact_at(&mut d.f, be64(&b, 16), &mut h)?;
        if &h[..8] != b"cxsparse" || be32(&h, 36) != checksum(&h, 36) {
            return Err(Error::corrupt("The VHD's dynamic header is damaged."));
        }
        d.block = u64::from(be32(&h, 32));
        if !d.block.is_power_of_two() || !(512..=256 << 20).contains(&d.block) {
            return Err(Error::corrupt("The VHD states an impossible block size."));
        }
        d.bitmap = (d.block / 512).div_ceil(8).next_multiple_of(512);
        let entries = size.div_ceil(d.block);
        if entries > u64::from(be32(&h, 28)) {
            return Err(Error::corrupt("The VHD's block table is too small."));
        }
        let mut raw = vec![0u8; entries as usize * 4];
        read_exact_at(&mut d.f, be64(&h, 16), &mut raw)?;
        d.table = raw.as_chunks::<4>().0.iter().map(|c| be32(c, 0)).collect();
        if layout == Layout::Differencing {
            d.parent_paths = d.read_parent_paths(&h)?;
        }
        d.header = h;
        Ok(d)
    }

    /// The locators come first, because the header only has the file's name.
    fn read_parent_paths(&mut self, h: &[u8]) -> Result<Vec<String>> {
        let mut all = Vec::new();
        for code in [b"W2ru", b"W2ku"] {
            for e in h[576..768].as_chunks::<24>().0.iter().filter(|e| &e[..4] == code) {
                let len = be32(e, 8).min(65_536) as usize;
                let mut b = vec![0u8; len];
                read_exact_at(&mut self.f, be64(e, 16), &mut b)?;
                let wide: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                all.push(String::from_utf16_lossy(&wide).trim_end_matches('\0').to_owned());
            }
        }
        let name: Vec<u16> = h[64..576].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).take_while(|&c| c != 0).collect();
        all.push(String::from_utf16_lossy(&name));
        Ok(all)
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn block_size(&self) -> Option<u32> {
        (self.layout != Layout::Fixed).then_some(self.block as u32)
    }
    pub fn parent_paths(&self) -> &[String] {
        &self.parent_paths
    }
    pub fn parent_id(&self) -> Uuid {
        self.header.get(40..56).map_or(Uuid::nil(), |b| Uuid::from_bytes(b.try_into().unwrap()))
    }
    pub fn unique_id(&self) -> Uuid {
        Uuid::from_bytes(self.footer[68..84].try_into().unwrap())
    }
    pub fn set_parent(&mut self, p: Box<dyn BlockSource>) {
        self.parent = Some(p);
    }

    fn read_parent(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        match &mut self.parent {
            Some(p) if offset < p.size() => {
                let n = (p.size() - offset).min(buf.len() as u64) as usize;
                p.read_at(offset, &mut buf[..n])
            }
            Some(_) => Ok(()),
            None if self.layout == Layout::Differencing => {
                Err(Error::new("parent_missing", "The parent of this differencing disk is not open."))
            }
            None => Ok(()),
        }
    }
}

impl BlockSource for VhdDisk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if self.layout == Layout::Fixed {
            return read_exact_at(&mut self.f, offset, buf);
        }
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let inside = at % self.block;
            let n = (self.block - inside).min((buf.len() - done) as u64) as usize;
            let part = &mut buf[done..done + n];
            let entry = self.table[(at / self.block) as usize];
            if entry == NONE {
                self.read_parent(at, part)?;
            } else {
                let base = u64::from(entry) * 512;
                if self.layout == Layout::Differencing {
                    // Sectors this disk never wrote still come from the parent.
                    let mut map = vec![0u8; self.bitmap as usize];
                    read_exact_at(&mut self.f, base, &mut map)?;
                    let mut tmp = vec![0u8; n];
                    read_exact_at(&mut self.f, base + self.bitmap + inside, &mut tmp)?;
                    self.read_parent(at, part)?;
                    super::vhdx::overlay(part, &tmp, inside, 512, |s| bit(&map, s));
                } else {
                    read_exact_at(&mut self.f, base + self.bitmap + inside, part)?;
                }
            }
            done += n;
        }
        Ok(())
    }

    fn next_data(&mut self, offset: u64) -> Result<Option<u64>> {
        if offset >= self.size {
            return Ok(None);
        }
        if self.layout != Layout::Dynamic {
            return Ok(Some(offset));
        }
        let first = (offset / self.block) as usize;
        Ok(self.table[first..]
            .iter()
            .position(|&e| e != NONE)
            .map(|i| ((first + i) as u64 * self.block).max(offset)))
    }
}

/// Sectors of a block are marked from the highest bit down.
fn bit(map: &[u8], s: u64) -> bool {
    map[(s / 8) as usize] & (0x80 >> (s % 8)) != 0
}

fn seal(b: &mut [u8], field: usize) {
    let sum = checksum(b, field);
    b[field..field + 4].copy_from_slice(&sum.to_be_bytes());
}

fn put(f: &mut File, at: u64, b: &[u8]) -> Result<()> {
    f.seek(SeekFrom::Start(at))?;
    f.write_all(b)?;
    Ok(())
}

/// Seconds since 2000-01-01, as VHD files count time.
pub(super) fn stamp(ms: u64) -> u32 {
    (ms / 1000).saturating_sub(946_684_800) as u32
}

/// The 512 bytes that end every VHD, and begin all but fixed ones.
pub fn footer(size: u64, layout: Layout, id: Uuid) -> [u8; 512] {
    let mut b = [0u8; 512];
    b[..8].copy_from_slice(b"conectix");
    b[8..12].copy_from_slice(&2u32.to_be_bytes());
    b[12..16].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    let header = if layout == Layout::Fixed { u64::MAX } else { 512 };
    b[16..24].copy_from_slice(&header.to_be_bytes());
    b[24..28].copy_from_slice(&stamp(crate::now_ms()).to_be_bytes());
    b[28..32].copy_from_slice(b"boxo");
    b[32..36].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    b[36..40].copy_from_slice(b"Wi2k");
    b[40..48].copy_from_slice(&size.to_be_bytes());
    let kind: u32 = match layout {
        Layout::Fixed => 2,
        Layout::Dynamic => 3,
        Layout::Differencing => 4,
    };
    b[60..64].copy_from_slice(&kind.to_be_bytes());
    b[68..84].copy_from_slice(id.as_bytes());
    set_size(&mut b, size);
    b
}

fn set_size(b: &mut [u8; 512], size: u64) {
    b[48..56].copy_from_slice(&size.to_be_bytes());
    let (c, h, s) = geometry(size / 512);
    b[56..58].copy_from_slice(&c.to_be_bytes());
    b[58] = h;
    b[59] = s;
    seal(b, 64);
}

/// Cylinders, heads and sectors, as the VHD specification computes them.
fn geometry(sectors: u64) -> (u16, u8, u8) {
    let total = sectors.min(65535 * 16 * 255);
    let (spt, heads, cth);
    if total >= 65535 * 16 * 63 {
        (spt, heads, cth) = (255, 16, total / 255);
    } else {
        let mut s = 17;
        let mut c = total / s;
        let mut h = c.div_ceil(1024).max(4);
        if c >= h * 1024 || h > 16 {
            s = 31;
            h = 16;
            c = total / s;
        }
        if c >= h * 1024 {
            s = 63;
            h = 16;
            c = total / s;
        }
        (spt, heads, cth) = (s, h, c);
    }
    ((cth / heads) as u16, heads as u8, spt as u8)
}

/// The disk below a differencing one.
pub(super) struct Parent {
    pub id: Uuid,
    /// When the parent's file changed last, from [`stamp`].
    pub stamp: u32,
    pub name: String,
    pub paths: ParentPaths,
}

const BLOCK: u64 = 2 * MIB;

/// Fills in the parent's part of the header. Returns the texts it points to
/// and where they belong.
fn describe_parent(h: &mut [u8], p: &Parent, mut at: u64) -> Vec<(u64, Vec<u8>)> {
    h[40..56].copy_from_slice(p.id.as_bytes());
    h[56..60].copy_from_slice(&p.stamp.to_be_bytes());
    h[64..768].fill(0);
    for (d, c) in h[64..574].as_chunks_mut::<2>().0.iter_mut().zip(p.name.encode_utf16()) {
        *d = c.to_be_bytes();
    }
    let mut texts = Vec::new();
    let paths = [(b"W2ku", &p.paths.absolute), (b"W2ru", &p.paths.relative)];
    for (i, (code, path)) in paths.into_iter().filter_map(|(c, p)| Some((c, p.as_ref()?))).enumerate() {
        let text: Vec<u8> = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let room = (text.len() as u64).next_multiple_of(512);
        let e = &mut h[576 + i * 24..600 + i * 24];
        e[..4].copy_from_slice(code);
        e[4..8].copy_from_slice(&(room as u32).to_be_bytes());
        e[8..12].copy_from_slice(&(text.len() as u32).to_be_bytes());
        e[16..24].copy_from_slice(&at.to_be_bytes());
        texts.push((at, text));
        at += room;
    }
    texts
}

/// Writes a complete dynamic or differencing file. `fill` is asked for the
/// blocks in order, puts sector map and data into the buffer, and says whether
/// the file needs the block at all.
pub(super) fn write(
    size: u64,
    id: Uuid,
    parent: Option<&Parent>,
    mut f: File,
    fill: &mut dyn FnMut(u64, &mut [u8]) -> Result<bool>,
    progress: &mut Progress,
) -> Result<()> {
    let blocks = size.div_ceil(BLOCK);
    let table_len = (blocks * 4).next_multiple_of(512);
    let foot = footer(size, if parent.is_some() { Layout::Differencing } else { Layout::Dynamic }, id);
    let mut h = vec![0u8; 1024];
    h[..8].copy_from_slice(b"cxsparse");
    h[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
    h[16..24].copy_from_slice(&1536u64.to_be_bytes());
    h[24..28].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    h[28..32].copy_from_slice(&(blocks as u32).to_be_bytes());
    h[32..36].copy_from_slice(&(BLOCK as u32).to_be_bytes());
    let mut end = 1536 + table_len;
    if let Some(p) = parent {
        for (at, text) in describe_parent(&mut h, p, end) {
            put(&mut f, at, &text)?;
            end = at + (text.len() as u64).next_multiple_of(512);
        }
    }
    seal(&mut h, 36);

    let mut table = vec![0xffu8; table_len as usize];
    let mut buf = vec![0u8; 512 + BLOCK as usize];
    for b in 0..blocks {
        if fill(b, &mut buf)? {
            // The data after the map starts at a whole 4 KB.
            let at = (end + 512).next_multiple_of(4096) - 512;
            put(&mut f, at, &buf)?;
            table[b as usize * 4..b as usize * 4 + 4].copy_from_slice(&((at / 512) as u32).to_be_bytes());
            end = at + buf.len() as u64;
        }
        progress.step(((b + 1) * BLOCK).min(size), size)?;
    }
    f.set_len(end)?;
    put(&mut f, end, &foot)?;
    put(&mut f, 1536, &table)?;
    put(&mut f, 512, &h)?;
    put(&mut f, 0, &foot)?;
    f.sync_all()?;
    Ok(())
}

/// Writes the contents of `src` as a dynamic VHD.
pub(super) fn write_from(src: &mut dyn BlockSource, f: File, progress: &mut Progress) -> Result<()> {
    let size = src.size().next_multiple_of(512);
    let mut next = src.next_data(0)?;
    write(
        size,
        Uuid::new_v4(),
        None,
        f,
        &mut |b, buf| {
            let at = b * BLOCK;
            if next.is_none_or(|n| n >= at + BLOCK) {
                return Ok(false);
            }
            buf[..512].fill(0xff);
            buf[512..].fill(0);
            let n = src.size().saturating_sub(at).min(BLOCK) as usize;
            src.read_at(at, &mut buf[512..512 + n])?;
            next = src.next_data(at + BLOCK)?;
            Ok(!is_zero(&buf[512..]))
        },
        progress,
    )
}

// ---- Changing a file that exists --------------------------------------------

impl VhdDisk {
    /// Writes the same disk into a new file without the blocks it no longer
    /// needs. A smaller `size` cuts off the end.
    pub(super) fn rebuild(&mut self, size: u64, parent: Option<&Parent>, f: File, progress: &mut Progress) -> Result<()> {
        if self.block != BLOCK {
            return Err(Error::unsupported("This VHD uses an unusual block size. Convert it to VHDX instead."));
        }
        let id = if size == self.size { self.unique_id() } else { Uuid::new_v4() };
        let differencing = self.layout == Layout::Differencing;
        write(
            size,
            id,
            parent,
            f,
            &mut |b, buf| {
                let entry = self.table[b as usize];
                if entry == NONE {
                    return Ok(false);
                }
                read_exact_at(&mut self.f, u64::from(entry) * 512, buf)?;
                buf[512 + (size - b * BLOCK).min(BLOCK) as usize..].fill(0);
                Ok(!is_zero(&buf[if differencing { 0..512 } else { 512..buf.len() }]))
            },
            progress,
        )
    }

    /// Where the copy of the footer at the end of the file begins.
    fn data_end(&self) -> Result<u64> {
        let len = self.f.metadata()?.len();
        Ok(len.saturating_sub(512).next_multiple_of(512))
    }

    /// Changes the size in place. The order of the steps keeps the file
    /// readable at every moment. Only fixed disks can become smaller this way.
    pub fn resize(&mut self, size: u64, progress: &mut Progress) -> Result<()> {
        if size > MAX_SIZE {
            return Err(Error::invalid("A VHD can be 2040 GB at most. Convert it to VHDX first."));
        }
        let old = self.size;
        let id = Uuid::new_v4();
        self.footer[68..84].copy_from_slice(id.as_bytes());
        set_size(&mut self.footer, size);
        self.size = size;
        if self.layout == Layout::Fixed {
            if size > old {
                // Reserve the space, as a fixed disk promises.
                let zeros = vec![0u8; MIB as usize];
                let mut at = old + 512;
                while at < size {
                    let n = (size - at).min(MIB);
                    put(&mut self.f, at, &zeros[..n as usize])?;
                    at += n;
                    progress.step(at - old, size - old)?;
                }
            }
            put(&mut self.f, size, &self.footer)?;
            self.f.sync_all()?;
            if size > old {
                put(&mut self.f, old, &[0u8; 512][..(size - old).min(512) as usize])?;
            }
            self.f.set_len(size + 512)?;
            self.f.sync_all()?;
            return progress.step(1, 1);
        }
        let blocks = size.div_ceil(self.block);
        if blocks > u64::from(be32(&self.header, 28)) {
            let at = self.data_end()?;
            let len = (blocks * 4).next_multiple_of(512);
            self.table.resize(blocks as usize, NONE);
            let mut raw = vec![0xffu8; len as usize];
            for (d, e) in raw.as_chunks_mut::<4>().0.iter_mut().zip(&self.table) {
                *d = e.to_be_bytes();
            }
            // The first copy of the footer still describes the old size.
            let before = read_first_footer(&mut self.f)?;
            put(&mut self.f, at, &raw)?;
            put(&mut self.f, at + len, &before)?;
            self.f.sync_all()?;
            self.header[16..24].copy_from_slice(&at.to_be_bytes());
            self.header[28..32].copy_from_slice(&(blocks as u32).to_be_bytes());
            seal(&mut self.header, 36);
            put(&mut self.f, 512, &self.header)?;
            self.f.sync_all()?;
        }
        let end = self.data_end()?;
        put(&mut self.f, 0, &self.footer)?;
        self.f.sync_all()?;
        put(&mut self.f, end, &self.footer)?;
        self.f.sync_all()?;
        progress.step(1, 1)
    }

    /// Points a differencing disk at another parent.
    pub(super) fn set_locator(&mut self, p: &Parent) -> Result<()> {
        let end = self.data_end()?;
        let mut after = end;
        for (at, text) in describe_parent(&mut self.header, p, end) {
            let mut text = text;
            text.resize(text.len().next_multiple_of(512), 0);
            put(&mut self.f, at, &text)?;
            after = at + text.len() as u64;
        }
        put(&mut self.f, after, &self.footer)?;
        self.f.sync_all()?;
        seal(&mut self.header, 36);
        put(&mut self.f, 512, &self.header)?;
        self.f.sync_all()?;
        Ok(())
    }
}

fn read_first_footer(f: &mut File) -> Result<[u8; 512]> {
    let mut b = [0u8; 512];
    read_exact_at(f, 0, &mut b)?;
    Ok(b)
}

impl Mergeable for VhdDisk {
    fn each_own(&mut self, progress: &mut Progress, take: &mut dyn FnMut(u64, &[u8]) -> Result<()>) -> Result<()> {
        let mut buf = vec![0u8; (self.bitmap + self.block) as usize];
        for b in 0..self.table.len() {
            let at = b as u64 * self.block;
            progress.step(at, self.size)?;
            if self.table[b] == NONE {
                continue;
            }
            read_exact_at(&mut self.f, u64::from(self.table[b]) * 512, &mut buf)?;
            let (map, data) = buf.split_at(self.bitmap as usize);
            for (from, to) in runs((self.size - at).min(self.block) / 512, |s| bit(map, s)) {
                take(at + from * 512, &data[from as usize * 512..to as usize * 512])?;
            }
        }
        progress.step(self.size, self.size)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        if self.layout == Layout::Fixed {
            return put(&mut self.f, offset, data);
        }
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let (block, inside) = ((at / self.block) as usize, at % self.block);
            let n = (self.block - inside).min((data.len() - done) as u64) as usize;
            let part = &data[done..done + n];
            done += n;
            if self.table[block] == NONE {
                if self.layout == Layout::Dynamic && is_zero(part) {
                    continue;
                }
                // The new block takes the place of the footer, which moves on.
                // Cutting the file first makes sure that all of it is zeros.
                let end = self.data_end()?;
                let at = (end + self.bitmap).next_multiple_of(4096) - self.bitmap;
                let after = at + self.bitmap + self.block;
                self.f.set_len(end)?;
                self.f.set_len(after)?;
                put(&mut self.f, after, &self.footer)?;
                self.table[block] = (at / 512) as u32;
            }
            let base = u64::from(self.table[block]) * 512;
            let mut map = vec![0u8; self.bitmap as usize];
            read_exact_at(&mut self.f, base, &mut map)?;
            for s in inside / 512..(inside + n as u64) / 512 {
                map[(s / 8) as usize] |= 0x80 >> (s % 8);
            }
            put(&mut self.f, base, &map)?;
            put(&mut self.f, base + self.bitmap + inside, part)?;
        }
        Ok(())
    }

    fn finish(&mut self, id: Uuid) -> Result<()> {
        self.footer[68..84].copy_from_slice(id.as_bytes());
        seal(&mut self.footer, 64);
        if self.layout == Layout::Fixed {
            put(&mut self.f, self.size, &self.footer)?;
        } else {
            let raw: Vec<u8> = self.table.iter().flat_map(|e| e.to_be_bytes()).collect();
            put(&mut self.f, be64(&self.header, 16), &raw)?;
            let end = self.data_end()?;
            put(&mut self.f, end, &self.footer)?;
            put(&mut self.f, 0, &self.footer)?;
        }
        self.f.sync_all()?;
        Ok(())
    }
}

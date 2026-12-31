//! Hyper-V's current disk format (VHDX), following the MS-VHDX specification.
//! All numbers in the file are little-endian.

use super::{BlockSource, Layout, MAX_DISK, MIB, Mergeable, ParentPaths, Progress, is_zero, read_exact_at, runs};
use crate::{Error, Result};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use uuid::{Uuid, uuid};

const BAT: Uuid = uuid!("2DC27766-F623-4200-9D64-115E9BFD4A08");
const METADATA: Uuid = uuid!("8B7CA206-4790-4B9A-B8FE-575F050F886E");
const FILE_PARAMETERS: Uuid = uuid!("CAA16737-FA36-4D43-B3B6-33F0AA44E76B");
const DISK_SIZE: Uuid = uuid!("2FA54224-CD1B-4876-B211-5DBED83BF4B8");
const DISK_ID: Uuid = uuid!("BECA12AB-B2E6-4523-93EF-C309E000C746");
const LOGICAL_SECTOR: Uuid = uuid!("8141BF1D-A96F-4709-BA47-F233A8FAAB5F");
const PHYSICAL_SECTOR: Uuid = uuid!("CDA348C7-445D-4471-9CC9-E9885251C556");
const PARENT_LOCATOR: Uuid = uuid!("A8D35F2D-B30B-454D-ABF7-D3D84834AB0C");

const NOT_PRESENT: u64 = 0;
const ZERO: u64 = 2;
const FULLY_PRESENT: u64 = 6;
const PARTIALLY_PRESENT: u64 = 7;

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn guid(b: &[u8], o: usize) -> Uuid {
    Uuid::from_bytes_le(b[o..o + 16].try_into().unwrap())
}

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// CRC-32C of a structure whose own checksum sits at bytes 4..8 and counts as zero.
fn crc32c(b: &[u8]) -> u32 {
    !b.iter().enumerate().fold(!0u32, |c, (i, &x)| {
        let x = if (4..8).contains(&i) { 0 } else { x };
        CRC_TABLE[((c ^ u32::from(x)) & 0xff) as usize] ^ (c >> 8)
    })
}

/// Copies the sectors of `new` that `present` selects over `base`.
/// `inside` is the offset of both buffers within their block.
pub(super) fn overlay(base: &mut [u8], new: &[u8], inside: u64, sector: u64, present: impl Fn(u64) -> bool) {
    let mut i = 0;
    while i < base.len() {
        let at = inside + i as u64;
        let n = ((sector - at % sector) as usize).min(base.len() - i);
        if present(at / sector) {
            base[i..i + n].copy_from_slice(&new[i..i + n]);
        }
        i += n;
    }
}

const HEADERS: [u64; 2] = [64 << 10, 128 << 10];
const REGIONS: [u64; 2] = [192 << 10, 256 << 10];

/// The newest whole header and where it is.
fn read_header(f: &mut File) -> Result<(u64, Vec<u8>)> {
    let mut best: Option<(u64, Vec<u8>)> = None;
    for at in HEADERS {
        let mut b = vec![0u8; 4096];
        if read_exact_at(f, at, &mut b).is_err() || &b[..4] != b"head" || le32(&b, 4) != crc32c(&b) {
            continue;
        }
        if le16(&b, 66) != 1 {
            return Err(Error::unsupported("This VHDX uses a newer version of the format."));
        }
        if best.as_ref().is_none_or(|(_, x)| le64(&b, 8) > le64(x, 8)) {
            best = Some((at, b));
        }
    }
    best.ok_or_else(|| Error::corrupt("Both headers of the VHDX are damaged."))
}

/// The identifier a differencing disk uses to recognise its parent.
pub fn data_write_id(path: &Path) -> Result<Uuid> {
    Ok(guid(&read_header(&mut File::open(path)?)?.1, 32))
}

pub struct VhdxDisk {
    f: File,
    size: u64,
    block: u64,
    logical: u32,
    physical: u32,
    layout: Layout,
    chunk_ratio: u64,
    bat: Vec<u64>,
    locator: Locator,
    parent: Option<Box<dyn BlockSource>>,
    /// The sector bitmap used last.
    bitmap: Option<Bitmap>,
    disk_id: Uuid,
    header: Vec<u8>,
    header_at: u64,
    bat_at: u64,
    bat_len: u64,
    meta_at: u64,
    meta_len: u64,
    /// Where the file states the size of the disk.
    size_at: u64,
}

/// Which sectors of one chunk are in a differencing disk itself.
struct Bitmap {
    chunk: u64,
    bits: Vec<u8>,
    changed: bool,
}

impl VhdxDisk {
    pub fn new(mut f: File) -> Result<Self> {
        let (header_at, header) = read_header(&mut f)?;
        if !guid(&header, 48).is_nil() {
            return Err(Error::new(
                "dirty",
                "This VHDX was not closed cleanly. Attach it in Windows once and detach it, then try again.",
            ));
        }
        let len = f.metadata()?.len();
        let (bat_at, bat_len, meta_at, meta_len) = read_regions(&mut f)?;
        for (at, n) in [(bat_at, bat_len), (meta_at, meta_len)] {
            if at < MIB || at.checked_add(n).is_none_or(|e| e > len) {
                return Err(Error::corrupt("The VHDX points outside its own file."));
            }
        }

        let mut table = vec![0u8; 64 << 10];
        read_exact_at(&mut f, meta_at, &mut table)?;
        if &table[..8] != b"metadata" {
            return Err(Error::corrupt("The VHDX's metadata is damaged."));
        }
        let mut item = |id: Uuid| -> Result<Option<(u64, Vec<u8>)>> {
            for e in table[32..].as_chunks::<32>().0.iter().take(usize::from(le16(&table, 10)).min(2047)) {
                if guid(e, 0) == id && le32(e, 24) & 1 == 0 {
                    let (o, n) = (u64::from(le32(e, 16)), u64::from(le32(e, 20)));
                    if n > MIB || o + n > meta_len {
                        return Err(Error::corrupt("The VHDX's metadata is damaged."));
                    }
                    let mut v = vec![0u8; n as usize];
                    read_exact_at(&mut f, meta_at + o, &mut v)?;
                    return Ok(Some((meta_at + o, v)));
                }
            }
            Ok(None)
        };
        let mut need = |id: Uuid, n: usize| -> Result<(u64, Vec<u8>)> {
            item(id)?.filter(|v| v.1.len() >= n).ok_or_else(|| Error::corrupt("The VHDX's metadata is incomplete."))
        };
        let params = need(FILE_PARAMETERS, 8)?.1;
        let (size_at, size) = need(DISK_SIZE, 8).map(|(at, b)| (at, le64(&b, 0)))?;
        let logical = le32(&need(LOGICAL_SECTOR, 4)?.1, 0);
        let physical = le32(&need(PHYSICAL_SECTOR, 4)?.1, 0);
        let disk_id = guid(&need(DISK_ID, 16)?.1, 0);
        let block = u64::from(le32(&params, 0));
        let flags = le32(&params, 4);
        if !block.is_power_of_two()
            || !(MIB..=256 * MIB).contains(&block)
            || !matches!(logical, 512 | 4096)
            || size == 0
            || size > MAX_DISK
            || !size.is_multiple_of(u64::from(logical))
        {
            return Err(Error::corrupt("The VHDX describes an impossible disk."));
        }
        let differencing = flags & 2 != 0;
        let layout = match (differencing, flags & 1 != 0) {
            (true, _) => Layout::Differencing,
            (false, true) => Layout::Fixed,
            (false, false) => Layout::Dynamic,
        };
        let locator = if differencing { read_locator(&need(PARENT_LOCATOR, 20)?.1)? } else { Vec::new() };

        let chunk_ratio = chunk_ratio(logical, block);
        let entries = table_entries(size.div_ceil(block), chunk_ratio, layout);
        if entries * 8 > bat_len {
            return Err(Error::corrupt("The VHDX's block table is too small."));
        }
        let mut raw = vec![0u8; entries as usize * 8];
        read_exact_at(&mut f, bat_at, &mut raw)?;
        let bat = raw.as_chunks::<8>().0.iter().map(|c| le64(c, 0)).collect();
        Ok(Self {
            f,
            size,
            block,
            logical,
            physical,
            layout,
            chunk_ratio,
            bat,
            locator,
            parent: None,
            bitmap: None,
            disk_id,
            header,
            header_at,
            bat_at,
            bat_len,
            meta_at,
            meta_len,
            size_at,
        })
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn block_size(&self) -> u32 {
        self.block as u32
    }
    pub fn logical_sector(&self) -> u32 {
        self.logical
    }
    pub fn physical_sector(&self) -> u32 {
        self.physical
    }
    /// Where the parent may be, the best guess first.
    pub fn parent_paths(&self) -> Vec<String> {
        ["relative_path", "absolute_win32_path", "volume_path"]
            .iter()
            .flat_map(|k| self.locator.iter().filter(move |(x, _)| x == k))
            .map(|(_, v)| v.clone())
            .collect()
    }
    pub fn parent_matches(&self, id: Uuid) -> bool {
        self.locator
            .iter()
            .filter(|(k, _)| k == "parent_linkage" || k == "parent_linkage2")
            .any(|(_, v)| Uuid::parse_str(v.trim_matches(['{', '}'])).is_ok_and(|x| x == id))
    }
    pub fn set_parent(&mut self, p: Box<dyn BlockSource>) {
        self.parent = Some(p);
    }

    fn entry(&self, block: u64) -> (u64, u64) {
        let e = self.bat[(block + block / self.chunk_ratio) as usize];
        (e & 7, e & !(MIB - 1))
    }

    fn read_parent(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        match &mut self.parent {
            Some(p) if offset < p.size() => {
                let n = (p.size() - offset).min(buf.len() as u64) as usize;
                p.read_at(offset, &mut buf[..n])
            }
            Some(_) => Ok(()),
            None => Err(Error::new("parent_missing", "The parent of this differencing disk is not open.")),
        }
    }

    fn load_bitmap(&mut self, chunk: u64) -> Result<()> {
        if self.bitmap.as_ref().is_some_and(|m| m.chunk == chunk) {
            return Ok(());
        }
        self.save_bitmap()?;
        let e = self.bat[(chunk * (self.chunk_ratio + 1) + self.chunk_ratio) as usize];
        if e & 7 != FULLY_PRESENT {
            return Err(Error::corrupt("The VHDX is missing a sector map."));
        }
        let mut b = vec![0u8; MIB as usize];
        read_exact_at(&mut self.f, e & !(MIB - 1), &mut b)?;
        self.bitmap = Some(Bitmap { chunk, bits: b, changed: false });
        Ok(())
    }
}

impl BlockSource for VhdxDisk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let (block, inside) = (at / self.block, at % self.block);
            let n = (self.block - inside).min((buf.len() - done) as u64) as usize;
            let part = &mut buf[done..done + n];
            match self.entry(block) {
                (FULLY_PRESENT, base) => read_exact_at(&mut self.f, base + inside, part)?,
                (PARTIALLY_PRESENT, base) if self.layout == Layout::Differencing => {
                    let chunk = block / self.chunk_ratio;
                    self.load_bitmap(chunk)?;
                    let mut tmp = vec![0u8; n];
                    read_exact_at(&mut self.f, base + inside, &mut tmp)?;
                    self.read_parent(at, part)?;
                    let sector = u64::from(self.logical);
                    let first = block % self.chunk_ratio * (self.block / sector);
                    let map = &self.bitmap.as_ref().unwrap().bits;
                    overlay(part, &tmp, inside, sector, |s| bit(map, first + s));
                }
                (NOT_PRESENT, _) if self.layout == Layout::Differencing => self.read_parent(at, part)?,
                (PARTIALLY_PRESENT.., _) => return Err(Error::corrupt("The VHDX's block table is damaged.")),
                // Not present, undefined, zero and unmapped blocks read as zeros.
                _ => part.fill(0),
            }
            done += n;
        }
        Ok(())
    }

    fn next_data(&mut self, offset: u64) -> Result<Option<u64>> {
        if offset >= self.size {
            return Ok(None);
        }
        if self.layout == Layout::Differencing {
            return Ok(Some(offset));
        }
        let blocks = self.size.div_ceil(self.block);
        Ok((offset / self.block..blocks)
            .find(|&b| self.entry(b).0 == FULLY_PRESENT)
            .map(|b| (b * self.block).max(offset)))
    }
}

fn read_regions(f: &mut File) -> Result<(u64, u64, u64, u64)> {
    for at in REGIONS {
        let mut b = vec![0u8; 64 << 10];
        if read_exact_at(f, at, &mut b).is_err() || &b[..4] != b"regi" || le32(&b, 4) != crc32c(&b) {
            continue;
        }
        let (mut bat, mut meta) = (None, None);
        for e in b[16..].as_chunks::<32>().0.iter().take((le32(&b, 8) as usize).min(2047)) {
            let place = (le64(e, 16), u64::from(le32(e, 24)));
            match guid(e, 0) {
                BAT => bat = Some(place),
                METADATA => meta = Some(place),
                _ if le32(e, 28) & 1 != 0 => {
                    return Err(Error::unsupported("This VHDX needs a feature Boxolotl does not know."));
                }
                _ => {}
            }
        }
        if let (Some(b), Some(m)) = (bat, meta) {
            return Ok((b.0, b.1, m.0, m.1));
        }
    }
    Err(Error::corrupt("The VHDX's region table is damaged."))
}

fn read_locator(b: &[u8]) -> Result<Locator> {
    let bad = || Error::corrupt("The VHDX's parent information is damaged.");
    let text = |o: usize, n: usize| -> Result<String> {
        let s = b.get(o..o + n).ok_or_else(bad)?;
        let u: Vec<u16> = s.as_chunks::<2>().0.iter().map(|c| le16(c, 0)).collect();
        String::from_utf16(&u).map_err(|_| bad())
    };
    let count = usize::from(le16(b, 18));
    (0..count)
        .map(|i| {
            let e = b.get(20 + i * 12..32 + i * 12).ok_or_else(bad)?;
            Ok((
                text(le32(e, 0) as usize, usize::from(le16(e, 8)))?,
                text(le32(e, 4) as usize, usize::from(le16(e, 10)))?,
            ))
        })
        .collect()
}

/// Text pairs that lead a differencing disk to its parent.
type Locator = Vec<(String, String)>;

const LOCATOR_TYPE: Uuid = uuid!("B04AEFB7-D19E-4A81-B789-25B8E9445913");

fn write_locator(items: &[(String, String)]) -> Vec<u8> {
    let mut table = LOCATOR_TYPE.to_bytes_le().to_vec();
    table.extend([0, 0]);
    table.extend((items.len() as u16).to_le_bytes());
    let mut text = Vec::new();
    let first = 20 + items.len() * 12;
    for (k, v) in items {
        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let (k, v) = (wide(k), wide(v));
        let at = first + text.len();
        table.extend((at as u32).to_le_bytes());
        table.extend(((at + k.len()) as u32).to_le_bytes());
        table.extend((k.len() as u16).to_le_bytes());
        table.extend((v.len() as u16).to_le_bytes());
        text.extend(k);
        text.extend(v);
    }
    table.extend(text);
    table
}

/// Describes a parent the way Windows looks for it.
pub(super) fn locator(link: Uuid, paths: &ParentPaths) -> Locator {
    let mut l = vec![("parent_linkage".to_owned(), format!("{{{link}}}"))];
    if let Some(p) = &paths.relative {
        l.push(("relative_path".into(), p.clone()));
    }
    if let Some(p) = &paths.absolute {
        l.push(("absolute_win32_path".into(), p.clone()));
    }
    l
}

fn chunk_ratio(logical: u32, block: u64) -> u64 {
    (u64::from(logical) << 23) / block
}

fn table_entries(blocks: u64, ratio: u64, layout: Layout) -> u64 {
    if layout == Layout::Differencing {
        blocks.div_ceil(ratio) * (ratio + 1)
    } else {
        blocks + (blocks - 1) / ratio
    }
}

/// What a new file should look like.
pub(super) struct Spec {
    pub size: u64,
    pub layout: Layout,
    pub block: u64,
    pub logical: u32,
    pub physical: u32,
    pub disk_id: Uuid,
    pub data_write: Uuid,
    pub locator: Locator,
}

impl Spec {
    pub fn new(size: u64, layout: Layout) -> Self {
        Self {
            size,
            layout,
            // Large blocks keep the table of a huge disk small.
            block: if size > 2048 * super::GIB { 32 * MIB } else { 2 * MIB },
            logical: 512,
            physical: 4096,
            disk_id: Uuid::new_v4(),
            data_write: Uuid::new_v4(),
            locator: Vec::new(),
        }
    }
}

/// Fills one block and its sector bitmap, starting at the given byte.
type Fill<'a> = dyn FnMut(u64, &mut [u8], &mut [u8]) -> Result<Piece> + 'a;

/// One block of a file being written. The contents are in the caller's buffer.
pub(super) enum Piece {
    /// Reads as zeros, or as the parent's contents.
    Absent,
    Zero,
    Full,
    /// Only the sectors marked in the map belong to this file.
    Partial,
}

const LOG_AT: u64 = MIB;
const META_AT: u64 = 2 * MIB;
const BAT_AT: u64 = 3 * MIB;

/// Writes a complete file. `fill` is asked for the blocks in order, and gets
/// the block's buffer and its part of the sector map.
pub(super) fn write(
    s: &Spec,
    mut f: File,
    fill: &mut Fill,
    progress: &mut Progress,
) -> Result<()> {
    let ratio = chunk_ratio(s.logical, s.block);
    let blocks = s.size.div_ceil(s.block);
    let bat_len = (table_entries(blocks, ratio, s.layout) * 8).next_multiple_of(MIB);
    let mut bat = vec![0u8; bat_len as usize];
    let mut set = |slot: u64, entry: u64| {
        bat[slot as usize * 8..slot as usize * 8 + 8].copy_from_slice(&entry.to_le_bytes());
    };
    let mut end = BAT_AT + bat_len;
    let mut buf = vec![0u8; s.block as usize];
    let map_part = (s.block / u64::from(s.logical) / 8) as usize;
    let mut map = vec![0u8; MIB as usize];
    let mut map_used = false;
    for b in 0..blocks {
        let i = (b % ratio) as usize * map_part;
        let entry = match fill(b, &mut buf, &mut map[i..i + map_part])? {
            Piece::Absent => NOT_PRESENT,
            Piece::Zero => ZERO,
            piece => {
                f.seek(SeekFrom::Start(end))?;
                f.write_all(&buf)?;
                end += s.block;
                let partial = matches!(piece, Piece::Partial);
                map_used |= partial;
                (end - s.block) | if partial { PARTIALLY_PRESENT } else { FULLY_PRESENT }
            }
        };
        set(b + b / ratio, entry);
        if b % ratio == ratio - 1 || b == blocks - 1 {
            if map_used {
                f.seek(SeekFrom::Start(end))?;
                f.write_all(&map)?;
                set(b / ratio * (ratio + 1) + ratio, end | FULLY_PRESENT);
                end += MIB;
            }
            map.fill(0);
            map_used = false;
        }
        progress.step(((b + 1) * s.block).min(s.size), s.size)?;
    }
    f.set_len(end)?;
    put(&mut f, BAT_AT, &bat)?;

    // Metadata: a table of items, with the items themselves from 64 KB on.
    let mut meta = vec![0u8; 64 << 10];
    meta[..8].copy_from_slice(b"metadata");
    let mut params = (s.block as u32).to_le_bytes().to_vec();
    params.extend(
        match s.layout {
            Layout::Fixed => 1u32,
            Layout::Dynamic => 0,
            Layout::Differencing => 2,
        }
        .to_le_bytes(),
    );
    // Flags: bit 1 marks facts about the virtual disk, bit 2 required items.
    let mut items: Vec<(Uuid, Vec<u8>, u32)> = vec![
        (FILE_PARAMETERS, params, 4),
        (DISK_SIZE, s.size.to_le_bytes().to_vec(), 6),
        (DISK_ID, s.disk_id.to_bytes_le().to_vec(), 6),
        (LOGICAL_SECTOR, s.logical.to_le_bytes().to_vec(), 6),
        (PHYSICAL_SECTOR, s.physical.to_le_bytes().to_vec(), 6),
    ];
    if s.layout == Layout::Differencing {
        items.push((PARENT_LOCATOR, write_locator(&s.locator), 4));
    }
    meta[10..12].copy_from_slice(&(items.len() as u16).to_le_bytes());
    for (i, (id, data, flags)) in items.iter().enumerate() {
        let at = meta.len();
        let e = &mut meta[32 + i * 32..64 + i * 32];
        e[..16].copy_from_slice(&id.to_bytes_le());
        e[16..20].copy_from_slice(&(at as u32).to_le_bytes());
        e[20..24].copy_from_slice(&(data.len() as u32).to_le_bytes());
        e[24..28].copy_from_slice(&flags.to_le_bytes());
        meta.extend(data);
    }
    put(&mut f, META_AT, &meta)?;

    let mut regions = vec![0u8; 64 << 10];
    regions[..4].copy_from_slice(b"regi");
    regions[8..12].copy_from_slice(&2u32.to_le_bytes());
    for (i, (id, at, len)) in [(BAT, BAT_AT, bat_len), (METADATA, META_AT, MIB)].iter().enumerate() {
        let e = &mut regions[16 + i * 32..48 + i * 32];
        e[..16].copy_from_slice(&id.to_bytes_le());
        e[16..24].copy_from_slice(&at.to_le_bytes());
        e[24..28].copy_from_slice(&(*len as u32).to_le_bytes());
        e[28..32].copy_from_slice(&1u32.to_le_bytes());
    }
    seal(&mut regions);
    put(&mut f, 192 << 10, &regions)?;
    put(&mut f, 256 << 10, &regions)?;

    let file_write = Uuid::new_v4();
    for (i, at) in HEADERS.into_iter().enumerate() {
        let mut h = vec![0u8; 4096];
        h[..4].copy_from_slice(b"head");
        h[8..16].copy_from_slice(&(i as u64 + 1).to_le_bytes());
        h[16..32].copy_from_slice(&file_write.to_bytes_le());
        h[32..48].copy_from_slice(&s.data_write.to_bytes_le());
        h[66..68].copy_from_slice(&1u16.to_le_bytes());
        h[68..72].copy_from_slice(&(MIB as u32).to_le_bytes());
        h[72..80].copy_from_slice(&LOG_AT.to_le_bytes());
        seal(&mut h);
        put(&mut f, at, &h)?;
    }

    let mut id = b"vhdxfile".to_vec();
    id.extend("Boxolotl".encode_utf16().flat_map(u16::to_le_bytes));
    put(&mut f, 0, &id)?;
    f.sync_all()?;
    Ok(())
}

fn put(f: &mut File, at: u64, b: &[u8]) -> Result<()> {
    f.seek(SeekFrom::Start(at))?;
    f.write_all(b)?;
    Ok(())
}

/// Puts the checksum into a header or a region table.
fn seal(b: &mut [u8]) {
    let sum = crc32c(b);
    b[4..8].copy_from_slice(&sum.to_le_bytes());
}

/// Writes the contents of `src` as a VHDX that Hyper-V can open.
pub(super) fn write_from(src: &mut dyn BlockSource, layout: Layout, f: File, progress: &mut Progress) -> Result<()> {
    let s = Spec::new(src.size().next_multiple_of(512), layout);
    let mut next = src.next_data(0)?;
    write(
        &s,
        f,
        &mut |b, buf, _| {
            let at = b * s.block;
            buf.fill(0);
            if next.is_some_and(|n| n < at + s.block) {
                let n = src.size().saturating_sub(at).min(s.block) as usize;
                src.read_at(at, &mut buf[..n])?;
                next = src.next_data(at + s.block)?;
            }
            Ok(if layout == Layout::Fixed || !is_zero(buf) { Piece::Full } else { Piece::Zero })
        },
        progress,
    )
}

// ---- Changing a file that exists --------------------------------------------

impl VhdxDisk {
    pub fn data_write(&self) -> Uuid {
        guid(&self.header, 32)
    }

    fn blocks(&self) -> u64 {
        self.size.div_ceil(self.block)
    }

    /// Writes the same disk into a new file without the blocks it no longer
    /// needs. A smaller `size` cuts off the end.
    pub fn rebuild(&mut self, size: u64, f: File, progress: &mut Progress) -> Result<()> {
        let s = Spec {
            size,
            layout: self.layout,
            block: self.block,
            logical: self.logical,
            physical: self.physical,
            disk_id: self.disk_id,
            // Children recognise this disk by the identifier, so it only stays
            // while the contents do.
            data_write: if size == self.size { self.data_write() } else { Uuid::new_v4() },
            locator: self.locator.clone(),
        };
        let sector = u64::from(self.logical);
        write(
            &s,
            f,
            &mut |b, buf, map| {
                let (state, base) = self.entry(b);
                let mut piece = match state {
                    FULLY_PRESENT => Piece::Full,
                    PARTIALLY_PRESENT => {
                        self.load_bitmap(b / self.chunk_ratio)?;
                        let first = (b % self.chunk_ratio) as usize * map.len();
                        map.copy_from_slice(&self.bitmap.as_ref().unwrap().bits[first..first + map.len()]);
                        Piece::Partial
                    }
                    NOT_PRESENT => Piece::Absent,
                    _ => Piece::Zero,
                };
                if matches!(piece, Piece::Full | Piece::Partial) {
                    read_exact_at(&mut self.f, base, buf)?;
                } else {
                    buf.fill(0);
                }
                let left = (size - b * s.block).min(s.block);
                buf[left as usize..].fill(0);
                match piece {
                    _ if s.layout == Layout::Fixed => piece = Piece::Full,
                    Piece::Full if is_zero(buf) => piece = Piece::Zero,
                    Piece::Partial if is_zero(map) => piece = Piece::Absent,
                    Piece::Partial if (0..left / sector).all(|s| bit(map, s)) => piece = Piece::Full,
                    _ => {}
                }
                Ok(piece)
            },
            progress,
        )
    }

    /// Makes the disk larger in place. The order of the steps keeps the file
    /// readable at every moment, so a power cut cannot damage it.
    pub fn grow(&mut self, size: u64, progress: &mut Progress) -> Result<()> {
        let old = self.blocks();
        let inside = self.size % self.block;
        if inside != 0 && self.entry(old - 1).0 == FULLY_PRESENT {
            // The unused rest of the last block becomes part of the disk.
            let at = self.entry(old - 1).1 + inside;
            put(&mut self.f, at, &vec![0u8; (self.block - inside) as usize])?;
        }
        let blocks = size.div_ceil(self.block);
        let entries = table_entries(blocks, self.chunk_ratio, self.layout);
        self.bat.resize(entries as usize, 0);
        if self.layout == Layout::Fixed {
            let zeros = vec![0u8; self.block as usize];
            for b in old..blocks {
                let at = self.allocate(self.block)?;
                put(&mut self.f, at, &zeros)?;
                self.bat[(b + b / self.chunk_ratio) as usize] = at | FULLY_PRESENT;
                progress.step(b - old, blocks - old)?;
            }
        }
        if entries * 8 > self.bat_len {
            // The table needs more room, so it moves to the end of the file.
            let len = (entries * 8).next_multiple_of(MIB);
            (self.bat_at, self.bat_len) = (self.allocate(len)?, len);
            self.write_table()?;
            self.f.sync_all()?;
            for at in REGIONS {
                let mut r = vec![0u8; 64 << 10];
                read_exact_at(&mut self.f, at, &mut r)?;
                let n = (le32(&r, 8) as usize).min(2047);
                if let Some(e) = r[16..].as_chunks_mut::<32>().0.iter_mut().take(n).find(|e| guid(*e, 0) == BAT) {
                    e[16..24].copy_from_slice(&self.bat_at.to_le_bytes());
                    e[24..28].copy_from_slice(&(len as u32).to_le_bytes());
                }
                seal(&mut r);
                put(&mut self.f, at, &r)?;
                self.f.sync_all()?;
            }
        } else {
            self.write_table()?;
            self.f.sync_all()?;
        }
        put(&mut self.f, self.size_at, &size.to_le_bytes())?;
        self.size = size;
        self.write_headers(Uuid::new_v4())?;
        progress.step(1, 1)
    }

    /// Points a differencing disk at another parent.
    pub fn set_locator(&mut self, items: &Locator) -> Result<()> {
        let data = write_locator(items);
        let mut table = vec![0u8; 64 << 10];
        read_exact_at(&mut self.f, self.meta_at, &mut table)?;
        let n = usize::from(le16(&table, 10)).min(2047);
        let all = &mut table[32..].as_chunks_mut::<32>().0[..n];
        let used = all.iter().map(|e| u64::from(le32(e, 16)) + u64::from(le32(e, 20))).max().unwrap_or(0);
        let e = all
            .iter_mut()
            .find(|e| guid(*e, 0) == PARENT_LOCATOR)
            .ok_or_else(|| Error::invalid("This is not a differencing disk."))?;
        let at = if data.len() as u32 <= le32(e, 20) { u64::from(le32(e, 16)) } else { used.next_multiple_of(8) };
        if at + data.len() as u64 > self.meta_len {
            return Err(Error::corrupt("The VHDX has no room for the parent's location."));
        }
        e[16..20].copy_from_slice(&(at as u32).to_le_bytes());
        e[20..24].copy_from_slice(&(data.len() as u32).to_le_bytes());
        put(&mut self.f, self.meta_at + at, &data)?;
        self.f.sync_all()?;
        put(&mut self.f, self.meta_at, &table)?;
        self.write_headers(self.data_write())
    }

    /// New space at the end of the file. It reads as zeros.
    fn allocate(&mut self, len: u64) -> Result<u64> {
        let at = self.f.metadata()?.len().next_multiple_of(MIB);
        self.f.set_len(at + len)?;
        Ok(at)
    }

    fn write_table(&mut self) -> Result<()> {
        let b: Vec<u8> = self.bat.iter().flat_map(|e| e.to_le_bytes()).collect();
        put(&mut self.f, self.bat_at, &b)
    }

    /// Writes both headers, one after the other, so one is always whole.
    fn write_headers(&mut self, data_write: Uuid) -> Result<()> {
        self.f.sync_all()?;
        self.header[16..32].copy_from_slice(&Uuid::new_v4().to_bytes_le());
        self.header[32..48].copy_from_slice(&data_write.to_bytes_le());
        let first = usize::from(self.header_at == HEADERS[0]);
        for i in [first, 1 - first] {
            let next = le64(&self.header, 8) + 1;
            self.header[8..16].copy_from_slice(&next.to_le_bytes());
            seal(&mut self.header);
            put(&mut self.f, HEADERS[i], &self.header)?;
            self.f.sync_all()?;
            self.header_at = HEADERS[i];
        }
        Ok(())
    }

    fn save_bitmap(&mut self) -> Result<()> {
        if let Some(m) = self.bitmap.as_mut().filter(|m| m.changed) {
            m.changed = false;
            let at = self.bat[(m.chunk * (self.chunk_ratio + 1) + self.chunk_ratio) as usize] & !(MIB - 1);
            put(&mut self.f, at, &m.bits)?;
        }
        Ok(())
    }
}

impl Mergeable for VhdxDisk {
    fn each_own(&mut self, progress: &mut Progress, take: &mut dyn FnMut(u64, &[u8]) -> Result<()>) -> Result<()> {
        let sector = u64::from(self.logical);
        let mut buf = vec![0u8; self.block as usize];
        for b in 0..self.blocks() {
            let at = b * self.block;
            progress.step(at, self.size)?;
            let n = (self.size - at).min(self.block);
            match self.entry(b) {
                (NOT_PRESENT, _) => {}
                (FULLY_PRESENT, base) => {
                    read_exact_at(&mut self.f, base, &mut buf)?;
                    take(at, &buf[..n as usize])?;
                }
                (PARTIALLY_PRESENT, base) => {
                    self.load_bitmap(b / self.chunk_ratio)?;
                    read_exact_at(&mut self.f, base, &mut buf)?;
                    let first = b % self.chunk_ratio * (self.block / sector);
                    let bits = &self.bitmap.as_ref().unwrap().bits;
                    for (from, to) in runs(n / sector, |s| bit(bits, first + s)) {
                        let (from, to) = (from * sector, to * sector);
                        take(at + from, &buf[from as usize..to as usize])?;
                    }
                }
                _ => {
                    buf.fill(0);
                    take(at, &buf[..n as usize])?;
                }
            }
        }
        progress.step(self.size, self.size)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let differencing = self.layout == Layout::Differencing;
        let sector = u64::from(self.logical);
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let (block, inside) = (at / self.block, at % self.block);
            let n = (self.block - inside).min((data.len() - done) as u64) as usize;
            let part = &data[done..done + n];
            done += n;
            let (state, mut base) = self.entry(block);
            if !matches!(state, FULLY_PRESENT | PARTIALLY_PRESENT) {
                if !differencing && is_zero(part) {
                    continue;
                }
                base = self.allocate(self.block)?;
                let state = if differencing && state == NOT_PRESENT { PARTIALLY_PRESENT } else { FULLY_PRESENT };
                self.bat[(block + block / self.chunk_ratio) as usize] = base | state;
            }
            put(&mut self.f, base + inside, part)?;
            if self.entry(block).0 == PARTIALLY_PRESENT {
                let chunk = block / self.chunk_ratio;
                let slot = (chunk * (self.chunk_ratio + 1) + self.chunk_ratio) as usize;
                if self.bat[slot] & 7 != FULLY_PRESENT {
                    self.bat[slot] = self.allocate(MIB)? | FULLY_PRESENT;
                }
                self.load_bitmap(chunk)?;
                let first = block % self.chunk_ratio * (self.block / sector) + inside / sector;
                let m = self.bitmap.as_mut().unwrap();
                m.changed = true;
                for s in first..first + n as u64 / sector {
                    m.bits[(s / 8) as usize] |= 1 << (s % 8);
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, id: Uuid) -> Result<()> {
        self.save_bitmap()?;
        self.write_table()?;
        self.write_headers(id)
    }
}

fn bit(map: &[u8], s: u64) -> bool {
    map[(s / 8) as usize] & (1 << (s % 8)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_known_answer() {
        // "123456789" is the standard check input; bytes 4..8 are masked here,
        // so compare against the same input with those bytes already zero.
        let reference = |b: &[u8]| {
            !b.iter().fold(!0u32, |c, &x| CRC_TABLE[((c ^ u32::from(x)) & 0xff) as usize] ^ (c >> 8))
        };
        assert_eq!(reference(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b"abcdWXYZef"), reference(b"abcd\0\0\0\0ef"));
    }
}

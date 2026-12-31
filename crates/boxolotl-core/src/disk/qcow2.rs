//! Reads QEMU's qcow2 disks, which is how Linux distributions publish ready-made
//! ones. Written after the description that comes with QEMU, `qcow2.rst`.

use super::{BlockSource, MAX_DISK, read_exact_at};
use crate::{Error, Result};
use miniz_oxide::inflate::decompress_slice_iter_to_slice;
use std::fs::File;
use std::iter::once;

/// Bits 9 to 55 of an entry are a place in the file.
const PLACE: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
const ZERO: u64 = 1;

/// What must be understood to read a disk.
const DIRTY: u64 = 1;
const COMPRESSION: u64 = 1 << 3;

pub struct Qcow2Disk {
    f: File,
    size: u64,
    bits: u32,
    /// Where the tables for each part of the disk are.
    first: Vec<u64>,
    /// The table used last, and which one it is.
    table: Vec<u64>,
    table_at: Option<u64>,
    /// The compressed cluster unpacked last, and its entry.
    unpacked: Vec<u8>,
    unpacked_from: Option<u64>,
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
fn long(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

impl Qcow2Disk {
    pub fn new(mut f: File) -> Result<Self> {
        let mut h = [0; 104];
        read_exact_at(&mut f, 0, &mut h[..72])?;
        let (version, bits, size) = (word(&h, 4), word(&h, 20), long(&h, 24));
        let must = match version {
            2 => 0,
            3 => {
                read_exact_at(&mut f, 72, &mut h[72..])?;
                long(&h, 72)
            }
            _ => return Err(Error::unsupported("This qcow2 disk has a version that Boxolotl does not know.")),
        };
        if long(&h, 8) != 0 {
            return Err(Error::unsupported(
                "This qcow2 disk only has the changes to another disk. Make it a whole one first with qemu-img convert.",
            ));
        }
        if word(&h, 32) != 0 {
            return Err(Error::unsupported("This qcow2 disk is encrypted, which Boxolotl cannot read."));
        }
        // A dirty disk only has old notes about which space is free.
        if must & !(DIRTY | COMPRESSION) != 0 || must & COMPRESSION != 0 {
            return Err(Error::unsupported(
                "This qcow2 disk uses features that Boxolotl cannot read, or is marked as damaged. Convert it with qemu-img first.",
            ));
        }
        if !(9..=21).contains(&bits) || size > MAX_DISK {
            return Err(Error::corrupt("The qcow2 disk's description makes no sense."));
        }
        let per_table = 1u64 << (2 * bits - 3);
        let (count, at) = (u64::from(word(&h, 36)), long(&h, 40));
        if count < size.div_ceil(per_table) || count > (32 << 20) / 8 {
            return Err(Error::corrupt("The qcow2 disk's table has the wrong size."));
        }
        let first = read_table(&mut f, at, count as usize)?;
        Ok(Self { f, size, bits, first, table: Vec::new(), table_at: None, unpacked: Vec::new(), unpacked_from: None })
    }

    fn cluster(&self) -> u64 {
        1 << self.bits
    }

    /// The entry for the cluster at `offset`. 0 means that nothing is there.
    fn entry(&mut self, offset: u64) -> Result<u64> {
        let per_table = self.bits - 3;
        let n = offset >> self.bits;
        let at = self.first[(n >> per_table) as usize] & PLACE;
        if at == 0 {
            return Ok(0);
        }
        if self.table_at != Some(at) {
            self.table_at = None;
            self.table = read_table(&mut self.f, at, 1 << per_table)?;
            self.table_at = Some(at);
        }
        let e = self.table[(n & ((1 << per_table) - 1)) as usize];
        Ok(if e & COMPRESSED == 0 && (e & ZERO != 0 || e & PLACE == 0) { 0 } else { e })
    }

    fn unpack(&mut self, e: u64) -> Result<()> {
        if self.unpacked_from == Some(e) {
            return Ok(());
        }
        self.unpacked_from = None;
        let split = 62 - (self.bits - 8);
        let at = e & ((1 << split) - 1);
        let sectors = ((e & (COMPRESSED - 1)) >> split) + 1;
        // The last sector may be cut off at the end of the file.
        let end = (at / 512 + sectors) * 512;
        let end = end.min(self.f.metadata()?.len());
        let mut packed = vec![0; end.saturating_sub(at) as usize];
        read_exact_at(&mut self.f, at, &mut packed)?;
        self.unpacked.resize(1 << self.bits, 0);
        match decompress_slice_iter_to_slice(&mut self.unpacked, once(&packed[..]), false, true) {
            Ok(n) if n as u64 == self.cluster() => {}
            _ => return Err(Error::corrupt("A part of the qcow2 disk cannot be unpacked. The file may be damaged.")),
        }
        self.unpacked_from = Some(e);
        Ok(())
    }
}

fn read_table(f: &mut File, at: u64, count: usize) -> Result<Vec<u64>> {
    let mut b = vec![0; count * 8];
    read_exact_at(f, at, &mut b)?;
    Ok(b.as_chunks().0.iter().map(|e| u64::from_be_bytes(*e)).collect())
}

impl BlockSource for Qcow2Disk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, mut offset: u64, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let inside = offset & (self.cluster() - 1);
            let n = (self.cluster() - inside).min(buf.len() as u64) as usize;
            let (part, rest) = buf.split_at_mut(n);
            match self.entry(offset)? {
                0 => part.fill(0),
                e if e & COMPRESSED != 0 => {
                    self.unpack(e)?;
                    part.copy_from_slice(&self.unpacked[inside as usize..][..n]);
                }
                e => read_exact_at(&mut self.f, (e & PLACE) + inside, part)?,
            }
            offset += n as u64;
            buf = rest;
        }
        Ok(())
    }

    fn next_data(&mut self, mut offset: u64) -> Result<Option<u64>> {
        let per_table = 1u64 << (2 * self.bits - 3);
        while offset < self.size {
            if self.first[(offset / per_table) as usize] & PLACE == 0 {
                offset = (offset / per_table + 1) * per_table;
            } else if self.entry(offset)? == 0 {
                offset = (offset / self.cluster() + 1) * self.cluster();
            } else {
                return Ok(Some(offset));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::disk::{self, Format, MIB, Progress};
    use std::sync::atomic::AtomicBool;

    /// "Stored" deflate blocks, which any program has to accept.
    fn packed(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let last = data.len().div_ceil(0xffff) - 1;
        for (i, part) in data.chunks(0xffff).enumerate() {
            let n = part.len() as u16;
            out.push(u8::from(i == last));
            out.extend(n.to_le_bytes());
            out.extend((!n).to_le_bytes());
            out.extend(part);
        }
        out
    }

    /// A disk of `size` with these clusters of 64 KB: plain, packed or zero.
    pub fn disk(size: u64, clusters: &[(u64, char, u8)]) -> Vec<u8> {
        const C: usize = 1 << 16;
        let tables = size.div_ceil(512 * MIB) as usize;
        let mut f = vec![0; C * (2 + tables)];
        f[..4].copy_from_slice(b"QFI\xfb");
        f[7] = 3;
        f[23] = 16;
        f[24..32].copy_from_slice(&size.to_be_bytes());
        f[36..40].copy_from_slice(&(tables as u32).to_be_bytes());
        f[40..48].copy_from_slice(&(C as u64).to_be_bytes());
        f[100..104].copy_from_slice(&112u32.to_be_bytes());
        for (n, kind, byte) in clusters {
            let (t, i) = ((*n / 8192) as usize, (*n % 8192) as usize);
            f[C + t * 8..][..8].copy_from_slice(&(((2 + t) * C) as u64 | 1 << 63).to_be_bytes());
            let mut data = vec![*byte; C];
            data[0] = 1;
            let at = f.len();
            let entry = match kind {
                'z' => 1,
                'p' => {
                    f.extend(&data);
                    at as u64 | 1 << 63
                }
                _ => {
                    // Not at the start of a sector, as qemu-img does it.
                    f.extend([9; 100]);
                    let (at, p) = (at + 100, packed(&data));
                    f.extend(&p);
                    let more = ((at + p.len() - 1) / 512 - at / 512) as u64;
                    let e = at as u64 | more << 54 | COMPRESSED;
                    // The next one starts on a cluster again, but not after the last.
                    if (n, kind) != clusters.last().map(|(n, k, _)| (n, k)).unwrap() {
                        f.resize(f.len().next_multiple_of(C), 0);
                    }
                    e
                }
            };
            f[(2 + t) * C + i * 8..][..8].copy_from_slice(&entry.to_be_bytes());
        }
        f
    }

    fn open(name: &str, content: &[u8]) -> (std::path::PathBuf, Result<Box<dyn BlockSource>>) {
        let dir = std::env::temp_dir().join(format!("bq-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.qcow2");
        std::fs::write(&p, content).unwrap();
        let d = disk::open(&p);
        (p, d)
    }

    #[test]
    fn every_kind_of_cluster_is_read() {
        // Two tables. The first cluster of the second one is in use.
        let size = 600 * MIB;
        let all = [(0, 'p', 7), (3, 'c', 8), (4, 'z', 0), (8192, 'c', 9), (9599, 'c', 5)];
        let (path, d) = open("kinds", &disk(size, &all));
        let mut d = d.unwrap();
        assert_eq!(d.size(), size);
        let mut b = [0; 4];
        for (offset, want) in [
            (0, [1, 7, 7, 7]),
            (65_534, [7, 7, 0, 0]),
            (3 * 65_536 - 1, [0, 1, 8, 8]),
            (4 * 65_536 - 2, [8, 8, 0, 0]),
            (512 * MIB - 2, [0, 0, 1, 9]),
            (size - 4, [5; 4]),
        ] {
            d.read_at(offset, &mut b).unwrap();
            assert_eq!(b, want, "at {offset}");
        }
        assert_eq!(d.next_data(1).unwrap(), Some(1));
        assert_eq!(d.next_data(65_536).unwrap(), Some(3 * 65_536));
        assert_eq!(d.next_data(4 * 65_536).unwrap(), Some(512 * MIB));
        assert_eq!(d.next_data(size).unwrap(), None);

        // As a whole.
        let to = path.with_extension("img");
        let mut quiet = Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} };
        disk::convert(&path, &to, Format::Raw, &mut quiet).unwrap();
        let mut copy = disk::open(&to).unwrap();
        assert_eq!(copy.size(), size);
        let (mut x, mut y) = (vec![0; MIB as usize], vec![0; MIB as usize]);
        for at in [0, 512 * MIB - MIB / 2, size - MIB] {
            d.read_at(at, &mut x).unwrap();
            copy.read_at(at, &mut y).unwrap();
            assert!(x == y, "at {at}");
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn what_cannot_be_read_is_refused() {
        let good = disk(4 * MIB, &[(0, 'c', 1)]);
        let with = |at: usize, b: &[u8]| {
            let mut d = good.clone();
            d[at..at + b.len()].copy_from_slice(b);
            d
        };
        for (what, content, says) in [
            ("version", with(7, &[9]), "version"),
            ("child", with(15, &[8]), "another disk"),
            ("encrypted", with(35, &[1]), "encrypted"),
            ("damaged", with(79, &[2]), "damaged"),
            ("zstd", with(79, &[8]), "features"),
            ("clusters", with(23, &[60]), "makes no sense"),
            ("size", with(24, &[1]), "makes no sense"),
            ("table", with(36, &[0; 4]), "wrong size"),
            ("table place", with(40, &[0, 0, 1]), "ends too early"),
            ("short", good[..50].to_vec(), "ends too early"),
        ] {
            let (path, d) = open("bad", &content);
            let e = d.err().unwrap_or_else(|| panic!("{what} was accepted"));
            assert!(e.message.contains(says), "{what}: {}", e.message);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
        // Damage inside is found when it is read.
        let mut bad = good.clone();
        let at = 3 * 65_536 + 100;
        bad[at + 1] ^= 1;
        let (path, d) = open("inside", &bad);
        assert!(d.unwrap().read_at(0, &mut [0; 9]).unwrap_err().message.contains("unpacked"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let (path, d) = open("cut", &good[..good.len() - 40_000]);
        assert!(d.unwrap().read_at(0, &mut [0; 9]).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

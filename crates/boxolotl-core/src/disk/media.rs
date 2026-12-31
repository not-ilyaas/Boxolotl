//! Which processors an installer image is made for, and whether a disk is empty.
//!
//! UEFI starts a disc from `EFI/BOOT/BOOTAA64.EFI` on ARM and `BOOTX64.EFI` on
//! Intel and AMD. The file is on the disc itself (ECMA-119), in the small FAT
//! image that the disc's boot catalog names (El Torito), or in both.

use super::{is_zero, open, open_file, read_exact_at};
use crate::Result;
use crate::model::GuestArch;
use std::fs::File;
use std::path::Path;

const SECTOR: u64 = 2048;
/// The boot images of installers are a few megabytes, with their folders in front.
const BOOT_IMAGE: usize = 4 << 20;
const FOLDER: usize = 1 << 20;

/// The processors that can start from this disc. Empty when that is not clear,
/// for example for discs that use another file system.
pub fn boots_on(path: &Path) -> Result<Vec<GuestArch>> {
    let mut f = open_file(path)?;
    let mut found = Vec::new();
    // Damaged structures only mean that nothing was found there.
    let _ = by_files(&mut f, &mut found);
    let _ = by_catalog(&mut f, &mut found);
    Ok(found)
}

/// Whether nothing was ever written to the start of a disk, where every system
/// has its partition table.
pub fn is_blank(path: &Path) -> Result<bool> {
    let mut d = open(path)?;
    let mut b = vec![0; d.size().min(1 << 20) as usize];
    d.read_at(0, &mut b)?;
    Ok(is_zero(&b))
}

fn note(name: &[u8], found: &mut Vec<GuestArch>) {
    let name = name.to_ascii_uppercase();
    for (start, arch) in [(&b"BOOTAA64"[..], GuestArch::Arm64), (&b"BOOTX64"[..], GuestArch::X86_64)] {
        if name.starts_with(start) && !found.contains(&arch) {
            found.push(arch);
        }
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn by_files(f: &mut File, found: &mut Vec<GuestArch>) -> Result<()> {
    let mut head = [0; SECTOR as usize];
    read_exact_at(f, 16 * SECTOR, &mut head)?;
    if &head[..6] != b"\x01CD001" {
        return Ok(());
    }
    // The record of the top folder is a part of the volume's description.
    let mut folder = folder(f, u32_at(&head, 158), u32_at(&head, 166))?;
    for name in [&b"EFI"[..], b"BOOT"] {
        let Some((at, size)) = records(&folder)
            .find(|r| r[25] & 2 != 0 && name_of(r).eq_ignore_ascii_case(name))
            .map(|r| (u32_at(r, 2), u32_at(r, 10)))
        else {
            return Ok(());
        };
        folder = self::folder(f, at, size)?;
    }
    records(&folder).for_each(|r| note(name_of(r), found));
    Ok(())
}

fn folder(f: &mut File, at: u32, size: u32) -> Result<Vec<u8>> {
    let mut b = vec![0; (size as usize).min(FOLDER)];
    read_exact_at(f, u64::from(at) * SECTOR, &mut b)?;
    Ok(b)
}

/// The entries of a folder. None crosses the border of a sector; the rest of
/// the sector is empty then.
fn records(folder: &[u8]) -> impl Iterator<Item = &[u8]> {
    folder.chunks(SECTOR as usize).flat_map(|sector| {
        let mut at = 0;
        std::iter::from_fn(move || {
            let len = usize::from(*sector.get(at)?);
            let r = sector.get(at..at + len).filter(|r| r.len() > 33)?;
            at += len;
            Some(r)
        })
    })
}

fn name_of(record: &[u8]) -> &[u8] {
    record.get(33..33 + usize::from(record[32])).unwrap_or_default()
}

fn by_catalog(f: &mut File, found: &mut Vec<GuestArch>) -> Result<()> {
    let mut b = [0; SECTOR as usize];
    read_exact_at(f, 17 * SECTOR, &mut b)?;
    if !b.starts_with(b"\0CD001\x01EL TORITO SPECIFICATION") {
        return Ok(());
    }
    let at = u64::from(u32_at(&b, 0x47)) * SECTOR;
    read_exact_at(f, at, &mut b)?;
    // One entry for the first system, then groups with a header each.
    const EFI: u8 = 0xEF;
    let mut images = Vec::new();
    let mut platform = b[1];
    for e in b.as_chunks::<32>().0.iter().skip(1) {
        match e[0] {
            0x90 | 0x91 => platform = e[1],
            0x88 if platform == EFI => images.push(u32_at(e, 8)),
            _ => {}
        }
    }
    let len = f.metadata()?.len();
    for at in images.into_iter().map(|at| u64::from(at) * SECTOR) {
        let mut b = vec![0; len.saturating_sub(at).min(BOOT_IMAGE as u64) as usize];
        read_exact_at(f, at, &mut b)?;
        // FAT keeps names as eight and three letters without the dot.
        for e in b.as_chunks::<32>().0.iter().filter(|e| &e[8..11] == b"EFI") {
            note(&e[..8], found);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The files in the top folder of a disc: the name in the directory that
    /// this sector describes, and the content.
    fn top_folder(disc: &[u8], description: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
        let part = |at: u32, size: u32| {
            let at = (u64::from(at) * SECTOR) as usize;
            disc[at..at + size as usize].to_vec()
        };
        let d = &disc[(description * SECTOR) as usize..];
        let folder = part(u32_at(d, 158), u32_at(d, 166));
        let files = records(&folder).filter(|r| r[25] & 2 == 0);
        files.map(|r| (name_of(r).to_vec(), part(u32_at(r, 2), u32_at(r, 10)))).collect()
    }

    #[test]
    fn our_own_discs_have_both_directories() {
        for size in [0, 1, 2048, 5000] {
            let content: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let d = super::super::iso::with_files("Boxolotl", &[("Autounattend.xml", &content)]);
            let wide: Vec<u8> = "Autounattend.xml".encode_utf16().flat_map(u16::to_be_bytes).collect();
            assert_eq!(top_folder(&d, 16), [(b"AUTOUNATTEND.XML;1".to_vec(), content.clone())]);
            assert_eq!(top_folder(&d, 17), [(wide, content.clone())]);
            assert_eq!(super::super::iso::files(&d).unwrap(), [("Autounattend.xml".to_owned(), content)]);
            assert_eq!(&d[18 * 2048..18 * 2048 + 6], b"\xFFCD001");
            assert_eq!(u32_at(&d, 16 * 2048 + 80) as usize * 2048, d.len());
            // Damaged ones are refused, without a panic.
            for end in [0, 2048 * 17, 2048 * 20, 2048 * 24 + 40, 2048 * 25 + size / 2] {
                let cut = super::super::iso::files(&d[..end]);
                assert!(cut.is_none() || end > 2048 * 25 || size == 0, "{size} {end}");
            }
        }
        assert_eq!(super::super::iso::files(&[0xFF; 60_000]), None);
    }

    fn record(name: &[u8], at: u32, size: u32, is_folder: bool) -> Vec<u8> {
        let mut r = vec![0; (33 + name.len()).next_multiple_of(2)];
        r[0] = r.len() as u8;
        r[2..6].copy_from_slice(&at.to_le_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[25] = if is_folder { 2 } else { 0 };
        r[32] = name.len() as u8;
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// A tiny disc with one boot file on it, in its boot image, or nowhere.
    fn disc(on_disc: Option<&str>, in_image: Option<&[u8; 8]>) -> Vec<u8> {
        let mut d = vec![0; 40 * SECTOR as usize];
        let mut put = |sector: usize, at: usize, b: &[u8]| {
            let at = sector * SECTOR as usize + at;
            d[at..at + b.len()].copy_from_slice(b);
        };
        put(16, 0, b"\x01CD001\x01");
        put(16, 156, &record(b"\0", 20, 2048, true));
        if let Some(name) = on_disc {
            put(20, 0, &[record(b"\0", 20, 2048, true), record(b"efi", 21, 2048, true)].concat());
            put(21, 0, &[record(b"FONTS", 30, 2048, true), record(b"BOOT", 22, 4096, true)].concat());
            // Two sectors, each with one entry.
            put(22, 0, &record(b"GRUB.CFG;1", 31, 9, false));
            put(23, 0, &record(name.as_bytes(), 32, 9, false));
        }
        if let Some(name) = in_image {
            put(17, 0, b"\0CD001\x01EL TORITO SPECIFICATION");
            put(17, 0x47, &25u32.to_le_bytes());
            put(25, 0, &[1, 0]);
            put(25, 32, &[0x88]);
            put(25, 64, &[0x91, 0xEF, 1]);
            put(25, 96, &[0x88]);
            put(25, 96 + 8, &26u32.to_le_bytes());
            put(27, 64, name);
            put(27, 72, b"EFI");
        }
        d
    }

    fn look(name: &str, d: &[u8]) -> Vec<GuestArch> {
        let p = std::env::temp_dir().join(format!("boxolotl-media-{}-{name}.iso", std::process::id()));
        std::fs::write(&p, d).unwrap();
        let r = boots_on(&p).unwrap();
        std::fs::remove_file(p).unwrap();
        r
    }

    #[test]
    fn installers_tell_their_processor() {
        use GuestArch::*;
        assert_eq!(look("arm", &disc(Some("BOOTAA64.EFI;1"), None)), [Arm64]);
        assert_eq!(look("pc", &disc(Some("bootx64.efi"), None)), [X86_64]);
        assert_eq!(look("image", &disc(None, Some(b"BOOTAA64"))), [Arm64]);
        assert_eq!(look("image-pc", &disc(None, Some(b"BOOTX64 "))), [X86_64]);
        assert_eq!(look("both", &disc(Some("BOOTAA64.EFI;1"), Some(b"BOOTX64 "))), [Arm64, X86_64]);
    }

    #[test]
    fn other_files_are_not_misread() {
        assert_eq!(look("no-boot", &disc(None, None)), []);
        assert_eq!(look("other", &disc(Some("BOOTRISCV64.EFI;1"), None)), []);
        assert_eq!(look("empty", b""), []);
        assert_eq!(look("noise", &[0xFF; 100_000]), []);
        // Cut off in the middle, as after a broken download.
        let whole = disc(Some("BOOTAA64.EFI;1"), Some(b"BOOTAA64"));
        assert_eq!(look("cut", &whole[..21 * SECTOR as usize]), []);
    }
}

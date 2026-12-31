//! Makes a small data disc with a few files on it.
//!
//! The disc has the plain directory of ECMA-119 and Joliet's, which keeps the
//! exact names of the files. Windows, macOS and Linux read both.

const SECTOR: usize = 2048;
const FIRST: usize = 16;
/// Two descriptions, the end mark, two path tables for each and two folders.
const FILES_AT: usize = FIRST + 9;
/// Empty sectors at the end, which old readers want.
const TAIL: usize = 150;

fn both16(n: u16) -> [u8; 4] {
    let (l, b) = (n.to_le_bytes(), n.to_be_bytes());
    [l[0], l[1], b[0], b[1]]
}

fn both32(n: usize) -> [u8; 8] {
    let n = n as u32;
    let mut b = [0; 8];
    b[..4].copy_from_slice(&n.to_le_bytes());
    b[4..].copy_from_slice(&n.to_be_bytes());
    b
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn record(name: &[u8], at: usize, size: usize, is_folder: bool) -> Vec<u8> {
    let mut r = vec![0; (33 + name.len()).next_multiple_of(2)];
    r[0] = r.len() as u8;
    r[2..10].copy_from_slice(&both32(at));
    r[10..18].copy_from_slice(&both32(size));
    // Always the same day, so that the same content gives the same disc.
    r[18..21].copy_from_slice(&[126, 1, 1]);
    r[25] = if is_folder { 2 } else { 0 };
    r[28..32].copy_from_slice(&both16(1));
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}

/// The plain directory only knows a few characters.
fn plain(name: &str) -> String {
    name.to_uppercase().replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "_")
}

/// The files of a disc that [`with_files`] made. Discs from others can have
/// folders and more, and are not read.
pub fn files(disc: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let number = |b: &[u8]| b.first_chunk().map(|b| u32::from_le_bytes(*b) as usize);
    let d = disc.get((FIRST + 1) * SECTOR..)?.get(..SECTOR)?;
    if !d.starts_with(b"\x02CD001\x01") || number(&d[158..])? != FIRST + 8 {
        return None;
    }
    let mut folder = disc.get((FIRST + 8) * SECTOR..)?.get(..SECTOR)?;
    let mut all = Vec::new();
    while let Some(&len) = folder.first().filter(|n| **n > 0) {
        let r = folder.get(..usize::from(len))?;
        folder = &folder[r.len()..];
        let name = r.get(33..33 + usize::from(*r.get(32)?))?;
        // The folder itself and the one above it have one byte as their name.
        if name.len() > 1 {
            let wide: Vec<_> = name.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
            let content = disc.get(number(&r[2..])? * SECTOR..)?.get(..number(&r[10..])?)?;
            all.push((String::from_utf16(&wide).ok()?, content.to_vec()));
        }
    }
    Some(all)
}

/// `label` is the disc's name and needs plain letters and digits. The files are
/// few enough for one sector of names.
pub fn with_files(label: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut files = files.to_vec();
    // Readers may expect the order of the alphabet.
    files.sort_by_key(|(name, _)| plain(name));
    let mut end = FILES_AT;
    let places: Vec<usize> = files
        .iter()
        .map(|(_, content)| {
            let at = end;
            end += content.len().div_ceil(SECTOR);
            at
        })
        .collect();
    let sectors = end + TAIL;
    let mut disc = vec![0; sectors * SECTOR];
    let mut put = |sector: usize, at: usize, b: &[u8]| {
        let at = sector * SECTOR + at;
        disc[at..at + b.len()].copy_from_slice(b);
    };
    for (i, label) in [label.to_uppercase().into_bytes(), wide(label)].iter().enumerate() {
        let joliet = i == 1;
        let (tables, folder) = (FIRST + 3 + 2 * i, FIRST + 7 + i);
        let mut d = vec![0; SECTOR];
        let blank: &[u8] = if joliet { &[0, b' '] } else { b" " };
        for field in [8..40, 40..72, 190..318, 318..446, 446..574, 574..702, 702..739, 739..776, 776..813] {
            for (b, with) in d[field].iter_mut().zip(blank.iter().cycle()) {
                *b = *with;
            }
        }
        d[0] = if joliet { 2 } else { 1 };
        d[1..7].copy_from_slice(b"CD001\x01");
        d[40..40 + label.len()].copy_from_slice(label);
        d[80..88].copy_from_slice(&both32(sectors));
        if joliet {
            d[88..91].copy_from_slice(b"%/E");
        }
        d[120..124].copy_from_slice(&both16(1));
        d[124..128].copy_from_slice(&both16(1));
        d[128..132].copy_from_slice(&both16(SECTOR as u16));
        d[132..140].copy_from_slice(&both32(10));
        d[140..144].copy_from_slice(&(tables as u32).to_le_bytes());
        d[148..152].copy_from_slice(&(tables as u32 + 1).to_be_bytes());
        d[156..190].copy_from_slice(&record(b"\0", folder, SECTOR, true));
        for date in [813..829, 830..846, 847..863, 864..880] {
            d[date].fill(b'0');
        }
        d[881] = 1;
        put(FIRST + i, 0, &d);

        let at = folder as u32;
        let (l, b) = (at.to_le_bytes(), at.to_be_bytes());
        put(tables, 0, &[1, 0, l[0], l[1], l[2], l[3], 1, 0, 0, 0]);
        put(tables + 1, 0, &[1, 0, b[0], b[1], b[2], b[3], 0, 1, 0, 0]);
        let mut all = record(b"\0", folder, SECTOR, true);
        all.extend(record(b"\x01", folder, SECTOR, true));
        for ((name, content), at) in files.iter().zip(&places) {
            let name = if joliet { wide(name) } else { format!("{};1", plain(name)).into_bytes() };
            all.extend(record(&name, *at, content.len(), false));
        }
        put(folder, 0, &all);
    }
    put(FIRST + 2, 0, b"\xFFCD001\x01");
    for ((_, content), at) in files.iter().zip(&places) {
        put(*at, 0, content);
    }
    disc
}

//! Reads virtual machines exported from Hyper-V.
//!
//! Hyper-V kept a machine's settings in XML until 2012 R2 and in a binary
//! key-value store (`.vmcx`) since. The layout of the store was worked out and
//! published by the dissect.hypervisor project; this is an independent reader
//! of the same facts. Both kinds hold the same tree of names and values.

use crate::agent::from_base64;
use crate::model::*;
use crate::{Error, Result, now_ms};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Node(Vec<(String, Value)>),
    Int(i64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Other,
}

impl Value {
    fn get(&self, path: &str) -> Option<&Value> {
        path.split('/').try_fold(self, |v, name| match v {
            Value::Node(all) => all.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v),
            _ => None,
        })
    }
    fn text(&self, path: &str) -> Option<&str> {
        match self.get(path)? {
            Value::Text(t) if !t.trim().is_empty() => Some(t.trim()),
            _ => None,
        }
    }
    fn int(&self, path: &str) -> Option<i64> {
        match self.get(path)? {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
    fn is(&self, path: &str) -> Option<bool> {
        match self.get(path)? {
            Value::Bool(b) => Some(*b),
            Value::Int(n) => Some(*n != 0),
            _ => None,
        }
    }
    fn bytes(&self, path: &str) -> Option<&[u8]> {
        match self.get(path)? {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }
    fn children(&self) -> &[(String, Value)] {
        if let Value::Node(all) = self { all } else { &[] }
    }
    /// Any setting below this one whose name contains `part` and is on.
    fn has(&self, part: &str) -> bool {
        self.children().iter().any(|(n, v)| {
            (n.to_ascii_lowercase().contains(part) && matches!(v, Value::Bool(true))) || v.has(part)
        })
    }
}

fn damaged() -> Error {
    Error::corrupt("The Hyper-V settings file is damaged.")
}

// ---- .vmcx -------------------------------------------------------------------

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn part(&self, at: u64, len: u64) -> Result<&'a [u8]> {
        let end = at.checked_add(len).and_then(|e| usize::try_from(e).ok()).ok_or_else(damaged)?;
        self.0.get(at as usize..end).ok_or_else(damaged)
    }
    fn num(&self, at: u64, len: u64) -> Result<u64> {
        Ok(self.part(at, len)?.iter().rev().fold(0, |n, &b| n << 8 | u64::from(b)))
    }
}

struct Entry {
    kind: u8,
    parent: (u16, u32),
    order: u32,
    name: String,
    value: Value,
}

/// Returns the settings, and whether changes were still waiting in the log.
fn read_vmcx(data: &[u8]) -> Result<(Value, bool)> {
    const HEADER: u64 = 0x0128_2014;
    const LOG: u64 = 0x0111_0003;
    const OBJECTS: u64 = 0x0111_0001;
    let f = Bytes(data);
    let newer = if f.num(8, 2)? > f.num(0x1008, 2)? { 0 } else { 0x1000 };
    if f.num(newer, 4)? != HEADER {
        return Err(Error::invalid("This is not a Hyper-V settings file."));
    }
    if f.num(newer + 10, 4)? != 0x400 {
        return Err(Error::unsupported("This Hyper-V settings file is of a version Boxolotl does not know."));
    }
    let log = f.num(newer + 26, 8)?;
    let dirty = f.num(log, 4).is_ok_and(|s| s == LOG) && f.num(log + 8, 4)? > 0;

    // Object tables say where everything else is, further tables included.
    let mut tables: HashMap<u16, (u64, &[u8])> = HashMap::new();
    let mut objects = vec![0x2000u64];
    let mut next = 0;
    while let Some(&at) = objects.get(next) {
        next += 1;
        if f.num(at, 4)? != OBJECTS {
            return Err(damaged());
        }
        for i in 0..f.num(at + 4, 4)? {
            let e = at + 8 + i * 18;
            let (kind, offset, size) = (f.num(e, 1)?, f.num(e + 5, 8)?, f.num(e + 13, 4)?);
            if f.num(e + 17, 1)? == 0 {
                continue;
            }
            match kind {
                1 if !objects.contains(&offset) && objects.len() < 1000 => objects.push(offset),
                2 => {
                    let t = f.part(offset, size)?;
                    let b = Bytes(t);
                    if b.num(0, 2)? != 2 {
                        return Err(damaged());
                    }
                    let (index, sequence) = (b.num(2, 2)? as u16, b.num(4, 2)?);
                    // Of two copies of a table, the later one counts.
                    if tables.get(&index).is_none_or(|(s, _)| sequence > *s) {
                        tables.insert(index, (sequence, t));
                    }
                }
                _ => {}
            }
        }
    }

    let mut entries: HashMap<(u16, u32), Entry> = HashMap::new();
    for (&index, (_, t)) in &tables {
        let b = Bytes(t);
        let mut at = 10u64;
        while at + 21 <= t.len() as u64 {
            let size = b.num(at + 2, 4)?;
            if size < 21 {
                break;
            }
            let kind = b.num(at, 1)? as u8;
            if kind != 1 {
                let value_at = b.num(at + 20, 1)?;
                let name = b.part(at + 21, value_at.saturating_sub(1))?;
                entries.insert(
                    (index, at as u32),
                    Entry {
                        kind,
                        parent: (b.num(at + 6, 2)? as u16, b.num(at + 8, 4)? as u32),
                        order: b.num(at + 16, 4)? as u32,
                        name: String::from_utf8_lossy(name).into_owned(),
                        value: read_value(&f, &b, kind, b.num(at + 1, 1)? & 1 != 0, at + 21 + value_at)?,
                    },
                );
            }
            at += size;
        }
    }
    let mut below: HashMap<(u16, u32), Vec<(u16, u32)>> = HashMap::new();
    for (&id, e) in &entries {
        let parent = if e.parent.0 == 0 { (0, 0) } else { e.parent };
        below.entry(parent).or_default().push(id);
    }
    fn build(id: (u16, u32), below: &HashMap<(u16, u32), Vec<(u16, u32)>>, all: &HashMap<(u16, u32), Entry>, depth: u32) -> Value {
        let mut ids = below.get(&id).cloned().unwrap_or_default();
        ids.sort_by_key(|i| (all[i].order, *i));
        // Real files are a handful of levels deep. A loop would never end.
        if depth > 32 {
            return Value::Other;
        }
        Value::Node(
            ids.into_iter()
                .map(|i| {
                    let e = &all[&i];
                    let v = if e.kind == 9 { build(i, below, all, depth + 1) } else { e.value.clone() };
                    (e.name.clone(), v)
                })
                .collect(),
        )
    }
    Ok((build((0, 0), &below, &entries, 0), dirty))
}

/// Long values are outside the table, and the entry only points to them.
fn read_value(f: &Bytes, table: &Bytes, kind: u8, outside: bool, at: u64) -> Result<Value> {
    let data = |table: &Bytes| -> Result<Vec<u8>> {
        let len = table.num(at, 4)?;
        Ok(if outside { f.part(table.num(at + 4, 8)?, len)? } else { table.part(at + 4, len)? }.to_vec())
    };
    Ok(match kind {
        3 | 4 => Value::Int(table.num(at, 8)? as i64),
        6 => {
            let wide: Vec<u16> = data(table)?.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            Value::Text(String::from_utf16_lossy(&wide).trim_end_matches('\0').to_owned())
        }
        7 => Value::Bytes(data(table)?),
        8 => Value::Bool(table.num(at, 4)? != 0),
        9 => Value::Node(Vec::new()),
        _ => Value::Other,
    })
}

// ---- XML ---------------------------------------------------------------------

fn decode(data: &[u8]) -> String {
    let wide = |b: &[u8], f: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|c| f(*c)).collect::<Vec<_>>())
    };
    match data {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [b'<', 0, ..] => wide(data, u16::from_le_bytes),
        _ => String::from_utf8_lossy(data).trim_start_matches('\u{feff}').to_owned(),
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let name = &rest[1..end];
        let code = name
            .strip_prefix("#x")
            .map(|h| u32::from_str_radix(h, 16).ok())
            .or_else(|| name.strip_prefix('#').map(|d| d.parse().ok()))
            .flatten();
        match (name, code.and_then(char::from_u32)) {
            ("amp", _) => out.push('&'),
            ("lt", _) => out.push('<'),
            ("gt", _) => out.push('>'),
            ("quot", _) => out.push('"'),
            ("apos", _) => out.push('\''),
            (_, Some(c)) => out.push(c),
            _ => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out + rest
}

/// Enough XML for these files: elements, a `type` attribute, and text.
fn read_xml(text: &str) -> Result<Value> {
    struct Open {
        name: String,
        kind: Option<String>,
        text: String,
        children: Vec<(String, Value)>,
    }
    let close = |o: Open| {
        let t = unescape(&o.text);
        let v = match o.kind.as_deref() {
            None => Value::Node(o.children),
            Some("integer") => t.trim().parse().map_or(Value::Other, Value::Int),
            Some("bool" | "boolean") => Value::Bool(t.trim().eq_ignore_ascii_case("true")),
            Some("string") => Value::Text(t),
            Some("bytes") => from_base64(t.trim()).map_or(Value::Other, Value::Bytes),
            Some(_) => Value::Other,
        };
        (o.name, v)
    };
    let mut stack = vec![Open { name: String::new(), kind: None, text: String::new(), children: Vec::new() }];
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        stack.last_mut().ok_or_else(damaged)?.text.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = &r[r.find("-->").ok_or_else(damaged)? + 3..];
            continue;
        }
        let end = rest.find('>').ok_or_else(damaged)?;
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        if tag.starts_with(['?', '!']) {
            continue;
        }
        if tag.starts_with('/') {
            let done = close(stack.pop().filter(|_| !stack.is_empty()).ok_or_else(damaged)?);
            stack.last_mut().ok_or_else(damaged)?.children.push(done);
            continue;
        }
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let kind = tag.find("type=").and_then(|i| {
            let v = &tag[i + 5..];
            let quote = v.chars().next()?;
            v[1..].split(quote).next().map(str::to_owned)
        });
        let name = tag.split_whitespace().next().unwrap_or("").to_owned();
        if stack.len() > 64 {
            return Err(damaged());
        }
        let o = Open { name, kind, text: String::new(), children: Vec::new() };
        if empty {
            let done = close(o);
            stack.last_mut().ok_or_else(damaged)?.children.push(done);
        } else {
            stack.push(o);
        }
    }
    match (stack.pop(), stack.is_empty()) {
        (Some(root), true) => Ok(Value::Node(root.children)),
        _ => Err(damaged()),
    }
}

// ---- Finding the files -------------------------------------------------------

fn extension(p: &Path) -> String {
    p.extension().map_or_else(String::new, |e| e.to_string_lossy().to_ascii_lowercase())
}

/// All files up to a few folders deep, so an export can be chosen at any level.
fn files(dir: &Path, depth: u32, all: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() && depth > 0 => files(&e.path(), depth - 1, all),
            Ok(t) if t.is_file() && all.len() < 10_000 => all.push(e.path()),
            _ => {}
        }
    }
}

/// The settings files of the machines in a folder, without their checkpoints.
pub fn machines(path: &Path) -> Vec<PathBuf> {
    let candidate = |p: &Path| matches!(extension(p).as_str(), "vmcx" | "xml");
    if path.is_file() {
        return if candidate(path) { vec![path.to_path_buf()] } else { Vec::new() };
    }
    let mut all = Vec::new();
    files(path, 3, &mut all);
    all.retain(|p| {
        candidate(p)
            && !p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("Snapshots"))
            && read(p).is_ok()
    });
    all.sort();
    all
}

/// Finds a disk that Hyper-V knew by a Windows path.
fn locate(settings: &Path, windows_path: &str) -> Option<PathBuf> {
    let name = windows_path.rsplit(['\\', '/']).next()?;
    let own = settings.parent()?;
    let mut all = Vec::new();
    // An export has "Virtual Machines" and "Virtual Hard Disks" side by side.
    files(own, 1, &mut all);
    if let Some(up) = own.parent().filter(|_| own.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Virtual Machines"))) {
        files(up, 2, &mut all);
    }
    let near = all.into_iter().find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    near.or_else(|| Some(PathBuf::from(windows_path)).filter(|p| cfg!(windows) && p.is_file()))
}

/// The name of a disk without its ending. After a checkpoint, Hyper-V goes on
/// in a file with a long id behind the name.
pub fn disk_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let id = matches!(extension(path).as_str(), "avhd" | "avhdx").then(|| stem.rsplit_once('_')).flatten();
    match id {
        Some((name, id)) if !name.is_empty() && Uuid::parse_str(id).is_ok() => name.to_owned(),
        _ => stem.into_owned(),
    }
}

fn read(path: &Path) -> Result<(Value, bool)> {
    let size = fs::metadata(path)?.len();
    if size > 256 << 20 {
        return Err(Error::invalid(format!("{} is too large for a settings file.", path.display())));
    }
    let data = fs::read(path).map_err(|e| Error::io(format!("Could not read {}", path.display()), e))?;
    let (root, dirty) = if extension(path) == "xml" { (read_xml(&decode(&data))?, false) } else { read_vmcx(&data)? };
    match root.get("configuration") {
        Some(c) if c.get("properties").is_some() => Ok((c.clone(), dirty)),
        _ => Err(Error::invalid(format!("{} does not describe a Hyper-V machine.", path.display()))),
    }
}

// ---- Settings ----------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Found {
    pub config: VmConfig,
    /// What the user should know before importing.
    pub issues: Vec<String>,
    /// Names of the switches, in the order of the adapters.
    pub switches: Vec<Option<String>>,
    /// The disks to copy: the drive's index and the file.
    pub disks: Vec<(usize, PathBuf)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Hints {
    pub guest: Option<GuestOs>,
    pub arch: Option<GuestArch>,
}

/// Hyper-V does not store which system is inside.
fn guess_guest(c: &Value) -> GuestOs {
    let mut words = format!("{} {}", c.text("properties/name").unwrap_or(""), c.text("properties/notes").unwrap_or(""));
    for (_, d) in c.children() {
        for (_, controller) in d.children() {
            for (_, drive) in controller.children() {
                words.push_str(drive.text("pathname").and_then(|p| p.rsplit('\\').next()).unwrap_or(""));
            }
        }
    }
    let words = words.to_lowercase();
    let any = |all: &[&str]| all.iter().any(|w| words.contains(w));
    if any(&["ubuntu", "debian", "fedora", "linux", "centos", "rhel", "suse", "arch", "alpine", "rocky", "kali", "mint"]) {
        GuestOs::Linux
    } else if any(&["win", "server 20", "2008", "2012", "2016", "2019", "2022", "2025", "sql", "exchange", "dc0"]) {
        GuestOs::Windows
    } else {
        GuestOs::Other
    }
}

pub fn inspect(path: &Path, hints: Hints) -> Result<Found> {
    let (c, dirty) = read(path)?;
    let mut issues = Vec::new();
    if dirty {
        issues.push(
            "The settings file was in use when it was copied, so the newest changes may be missing. Exporting the \
             machine in Hyper-V Manager gives a clean one."
                .to_owned(),
        );
    }
    let guest = hints.guest.filter(|g| *g != GuestOs::MacOs).unwrap_or_else(|| guess_guest(&c));
    let bios = c.int("properties/subtype").unwrap_or(0) == 0;
    let arch = hints.arch.filter(|_| !bios).unwrap_or(GuestArch::X86_64);
    let device = |id: &str| c.get(&format!("_{id}_"));
    let firmware = device("ac6b8dc1-3257-4a70-b1b2-a9c9215659ad");
    let mut security = Security {
        secure_boot: !bios && firmware.and_then(|f| f.is("secure_boot_enabled")).unwrap_or(false),
        // The manifest names a TPM in every machine, so it does not count.
        tpm: !bios && c.has("tpm"),
        // Windows is installed already.
        skip_windows_check: false,
    };
    if security.tpm {
        issues.push(
            "The contents of the TPM stay in Hyper-V, so the machine gets a new one. If BitLocker is on, have the \
             recovery key ready."
                .to_owned(),
        );
    }
    if security.secure_boot && arch == GuestArch::Arm64 {
        security.secure_boot = false;
        issues.push("Secure Boot is turned off, because ARM guests cannot use it here.".into());
    } else if security.secure_boot {
        issues.push("Secure Boot is on, but QEMU's firmware has no keys, so it does not check what starts.".into());
    }
    let engine = if arch == GuestArch::host() && guest == GuestOs::Linux && !bios && security == Security::default() {
        EngineKind::Apple
    } else {
        EngineKind::Qemu
    };
    if arch != GuestArch::host() {
        issues.push("This machine is for another processor type than this Mac has. It runs, but much slower.".into());
    }

    let mut config = VmConfig {
        version: CONFIG_VERSION,
        id: Uuid::new_v4(),
        name: c.text("properties/name").unwrap_or("Imported machine").chars().filter(|c| !c.is_control()).take(100).collect(),
        notes: c.text("properties/notes").unwrap_or("").to_owned(),
        created_ms: now_ms(),
        guest,
        engine,
        arch,
        boot: if bios { Boot::Bios } else { Boot::Efi },
        security,
        processor: Processor {
            count: c.int("settings/processors/count").unwrap_or(1).clamp(1, 256) as u32,
            nested: c.is("settings/processors/nested_virtualization/enabled").unwrap_or(false),
            weight: c.int("settings/processors/weight").unwrap_or(100).clamp(1, 10_000) as u32,
        },
        memory: memory(&c),
        drives: Vec::new(),
        nics: Vec::new(),
        serial: None,
        display: Display::default(),
        audio: true,
        clipboard: true,
        shares: Vec::new(),
        rosetta: false,
        integration: Integration::default(),
        checkpoints: checkpoints(&c),
        automation: automation(&c),
        parent_checkpoint: None,
        pending_restore_image: None,
        clipboard_devices: false,
        usb_drives: true,
        usb_port: false,
    };
    let on = |id: &str, normally: bool| device(id).and_then(|d| d.is("Enabled")).unwrap_or(normally);
    config.integration = Integration {
        shutdown: on("9f8233ac-be49-4c79-8ee3-e7e1985b2077", true),
        time_sync: on("2497f4de-e9fa-4204-80e4-4b75c46419c0", true),
        heartbeat: on("84eaae65-2f2e-45f5-9bb5-0e857dc8eb47", true),
        data_exchange: on("2a34b1c2-fd73-4043-8a5b-dd2159bc743f", true),
        backup: on("5ced1297-4598-4915-a5fc-ad21bb4d02a4", true),
        guest_files: on("6c09bb55-d683-4da0-8931-c9bf705f6480", false),
    };
    let ports = device("8e3a359f-559a-4b6a-98a9-1690a6100ed7");
    if ["port0/connection", "port1/connection"].iter().any(|p| ports.is_some_and(|d| d.text(p).is_some())) {
        config.serial = Some(SerialPort::Socket { path: "serial.sock".into() });
        issues.push("The serial port becomes a Unix socket called serial.sock in the machine's folder.".into());
    }

    let mut disks = Vec::new();
    drives(&c, path, &mut config, &mut disks, &mut issues);
    let switches = adapters(&c, &mut config, &mut issues);
    if guest == GuestOs::Windows && !bios {
        issues.push(
            "Windows only looks for the drives it had in Hyper-V. If it does not start, run \"bcdedit /set safeboot \
             minimal\" in Hyper-V first, start it here once, and then run \"bcdedit /deletevalue safeboot\"."
                .to_owned(),
        );
    }
    if c.int("global_settings/snapshots/list/size").unwrap_or(0) > 0 {
        issues.push("The checkpoints stay behind. The machine is imported as it is now.".into());
    }
    let when = |what: &str| c.int(&format!("properties/last_powered_{what}_time")).unwrap_or(0);
    // Saving counts as off, but the memory is in the file next to the settings,
    // which has some 50 KB otherwise.
    let saved = fs::metadata(path.with_extension("VMRS")).or_else(|_| fs::metadata(path.with_extension("vmrs")));
    if when("on") > when("off") || saved.is_ok_and(|m| m.len() > 1 << 20) {
        issues.push(
            "The machine was running or saved when it was exported. Here it starts as after a power failure, without \
             what was only in its memory. Exporting it after a shutdown is safer."
                .into(),
        );
    }
    Ok(Found { config, issues, switches, disks })
}

/// All devices, in the order in which Hyper-V lists them.
fn devices(c: &Value) -> Vec<&(String, Value)> {
    let order: Vec<String> = c
        .get("manifest")
        .map_or(&[][..], Value::children)
        .iter()
        .filter_map(|(_, d)| Some(format!("_{}_", d.text("instance")?)))
        .collect();
    let mut all: Vec<_> = c.children().iter().collect();
    all.sort_by_key(|(n, _)| order.iter().position(|o| o.eq_ignore_ascii_case(n)).unwrap_or(usize::MAX));
    all
}

/// Older versions only had the standard ones, and nothing to choose.
fn checkpoints(c: &Value) -> CheckpointPolicy {
    let kind = c.int("global_settings/snapshots/user_type");
    CheckpointPolicy {
        enabled: kind != Some(2),
        kind: if kind == Some(5) { CheckpointKind::Standard } else { CheckpointKind::Production },
        automatic: c.is("global_settings/snapshots/enable_automatic").unwrap_or(false),
    }
}

fn memory(c: &Value) -> Memory {
    let mib = |name: &str, or: u64| {
        c.int(&format!("settings/memory/bank/{name}")).and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0).unwrap_or(or)
    };
    let startup = mib("size", 1024).max(32);
    let dynamic = c.is("settings/memory/bank/dynamic_memory_enabled").unwrap_or(false);
    let normal = Memory::default();
    Memory {
        startup_mib: startup,
        dynamic,
        minimum_mib: if dynamic { mib("reservation", startup).clamp(32, startup) } else { normal.minimum_mib.min(startup) },
        // Hyper-V's 1 TB stands for "as much as there is".
        maximum_mib: if dynamic {
            Some(mib("limit", startup)).filter(|m| *m < 1 << 20).unwrap_or(startup * 4).max(startup)
        } else {
            normal.maximum_mib.max(startup)
        },
        weight: (mib("priority", 5000) / 100).min(100) as u8,
    }
}

fn automation(c: &Value) -> Automation {
    let power = |w: &str| c.int(&format!("global_settings/power/{w}"));
    Automation {
        start: match power("host_startup/action") {
            Some(0) => StartAction::Nothing,
            Some(2) => StartAction::Always,
            _ => StartAction::IfWasRunning,
        },
        // Stored in units of 100 ns.
        start_delay_s: (power("host_startup/delay").unwrap_or(0) / 10_000_000).clamp(0, 86_400) as u32,
        stop: match power("host_shutdown/action") {
            Some(0) => StopAction::TurnOff,
            Some(2) => StopAction::ShutDown,
            _ => StopAction::Save,
        },
    }
}

fn drives(c: &Value, path: &Path, config: &mut VmConfig, disks: &mut Vec<(usize, PathBuf)>, issues: &mut Vec<String>) {
    let old = config.guest == GuestOs::Windows || config.boot == Boot::Bios;
    let pc = config.engine == EngineKind::Qemu && config.arch == GuestArch::X86_64;
    let mut hard = Vec::new();
    let mut dvds = Vec::new();
    let mut floppies = Vec::new();
    let numbered = |v: &Value, name: &str| -> Vec<Value> {
        let mut all: Vec<_> = v
            .children()
            .iter()
            .filter_map(|(n, v)| Some((n.to_ascii_lowercase().strip_prefix(name)?.parse::<u32>().ok()?, v.clone())))
            .collect();
        all.sort_by_key(|(n, _)| *n);
        all.into_iter().map(|(_, v)| v).collect()
    };
    // The IDE controller comes first, because it has the disk a BIOS starts.
    let ide = "_83f8638b-8dca-4152-9eda-2ca8b33039b4_";
    let mut devices = devices(c);
    devices.sort_by_key(|(n, _)| !n.eq_ignore_ascii_case(ide));
    for (_, d) in devices {
        for drive in numbered(d, "controller").iter().flat_map(|k| numbered(k, "drive")) {
            let kind = drive.text("type").unwrap_or("").to_ascii_uppercase();
            let file = drive.text("pathname");
            let found = file.and_then(|f| locate(path, f));
            match (kind.as_str(), file) {
                ("VHD", Some(f)) => {
                    let mut x = Drive::new(DriveKind::Hard, Bus::Virtio, None);
                    x.max_iops = drive.int("iops_limit").and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
                    if found.is_none() {
                        issues.push(format!("The disk {f} was not found next to the settings. The machine comes without it."));
                        continue;
                    }
                    hard.push((x, found));
                }
                ("ISO", _) => {
                    if let (Some(f), None) = (file, &found) {
                        issues.push(format!("The image {f} was not found, so the DVD drive is empty."));
                    }
                    let mut x = Drive::new(DriveKind::Dvd, Bus::Usb, found);
                    x.read_only = true;
                    dvds.push(x);
                }
                // An export does not contain it.
                ("VFD", Some(f)) if found.is_none() => {
                    issues.push(format!("The floppy disk {f} was not found next to the settings. The machine comes without it."));
                }
                ("VFD", _) if config.boot == Boot::Bios && floppies.is_empty() && found.is_some() => {
                    floppies.push(Drive::new(DriveKind::Floppy, Bus::Ide, found));
                }
                ("" | "NONE" | "VFD", _) => {}
                (_, Some(f)) => issues.push(format!("The drive {f} is a physical one and stays behind.")),
                _ => {}
            }
        }
    }
    let mut slots = if !pc { 0 } else if config.boot == Boot::Bios { 4 } else { 6 };
    let mut place = |x: &mut Drive, wants: bool, otherwise: Bus| {
        x.bus = if wants && slots > 0 {
            slots -= 1;
            Bus::Ide
        } else {
            otherwise
        };
    };
    for (mut x, file) in hard {
        place(&mut x, old, if old { Bus::Nvme } else { Bus::Virtio });
        if config.engine == EngineKind::Apple && x.max_iops.take().is_some() {
            issues.push("Apple's engine cannot limit drives, so the limits are gone.".into());
        }
        x.path = Some(PathBuf::new());
        disks.extend(file.map(|f| (config.drives.len(), f)));
        config.drives.push(x);
    }
    // Every generation 1 machine has a DVD drive; one is enough when empty.
    for mut x in dvds {
        if x.path.is_none() && config.drives.iter().any(|d| d.kind == DriveKind::Dvd) {
            continue;
        }
        place(&mut x, config.boot == Boot::Bios, Bus::Usb);
        config.drives.push(x);
    }
    config.drives.extend(floppies);
}

/// The rules of a port, which Hyper-V stores as its switch uses them.
fn rules(name: &str, adapter: &Value, issues: &mut Vec<String>) -> PortPolicy {
    let mut p = PortPolicy::default();
    let data = |feature: &str| -> Option<&[u8]> {
        let all = adapter.get(&format!("Connection/Feature_{feature}"))?.children();
        all.iter().find_map(|(n, v)| n.to_ascii_lowercase().starts_with("setting_").then(|| v.bytes("Data"))?)
    };
    let num = |d: &[u8], at: usize, len: usize| {
        d.get(at..at + len).map_or(0, |b| b.iter().rev().fold(0u64, |n, b| n << 8 | u64::from(*b)))
    };
    if let Some(d) = data("952C5004-4465-451C-8CB8-FA9AB382B773") {
        match (num(d, 0, 4), num(d, 4, 2)) {
            (1, vlan @ 1..=4094) => p.vlan = Some(vlan as u16),
            (0 | 1, _) => {}
            (2, _) => issues.push(format!("\"{name}\" carried several VLANs at once, which switches here cannot do. It comes without a VLAN.")),
            _ => issues.push(format!("\"{name}\" had a private VLAN, which switches here do not have. Its setting \"Protected\" is similar.")),
        }
    }
    if let Some(d) = data("24AD3CE1-69BD-4978-B2AC-DAAD389D699C") {
        p.max_mbps = Some(num(d, 16, 8).div_ceil(1_000_000)).filter(|n| *n > 0).map(|n| n.min(u64::from(u32::MAX)) as u32);
        if num(d, 0, 8) > 0 || num(d, 8, 8) > 0 {
            issues.push(format!("\"{name}\" had a part of the network set aside for it. Switches here can only limit an adapter."));
        }
    }
    if let Some(d) = data("776E0BA7-94A1-41C8-8F28-951F524251B5") {
        let on = |at: usize| d.get(at) == Some(&1);
        (p.allow_mac_spoofing, p.dhcp_guard, p.router_guard) = (on(0), on(1), on(2));
        p.mirroring = match d.get(3) {
            Some(1) => Mirroring::Destination,
            Some(2) => Mirroring::Source,
            _ => Mirroring::None,
        };
    }
    p
}

fn adapters(c: &Value, config: &mut VmConfig, issues: &mut Vec<String>) -> Vec<Option<String>> {
    let pc = config.engine == EngineKind::Qemu && config.arch == GuestArch::X86_64;
    let old = config.guest == GuestOs::Windows || config.boot == Boot::Bios;
    // The older kind are slots of one device, of which most are empty.
    let mut all: Vec<(&Value, String, String, bool)> = Vec::new();
    for (_, d) in devices(c) {
        if let Some(mac) = d.text("MacAddress") {
            let mac = mac.chars().filter(char::is_ascii_hexdigit).collect();
            all.push((d, d.text("FriendlyName").unwrap_or("Network adapter").to_owned(), mac, false));
        }
        for (n, card) in d.children() {
            if n.to_ascii_lowercase().starts_with("ethernet_card") && card.is("is_attached") == Some(true) {
                let mac = card.bytes("mac_address").unwrap_or(&[]).iter().map(|b| format!("{b:02x}")).collect();
                all.push((card, card.text("friendly_name").unwrap_or("Network adapter").to_owned(), mac, true));
            }
        }
    }
    let mut switches = Vec::new();
    for (d, name, digits, emulated) in all {
        let pairs: Vec<&str> = (0..digits.len() / 2).map(|i| &digits[i * 2..i * 2 + 2]).collect();
        let mac = pairs.join(":").to_lowercase();
        let good = parse_mac(&mac).is_ok_and(|m| m != [0; 6] && m[0] & 1 == 0)
            && !config.nics.iter().any(|n| n.mac == mac);
        config.nics.push(Nic {
            id: Uuid::new_v4(),
            policy: rules(&name, d, issues),
            name,
            switch: None,
            mac: if good { mac } else { random_mac() },
            legacy: pc && (old || emulated),
            forwards: Vec::new(),
        });
        let connected = d.is("IsConnected").unwrap_or(true);
        let switch = d.text("Connection/AltSwitchName").or_else(|| d.text("AltSwitchName"));
        switches.push(switch.filter(|_| connected).map(str::to_owned));
    }
    switches
}

#[cfg(test)]
mod tests;

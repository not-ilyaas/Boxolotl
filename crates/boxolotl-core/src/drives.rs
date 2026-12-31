//! USB sticks and drives of this Mac that a running machine can have for itself.
//!
//! macOS's own `diskutil` knows them, takes their volumes from the Mac and gives
//! them back. The Mac's own disk must never get here, so whatever is not certain
//! counts as a reason to leave a drive out.

use crate::store::Paths;
use crate::{Error, Result};
use plist::{Dictionary, Value};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbDrive {
    /// macOS's name for it, such as `disk4`. Another drive can have it later.
    pub id: String,
    pub name: String,
    pub size: u64,
    /// Bytes that it reads and writes at once.
    pub sector: u32,
    pub volumes: Vec<String>,
    /// It has a switch against writing, like some cards.
    pub locked: bool,
}

impl UsbDrive {
    /// Whether it is still the drive that somebody chose, and not the next one
    /// in the same port.
    pub fn is(&self, other: &Self) -> bool {
        (&self.id, &self.name, self.size) == (&other.id, &other.name, other.size)
    }
    /// The whole drive, without the Mac's own cache in between.
    pub fn device(&self) -> String {
        format!("/dev/r{}", self.id)
    }
}

/// Where macOS keeps its tools for disks. The tests bring their own ones, but
/// never on a Mac that runs real machines.
pub fn tool(name: &str) -> Result<PathBuf> {
    if cfg!(target_os = "macos") && std::env::var_os("BOXOLOTL_PREVIEW").is_none() {
        let folder = if name == "diskutil" { "/usr/sbin" } else { "/usr/libexec" };
        return Ok(PathBuf::from(folder).join(name));
    }
    std::env::var_os("BOXOLOTL_DISK_TOOLS")
        .map(|d| PathBuf::from(d).join(name))
        .ok_or_else(|| Error::unsupported("USB drives need a real machine on a Mac."))
}

fn diskutil(args: &[&str]) -> Result<Output> {
    let mut c = Command::new(tool("diskutil")?);
    c.args(args).stdin(Stdio::null()).output().map_err(|e| Error::io("macOS's disk tool did not start", e))
}

fn ask(args: &[&str]) -> Result<Dictionary> {
    let o = diskutil(args)?;
    plist::from_bytes::<Value>(&o.stdout)
        .ok()
        .and_then(Value::into_dictionary)
        .filter(|_| o.status.success())
        .ok_or_else(|| Error::new("diskutil", format!("macOS did not say which drives there are. {}", last_words(&o))))
}

fn last_words(o: &Output) -> String {
    let all = [&o.stderr, &o.stdout].map(|b| String::from_utf8_lossy(b).into_owned());
    all.iter().find_map(|s| s.lines().rfind(|l| !l.trim().is_empty())).unwrap_or("").trim().to_owned()
}

/// `disk4` for `disk4s2`, and nothing for any other word.
fn whole(name: &str) -> Option<&str> {
    let digits = name.strip_prefix("disk")?;
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let rest = &digits[end..];
    (end > 0 && (rest.is_empty() || rest.starts_with('s'))).then(|| &name[..4 + end])
}

fn is_whole(name: &str) -> bool {
    whole(name) == Some(name)
}

/// Every text under one of these keys, however deep.
fn texts<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a str>) {
    match v {
        Value::Array(all) => all.iter().for_each(|v| texts(v, key, out)),
        Value::Dictionary(d) => {
            for (k, v) in d {
                match v {
                    Value::String(s) if k == key => out.push(s),
                    _ => texts(v, key, out),
                }
            }
        }
        _ => {}
    }
}

fn found<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    texts(v, key, &mut out);
    out
}

/// What `diskutil list` says about one disk. An APFS container is a disk of its
/// own that lies on parts of others.
struct Entry<'a> {
    all: &'a Value,
    id: &'a str,
    on: Vec<&'a str>,
}

fn entries(list: &Dictionary) -> Vec<Entry<'_>> {
    let Some(all) = list.get("AllDisksAndPartitions").and_then(Value::as_array) else { return Vec::new() };
    let one = |all| {
        let d = Value::as_dictionary(all)?;
        let on = d.get("APFSPhysicalStores").map_or_else(Vec::new, |s| found(s, "DeviceIdentifier"));
        let on = on.into_iter().filter_map(whole).collect();
        Some(Entry { all, id: d.get("DeviceIdentifier")?.as_string()?, on })
    };
    all.iter().filter_map(one).collect()
}

/// Where the disk's volumes are open on the Mac.
fn mounted<'a>(e: &Entry<'a>) -> Vec<&'a str> {
    let mut at = found(e.all, "MountPoint");
    // macOS runs from a snapshot of its volume.
    at.extend(found(e.all, "SnapshotMountPoint"));
    at
}

/// The disks that macOS itself runs from.
fn system(all: &[Entry]) -> Result<Vec<String>> {
    let unknown = || Error::new("diskutil", "macOS did not say which disk it runs from, so no drive is offered.");
    let mut out = Vec::new();
    for e in all {
        if mounted(e).iter().any(|m| *m == "/" || m.starts_with("/System/")) {
            let container = e.all.as_dictionary().is_some_and(|d| d.contains_key("APFSVolumes"));
            if container && e.on.is_empty() {
                return Err(unknown());
            }
            out.push(e.id.to_owned());
            out.extend(e.on.iter().map(|s| (*s).to_owned()));
        }
    }
    if out.is_empty() { Err(unknown()) } else { Ok(out) }
}

/// The drive itself, and the containers that lie on it.
fn parts<'a, 'b>(id: &'b str, all: &'b [Entry<'a>]) -> impl Iterator<Item = &'b Entry<'a>> {
    all.iter().filter(move |e| e.id == id || e.on.contains(&id))
}

fn volumes(id: &str, all: &[Entry]) -> Vec<String> {
    let mut names: Vec<String> = parts(id, all).flat_map(|e| found(e.all, "VolumeName")).map(|n| n.trim().to_owned()).collect();
    // Every drive with a modern partition table can have this one.
    names.retain(|n| !n.is_empty() && n != "EFI");
    names.dedup();
    names
}

fn describe(info: &Dictionary, id: &str, volumes: Vec<String>) -> Option<UsbDrive> {
    let is = |key: &str| info.get(key).and_then(Value::as_boolean);
    let text = |key: &str| info.get(key).and_then(Value::as_string).unwrap_or("").trim();
    let number = |key: &str| info.get(key).and_then(Value::as_unsigned_integer);
    let right = text("DeviceIdentifier") == id && is("WholeDisk") == Some(true) && is("Internal") == Some(false);
    if !right || text("VirtualOrPhysical") == "Virtual" || text("BusProtocol") == "Disk Image" {
        return None;
    }
    let sector = number("DeviceBlockSize").and_then(|n| u32::try_from(n).ok());
    Some(UsbDrive {
        id: id.to_owned(),
        name: [text("MediaName"), text("IORegistryEntryName"), "USB drive"].into_iter().find(|n| !n.is_empty())?.to_owned(),
        size: number("Size").or_else(|| number("TotalSize")).filter(|n| *n > 0)?,
        sector: sector.filter(|n| n.is_power_of_two() && (512..=32768).contains(n)).unwrap_or(512),
        volumes,
        locked: is("WritableMedia") == Some(false),
    })
}

/// The drives outside this Mac, without the one that macOS may run from.
pub fn list() -> Result<Vec<UsbDrive>> {
    let everything = ask(&["list", "-plist"])?;
    let outside = ask(&["list", "-plist", "external", "physical"])?;
    let all = entries(&everything);
    let system = system(&all).or_else(|e| {
        let inside = ask(&["info", "-plist", "/"])?.get("Internal").and_then(Value::as_boolean);
        // Then it is certainly none of the drives outside.
        if inside == Some(true) { Ok(Vec::new()) } else { Err(e) }
    })?;
    let ids = outside.get("WholeDisks").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_string);
    let ids = ids.filter(|id| is_whole(id) && !system.iter().any(|s| s == id));
    // One that was pulled out meanwhile has nothing to say any more.
    Ok(ids.filter_map(|id| describe(&ask(&["info", "-plist", id]).ok()?, id, volumes(id, &all))).collect())
}

pub fn find(wanted: &UsbDrive) -> Result<UsbDrive> {
    let gone = || Error::not_found(format!("\"{}\" is not connected to this Mac any more.", wanted.name));
    list()?.into_iter().find(|d| d.is(wanted)).ok_or_else(gone)
}

/// Takes the drive's volumes away from the Mac. Never by force, because someone
/// may still be writing to them.
pub fn unmount(d: &UsbDrive) -> Result<()> {
    let busy = |why: &str| {
        let what = format!("This Mac still uses \"{}\". Close the files and programs that need it, and try again.", d.name);
        Err(Error::new("busy", format!("{what} {why}").trim_end()))
    };
    let list = ask(&["list", "-plist"])?;
    for e in parts(&d.id, &entries(&list)).filter(|e| !mounted(e).is_empty()) {
        let o = diskutil(&["unmountDisk", e.id])?;
        if !o.status.success() {
            return busy(&format!("macOS says: {}", last_words(&o)));
        }
    }
    let list = ask(&["list", "-plist"])?;
    if parts(&d.id, &entries(&list)).any(|e| !mounted(e).is_empty()) { busy("") } else { Ok(()) }
}

/// Whoever holds this file has the drive.
pub fn claim(paths: &Paths, d: &UsbDrive) -> Result<File> {
    if !is_whole(&d.id) {
        return Err(Error::invalid(format!("\"{}\" is not a drive.", d.id)));
    }
    let f = File::create(claims(paths, &d.id)).map_err(|e| Error::io("Could not reserve the drive", e))?;
    // The last one may still be giving it back.
    let end = Instant::now() + Duration::from_secs(8);
    while f.try_lock().is_err() {
        if Instant::now() > end {
            return Err(Error::state(format!("A machine already has \"{}\".", d.name)));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(f)
}

fn claims(paths: &Paths, id: &str) -> PathBuf {
    paths.run_dir().join(format!("usb-{id}.lock"))
}

/// Waits until no machine has the drive any more, and gives it back to the Mac.
/// This runs in a process of its own, so that it also happens after a crash.
pub fn give_back(paths: &Paths, id: &str) -> Result<()> {
    if !is_whole(id) {
        return Err(Error::invalid("That is not a drive."));
    }
    let f = File::open(claims(paths, id))?;
    f.lock()?;
    for _ in 0..5 {
        if diskutil(&["mountDisk", id])?.status.success() {
            break;
        }
        // The machine's last hold on it can take a moment to go.
        std::thread::sleep(Duration::from_secs(1));
    }
    let list = ask(&["list", "-plist"])?;
    for e in parts(id, &entries(&list)).filter(|e| e.id != id) {
        diskutil(&["mountDisk", e.id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(xml: &str) -> Dictionary {
        let all = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>{xml}</dict></plist>");
        plist::from_bytes::<Value>(all.as_bytes()).unwrap().into_dictionary().unwrap()
    }
    fn text(k: &str, v: &str) -> String {
        format!("<key>{k}</key><string>{v}</string>")
    }
    fn container(id: &str, on: &str, volumes: &[(&str, &str)]) -> String {
        let of = |(name, at): &(&str, &str)| {
            let at = if at.is_empty() { String::new() } else { text("MountPoint", at) };
            format!("<dict>{at}{}</dict>", text("VolumeName", name))
        };
        let on = if on.is_empty() { String::new() } else { format!("<dict>{}</dict>", text("DeviceIdentifier", on)) };
        format!(
            "<dict><key>APFSPhysicalStores</key><array>{on}</array><key>APFSVolumes</key><array>{}</array>{}</dict>",
            volumes.iter().map(of).collect::<String>(),
            text("DeviceIdentifier", id)
        )
    }
    fn plain(id: &str, volumes: &[&str]) -> String {
        let parts: String = volumes.iter().map(|v| format!("<dict>{}</dict>", text("VolumeName", v))).collect();
        format!("<dict>{}<key>Partitions</key><array>{parts}</array></dict>", text("DeviceIdentifier", id))
    }
    fn listed(all: &[String]) -> Dictionary {
        dict(&format!("<key>AllDisksAndPartitions</key><array>{}</array>", all.concat()))
    }

    #[test]
    fn names_of_disks_are_read_strictly() {
        assert_eq!(whole("disk4"), Some("disk4"));
        assert_eq!(whole("disk12s3s1"), Some("disk12"));
        for bad in ["", "disk", "disks1", "rdisk4", "disk4 ", "disk4/../disk0", "/dev/disk4", "disk-1", "force"] {
            assert!(!is_whole(bad), "{bad}");
        }
    }

    #[test]
    fn the_disk_macos_runs_from_is_known() {
        let own = container("disk3", "disk0s2", &[("Macintosh HD", ""), ("Data", "/System/Volumes/Data")]);
        let stick = plain("disk4", &["EFI", "PHOTOS"]);
        let l = listed(&[plain("disk0", &[]), own, stick]);
        let all = entries(&l);
        assert_eq!(system(&all).unwrap(), ["disk3", "disk0"]);
        assert_eq!(volumes("disk4", &all), ["PHOTOS"]);

        // macOS on a drive outside, whose container is another disk.
        let outside = container("disk5", "disk4s2", &[("Work", "/")]);
        let l = listed(&[plain("disk4", &["EFI"]), outside]);
        let all = entries(&l);
        assert_eq!(system(&all).unwrap(), ["disk5", "disk4"]);
        assert_eq!(volumes("disk4", &all), ["Work"]);
    }

    #[test]
    fn without_certainty_there_are_no_drives() {
        let nameless = container("disk3", "", &[("Data", "/System/Volumes/Data")]);
        for l in [listed(&[plain("disk4", &["PHOTOS"])]), listed(&[nameless]), dict("")] {
            assert_eq!(system(&entries(&l)).unwrap_err().code, "diskutil");
        }
    }

    #[test]
    fn only_whole_drives_outside_the_mac_count() {
        let info = |change: &[(&str, &str)]| {
            let mut all = vec![
                ("DeviceIdentifier", "<string>disk4</string>"),
                ("WholeDisk", "<true/>"),
                ("Internal", "<false/>"),
                ("VirtualOrPhysical", "<string>Physical</string>"),
                ("BusProtocol", "<string>USB</string>"),
                ("MediaName", "<string>Ultra </string>"),
                ("Size", "<integer>31000000000</integer>"),
                ("DeviceBlockSize", "<integer>512</integer>"),
                ("WritableMedia", "<true/>"),
            ];
            for (k, v) in change {
                all.retain(|(x, _)| x != k);
                if !v.is_empty() {
                    all.push((k, v));
                }
            }
            describe(&dict(&all.iter().map(|(k, v)| format!("<key>{k}</key>{v}")).collect::<String>()), "disk4", Vec::new())
        };
        let d = info(&[]).unwrap();
        assert_eq!((d.name.as_str(), d.size, d.sector, d.locked), ("Ultra", 31_000_000_000, 512, false));
        assert_eq!(d.device(), "/dev/rdisk4");
        assert!(info(&[("WritableMedia", "<false/>")]).unwrap().locked);
        assert_eq!(info(&[("MediaName", ""), ("DeviceBlockSize", "<integer>4096</integer>")]).unwrap().name, "USB drive");
        for bad in [
            ("Internal", "<true/>"),
            ("Internal", ""),
            ("WholeDisk", "<false/>"),
            ("WholeDisk", ""),
            ("DeviceIdentifier", "<string>disk0</string>"),
            ("VirtualOrPhysical", "<string>Virtual</string>"),
            ("BusProtocol", "<string>Disk Image</string>"),
            ("Size", "<integer>0</integer>"),
        ] {
            assert_eq!(info(&[bad]), None, "{bad:?}");
        }
    }
}

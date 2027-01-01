//! Ready-made machines: disks that Ubuntu and Fedora publish with the system
//! already on them. A small disc tells the system its name and its user at the
//! first start, in the form that cloud-init reads ("NoCloud").

mod crypt;

use crate::disk::{self, Format, Progress, iso};
use crate::model::GuestArch;
use crate::{Error, Result, web};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// The smallest disk that leaves room for more than the system.
pub const LEAST_GIB: u64 = 10;
/// The same with a desktop.
pub const LEAST_DESKTOP_GIB: u64 = 25;
const UBUNTU: &str = "26.04";
/// The first start still has much to say after it has asked for the user's name.
/// This clears the screen and asks again, unless someone has answered already:
/// then "agetty" is gone. It has to wait for the end of cloud-init, which waits
/// for this command, and only looks matter here.
const ASK_AGAIN: &str = "systemd-run --no-block --collect --unit=boxolotl-login --property=After=cloud-init.target \
     sh -c 'if pgrep -t tty1 agetty; then systemctl restart getty@tty1.service; fi' || true";

/// Installs the desktop at the first start, since nobody publishes a disk that has
/// one and also reads our disc.
const DESKTOP: &str = include_str!("ready/desktop.sh");
const DESKTOP_SERVICE: &str = include_str!("ready/desktop.service");

/// What the machine's notes say until the desktop is there.
pub const DESKTOP_COMES: &str = " The desktop is installed at the first start, which can take 10 to 30 minutes.";

/// The notes of a machine that has been used. Earlier versions named another time.
pub fn settled(notes: &str) -> String {
    let start = " The desktop is installed at the first start, which can take ";
    let Some((before, rest)) = notes.split_once(start) else { return notes.into() };
    format!("{before}{}", rest.split_once('.').map_or("", |(_, after)| after))
}

/// Puts both in their places. This runs before the screen asks for a name.
fn set_up_desktop() -> String {
    format!(
        "mkdir -p /usr/local/sbin\n\
         cat > /usr/local/sbin/boxolotl-desktop <<'END OF FILE'\n{DESKTOP}END OF FILE\n\
         chmod 755 /usr/local/sbin/boxolotl-desktop\n\
         cat > /etc/systemd/system/boxolotl-desktop.service <<'END OF FILE'\n{DESKTOP_SERVICE}END OF FILE\n\
         systemctl daemon-reload\n\
         systemctl enable boxolotl-desktop.service\n\
         systemctl start --no-block boxolotl-desktop.service\n"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Distribution {
    Ubuntu,
    Fedora,
}

/// A published disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// For people, such as "Fedora 45".
    pub name: String,
    pub url: String,
    pub sha256: String,
}

fn hex_sum(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Distribution {
    pub const ALL: [Self; 2] = [Self::Ubuntu, Self::Fedora];

    pub fn id(self) -> &'static str {
        match self {
            Self::Ubuntu => "ubuntu",
            Self::Fedora => "fedora",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Ubuntu => "Ubuntu",
            Self::Fedora => "Fedora",
        }
    }

    /// Asks the publisher for the newest disk and what it must look like.
    pub fn find(self, arch: GuestArch) -> Result<Image> {
        match self {
            Self::Ubuntu => {
                let folder = format!("https://cloud-images.ubuntu.com/releases/{UBUNTU}/release/");
                ubuntu(&folder, &web::text(&format!("{folder}SHA256SUMS"))?, arch)
            }
            Self::Fedora => fedora(&web::text("https://fedoraproject.org/releases.json")?, arch),
        }
        .ok_or_else(|| {
            Error::new("download", format!("{} does not list a disk that fits this machine right now. Try again later.", self.name()))
        })
    }

    /// What its members may do as an administrator, with their password.
    fn groups(self) -> [&'static str; 2] {
        match self {
            Self::Ubuntu => ["adm", "sudo"],
            Self::Fedora => ["adm", "wheel"],
        }
    }
}

fn ubuntu(folder: &str, sums: &str, arch: GuestArch) -> Option<Image> {
    let arch = match arch {
        GuestArch::Arm64 => "arm64",
        GuestArch::X86_64 => "amd64",
    };
    let file = format!("ubuntu-{UBUNTU}-server-cloudimg-{arch}.img");
    let (sum, _) = sums.lines().filter_map(|l| l.split_once(" *")).find(|(s, f)| *f == file && hex_sum(s))?;
    Some(Image { name: format!("Ubuntu {UBUNTU} LTS"), url: format!("{folder}{file}"), sha256: sum.to_lowercase() })
}

fn fedora(list: &str, arch: GuestArch) -> Option<Image> {
    #[derive(Deserialize)]
    struct Entry {
        version: String,
        arch: String,
        link: String,
        #[serde(default)]
        sha256: Option<String>,
    }
    let arch = match arch {
        GuestArch::Arm64 => "aarch64",
        GuestArch::X86_64 => "x86_64",
    };
    let all: Vec<Value> = serde_json::from_str(list).ok()?;
    all.into_iter()
        .filter_map(|e| serde_json::from_value::<Entry>(e).ok())
        .filter(|e| e.arch == arch && e.link.starts_with("https://download.fedoraproject.org/"))
        .filter(|e| {
            let file = e.link.rsplit('/').next().unwrap_or("");
            file.starts_with("Fedora-Cloud-Base-Generic-") && file.ends_with(".qcow2")
        })
        // "46 Beta" is not a number, and not for everyone.
        .filter_map(|e| Some((e.version.parse::<u32>().ok()?, e.link, e.sha256.filter(|s| hex_sum(s))?)))
        .max_by_key(|(version, ..)| *version)
        .map(|(version, url, sum)| Image { name: format!("Fedora {version}"), url, sha256: sum.to_lowercase() })
}

/// The kept downloads of one distribution start like this.
fn prefix(d: Distribution, arch: GuestArch) -> String {
    let arch = match arch {
        GuestArch::Arm64 => "arm64",
        GuestArch::X86_64 => "x86_64",
    };
    format!("{}-{arch}-", d.id())
}

/// A task's progress between two points of a larger one, in percent.
pub(crate) fn between<T>(p: &mut Progress, from: u64, to: u64, work: impl FnOnce(&mut Progress) -> Result<T>) -> Result<T> {
    let report = &mut *p.report;
    let mut inner = |done: u64, total: u64| {
        let part = if total == 0 { 1.0 } else { (done as f64 / total as f64).min(1.0) };
        report(from * 100 + ((to - from) as f64 * 100.0 * part) as u64, 10_000);
    };
    work(&mut Progress { cancel: p.cancel, report: &mut inner })
}

pub(crate) fn sum_of(file: &Path, p: &mut Progress) -> Result<String> {
    let mut f = std::fs::File::open(file)?;
    let total = f.metadata()?.len();
    let (mut h, mut buf, mut done) = (Sha256::new(), vec![0; 1 << 20], 0);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        h.update(&buf[..n]);
        done += n as u64;
        p.step(done, total)?;
    }
}

/// Puts the published disk into a new one of `size`. Returns downloads in
/// `folder` that are out of date now.
pub fn install(
    d: Distribution,
    arch: GuestArch,
    i: &Image,
    folder: &Path,
    to: &Path,
    size: u64,
    p: &mut Progress,
) -> Result<Vec<PathBuf>> {
    let (file, old) = between(p, 0, 80, |p| fetch(d, arch, i, folder, p))?;
    between(p, 80, 100, |p| disk::convert(&file, to, Format::Raw, p))?;
    // The system takes the new room by itself when it starts.
    disk::resize(to, size, p)?;
    Ok(old)
}

/// Returns the disk's file in `folder`, and earlier ones that it replaces. What
/// is already there and right is not loaded again.
fn fetch(d: Distribution, arch: GuestArch, i: &Image, folder: &Path, p: &mut Progress) -> Result<(PathBuf, Vec<PathBuf>)> {
    std::fs::create_dir_all(folder)?;
    // One at a time, also when the app and the command line are both at it. The
    // lock ends with the file handle.
    let turn = std::fs::File::create(folder.join(".lock"))?;
    while let Err(e) = turn.try_lock() {
        if let std::fs::TryLockError::Error(e) = e {
            return Err(e.into());
        }
        p.step(0, 1)?;
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // Its sum is in the name, so a newer disk never continues an older download.
    let name = format!("{}{}", prefix(d, arch), &i.sha256[..16]);
    let (to, part) = (folder.join(format!("{name}.qcow2")), folder.join(format!("{name}.part")));
    if !to.is_file() {
        between(p, 0, 95, |p| web::download(&i.url, &part, &to, p))?;
    }
    if between(p, 95, 100, |p| sum_of(&to, p))? != i.sha256 {
        // Only ever a download of ours that nothing uses.
        std::fs::remove_file(&to)?;
        return Err(Error::corrupt(format!(
            "The download of {} was damaged on its way, so Boxolotl removed it. Try again.",
            i.name
        )));
    }
    let old = std::fs::read_dir(folder)?
        .flatten()
        .map(|e| e.path())
        .filter(|f| {
            let n = f.file_name().unwrap_or_default().to_string_lossy();
            n.starts_with(&prefix(d, arch)) && !n.starts_with(&name)
        })
        .collect();
    Ok((to, old))
}

/// Never shows up in messages or logs.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(secret)")
    }
}

/// Who uses the machine.
#[derive(Debug, Clone, Deserialize)]
pub struct Person {
    pub user: String,
    pub password: Secret,
    /// The public part of an SSH key.
    #[serde(default)]
    pub ssh_key: Option<String>,
    /// As Linux calls it, such as "us" or "de".
    #[serde(default)]
    pub keyboard: Option<String>,
    /// GNOME, as Ubuntu and Fedora Workstation have it.
    #[serde(default)]
    pub desktop: bool,
}

/// Users and groups that are in the systems already.
const TAKEN: &str = " root daemon bin sys sync games man lp mail news uucp proxy www-data backup list irc nobody nogroup \
    adm tty disk dialout fax voice cdrom floppy tape sudo audio dip operator src shadow utmp video sasl plugdev staff users \
    input sgx kvm render clock crontab messagebus syslog sshd polkitd uuidd landscape pollinate tcpdump tss lxd netdev \
    systemd-network systemd-resolve systemd-journal systemd-timesync systemd-oom systemd-coredump wheel mem kmem lock ftp \
    halt shutdown dbus chrony rpc sssd ";

pub fn check_user(name: &str) -> Result<()> {
    let mut b = name.bytes();
    let good = b.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && b.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && name.len() <= 32;
    if !good {
        return Err(Error::invalid(
            "A user name in Linux has up to 32 small letters, digits, - and _, and starts with a letter.",
        ));
    }
    if TAKEN.contains(&format!(" {name} ")) {
        return Err(Error::invalid(format!("Linux uses the name \"{name}\" itself. Choose another user name.")));
    }
    Ok(())
}

/// Accepts the one line of a public key.
pub fn check_key(key: &str) -> Result<&str> {
    let key = key.trim();
    if key.contains("PRIVATE KEY") {
        return Err(Error::invalid("This is a private key, which never leaves your Mac. Use the file that ends in .pub."));
    }
    let mut words = key.split(' ');
    let (kind, data) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let known = ["ssh-ed25519", "ssh-rsa"].contains(&kind) || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-");
    let base64 = data.len() >= 40 && data.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
    if !known || !base64 || key.chars().any(char::is_control) || key.len() > 16_384 {
        return Err(Error::invalid("This is not a public SSH key. It is one line that starts with ssh-ed25519 or ssh-rsa."));
    }
    Ok(key)
}

/// The public keys of the person at this Mac: the file's name and its content.
pub fn keys() -> Vec<(String, String)> {
    let Some(folder) = std::env::home_dir().map(|h| h.join(".ssh")) else { return Vec::new() };
    let mut all: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "pub"))
        .filter(|e| e.metadata().is_ok_and(|m| m.len() < 16_384))
        .filter_map(|e| {
            let key = std::fs::read_to_string(e.path()).ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), check_key(&key).ok()?.to_owned()))
        })
        .collect();
    all.sort();
    all
}

/// "My web server (new)" becomes "my-web-server-new".
fn host_name(machine: &str) -> String {
    let plain: String = machine.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let words: Vec<_> = plain.split('-').filter(|w| !w.is_empty()).collect();
    let mut s = words.join("-");
    s.truncate(63);
    let s = s.trim_end_matches('-');
    if s.is_empty() { "linux".into() } else { s.into() }
}

/// Where this Mac is, such as "Europe/Berlin".
fn time_zone() -> Option<String> {
    let to = std::fs::read_link("/etc/localtime").ok()?;
    let zone = to.to_str()?.split_once("zoneinfo/")?.1.to_owned();
    zone.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+-/".contains(&b)).then_some(zone)
}

impl Person {
    pub fn check(&self) -> Result<()> {
        check_user(&self.user)?;
        if self.password.0.is_empty() {
            return Err(Error::invalid("Choose a password. You need it to sign in to the machine."));
        }
        if self.password.0.len() > 256 || self.password.0.chars().any(char::is_control) {
            return Err(Error::invalid("The password is too long, or has characters that cannot be typed."));
        }
        if let Some(k) = &self.ssh_key {
            check_key(k)?;
        }
        if self.keyboard.as_ref().is_some_and(|k| !(2..=8).contains(&k.len()) || !k.bytes().all(|b| b.is_ascii_lowercase())) {
            return Err(Error::invalid("This is not the name of a keyboard layout."));
        }
        Ok(())
    }

    /// The disc for the first start. `connected`: the machine has a network.
    pub fn disc(&self, d: Distribution, id: Uuid, machine: &str, connected: bool) -> Result<Vec<u8>> {
        self.check()?;
        let mut user = json!({
            "name": self.user,
            "groups": d.groups(),
            "shell": "/bin/bash",
            "lock_passwd": false,
            "passwd": crypt::sha512(&self.password.0, &crypt::salt()),
        });
        if let Some(k) = &self.ssh_key {
            user["ssh_authorized_keys"] = json!([check_key(k)?]);
        }
        let mut c = json!({
            "users": [user],
            // Who has a key is not reachable with a password from outside.
            "ssh_pwauth": self.ssh_key.is_none(),
            "manage_etc_hosts": "localhost",
            // The screen is for signing in, not for hundreds of lines.
            "output": {"all": ">> /var/log/cloud-init-output.log"},
            "ssh": {"emit_keys_to_console": false},
            "no_ssh_fingerprints": true,
        });
        if let Some(k) = &self.keyboard {
            c["keyboard"] = json!({"layout": k});
        }
        if let Some(z) = time_zone() {
            c["timezone"] = json!(z);
        }
        let mut then = Vec::new();
        // For Shut Down, the addresses in the overview, and clean checkpoints.
        // Fedora has it already.
        if connected && d == Distribution::Ubuntu {
            c["package_update"] = json!(true);
            c["packages"] = json!(["qemu-guest-agent"]);
            then.push("systemctl start qemu-guest-agent.service");
        }
        if self.desktop {
            // "once" is also for a copy of the machine, which has it already.
            c["bootcmd"] = json!([["cloud-init-per", "once", "boxolotl-desktop", "sh", "-c", set_up_desktop()]]);
            // Fedora does not have this one before its desktop.
            if d == Distribution::Ubuntu {
                c["locale"] = json!("en_US.UTF-8");
            }
        } else {
            then.push(ASK_AGAIN);
        }
        if !then.is_empty() {
            c["runcmd"] = json!(then);
        }
        // Every JSON text is YAML as well, and needs no thought about quotes.
        let user = format!("#cloud-config\n{}\n", serde_json::to_string_pretty(&c)?);
        let (meta, network) = (meta_data(id, machine), network_config(connected));
        let mut files = vec![("meta-data", meta.as_bytes()), ("user-data", user.as_bytes())];
        if d == Distribution::Ubuntu {
            files.push(("network-config", network.as_bytes()));
        }
        Ok(iso::with_files("cidata", &files))
    }
}

/// The machine's identity. Another id makes cloud-init set the system up again.
fn meta_data(id: Uuid, machine: &str) -> String {
    json!({"instance-id": id, "local-hostname": host_name(machine)}).to_string() + "\n"
}

/// By itself, Ubuntu would only ever use the adapter of the first start, which a
/// copy of the machine does not have. Fedora takes any. And only with its MAC
/// address in the list that macOS keeps, forwarded ports find the machine without
/// the guest agent. Copies would also share one address without it.
fn network_config(connected: bool) -> String {
    json!({
        "version": 2,
        "ethernets": {"all": {"match": {"name": "e*"}, "dhcp4": true, "dhcp-identifier": "mac", "optional": !connected}},
    })
    .to_string()
        + "\n"
}

/// The same disc for a copy of the machine, or `None` if it is not one of ours.
/// The copy gets a host name and SSH keys of its own at its next start. The user
/// and the password stay, because cloud-init does not touch a user who exists.
pub fn renew(disc: &[u8], id: Uuid, machine: &str, connected: bool) -> Option<Vec<u8>> {
    let mut files = iso::files(disc)?;
    files.iter().find(|(name, _)| name == "meta-data")?;
    for (name, content) in &mut files {
        match name.as_str() {
            "meta-data" => *content = meta_data(id, machine).into(),
            "network-config" => *content = network_config(connected).into(),
            // Without a network, it would wait for these in vain.
            "user-data" if !connected => {
                let head = "#cloud-config\n";
                let text = std::str::from_utf8(content).ok()?.strip_prefix(head)?;
                let mut c: Value = serde_json::from_str(text).ok()?;
                let c = c.as_object_mut()?;
                c.remove("package_update");
                c.remove("packages");
                *content = format!("{head}{}\n", serde_json::to_string_pretty(c).ok()?).into();
            }
            _ => {}
        }
    }
    let files: Vec<_> = files.iter().map(|(name, content)| (name.as_str(), content.as_slice())).collect();
    Some(iso::with_files("cidata", &files))
}

/// Only for this user's eyes: a password can be guessed from what it holds.
pub fn write_disc(to: &Path, disc: &[u8]) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    std::io::Write::write_all(&mut o.open(to)?, disc)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn person(user: &str, password: &str) -> Person {
        Person { user: user.into(), password: Secret(password.into()), ssh_key: None, keyboard: Some("de".into()), desktop: false }
    }
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ1Wm0Xc3vYkq2mZr4bq0Vb1p7mXf0T3x1yQd9d2Jq5T me@mac";

    #[test]
    fn the_newest_disk_is_found_in_the_lists() {
        let (a, b, c) = ("a".repeat(64), "B".repeat(64), "c".repeat(64));
        let sums = format!(
            "{c} *ubuntu-26.04-server-cloudimg-arm64.img.zsync\n{a} *ubuntu-26.04-server-cloudimg-arm64.img\n\
             {b} *ubuntu-26.04-server-cloudimg-amd64.img\nshort *ubuntu-26.04-server-cloudimg-arm64.img\n"
        );
        let u = ubuntu("https://x/", &sums, GuestArch::Arm64).unwrap();
        assert_eq!((u.url.as_str(), u.sha256), ("https://x/ubuntu-26.04-server-cloudimg-arm64.img", a.clone()));
        assert_eq!(ubuntu("https://x/", &sums, GuestArch::X86_64).unwrap().sha256, "b".repeat(64));
        assert_eq!(ubuntu("https://x/", "<html>", GuestArch::Arm64), None);

        let at = |v: &str, file: &str| format!("https://download.fedoraproject.org/{v}/{file}");
        let entry = |v: &str, arch: &str, link: String| json!({"version": v, "arch": arch, "link": link, "sha256": a, "size": "5"});
        let generic = |v: &str| format!("Fedora-Cloud-Base-Generic-{v}-1.4.aarch64.qcow2");
        let list = json!([
            entry("46 Beta", "aarch64", at("46", &generic("46"))),
            entry("9", "aarch64", at("9", &generic("9"))),
            entry("45", "aarch64", at("45", "Fedora-Cloud-Base-UEFI-UKI-45-1.4.aarch64.qcow2")),
            entry("45", "aarch64", at("45", &generic("45"))),
            entry("47", "aarch64", format!("http://elsewhere/{}", generic("47"))),
            entry("48", "x86_64", at("48", &generic("48"))),
            json!({"version": "49", "arch": "aarch64", "link": at("49", &generic("49"))}),
            json!({"something": "new"}),
        ])
        .to_string();
        let f = fedora(&list, GuestArch::Arm64).unwrap();
        assert_eq!((f.name.as_str(), f.url), ("Fedora 45", at("45", &generic("45"))));
        assert_eq!(fedora("<html>", GuestArch::Arm64), None);
    }

    /// Before a release: cargo test -p boxolotl-core -- --ignored publishers
    #[test]
    #[ignore = "asks the real servers"]
    fn the_publishers_still_have_their_lists() {
        for d in Distribution::ALL {
            for arch in [GuestArch::Arm64, GuestArch::X86_64] {
                let i = d.find(arch).unwrap();
                let size = web::size(&i.url).unwrap();
                println!("{}: {} MB, {}", i.name, size >> 20, i.url);
                assert!((200 << 20..4 << 30).contains(&size), "{size}");
            }
        }
    }

    #[test]
    fn a_kept_download_is_checked_before_it_is_used() {
        let folder = std::env::temp_dir().join(format!("br-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut reports = Vec::new();
        let mut report = |a, b| reports.push((a, b));
        let mut p = Progress { cancel: &AtomicBool::new(false), report: &mut report };
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_owned();
        let i = Image { name: "Ubuntu".into(), url: "https://localhost:1/none".into(), sha256 };
        let kept = folder.join("ubuntu-arm64-ba7816bf8f01cfea.qcow2");
        for (f, content) in [(kept.clone(), "abc"), (folder.join("ubuntu-arm64-0011.qcow2"), "old"), (folder.join("fedora-arm64-0011.part"), "other")] {
            std::fs::write(f, content).unwrap();
        }
        let (file, old) = fetch(Distribution::Ubuntu, GuestArch::Arm64, &i, &folder, &mut p).unwrap();
        assert_eq!((file, old), (kept.clone(), vec![folder.join("ubuntu-arm64-0011.qcow2")]));
        // Another task that is at it goes first.
        let other = std::fs::File::create(folder.join(".lock")).unwrap();
        other.lock().unwrap();
        let first = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(other);
        });
        let start = std::time::Instant::now();
        fetch(Distribution::Ubuntu, GuestArch::Arm64, &i, &folder, &mut p).unwrap();
        assert!(start.elapsed().as_millis() >= 290);
        first.join().unwrap();
        std::fs::write(&kept, "abd").unwrap();
        let e = fetch(Distribution::Ubuntu, GuestArch::Arm64, &i, &folder, &mut p).unwrap_err();
        assert!(e.message.contains("damaged") && !kept.exists(), "{}", e.message);
        assert_eq!(reports.first(), Some(&(10_000, 10_000)));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_published_disk_becomes_a_larger_one() {
        use crate::disk::{GIB, MIB};
        let folder = std::env::temp_dir().join(format!("bi-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let published = disk::qcow2::tests::disk(600 * MIB, &[(0, 'c', 7), (8192, 'p', 8)]);
        let sha256: String = Sha256::digest(&published).iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(folder.join(format!("fedora-x86_64-{}.qcow2", &sha256[..16])), &published).unwrap();
        let i = Image { name: "Fedora 45".into(), url: "https://localhost:1/none".into(), sha256 };
        let mut last = 0;
        let mut report = |done, total| {
            assert!(done >= last && total == 10_000, "{done} of {total} after {last}");
            last = done;
        };
        let mut p = Progress { cancel: &AtomicBool::new(false), report: &mut report };
        let to = folder.join("Web.img");
        let old = install(Distribution::Fedora, GuestArch::X86_64, &i, &folder, &to, 12 * GIB, &mut p).unwrap();
        assert!(old.is_empty());
        assert_eq!(last, 10_000);
        let info = disk::inspect(&to).unwrap();
        assert_eq!((info.format, info.virtual_size, info.attachable), (Format::Raw, 12 * GIB, true));
        // Nobody asks Windows for the real number, see `allocated_bytes`.
        assert!(cfg!(windows) || info.allocated < MIB, "{} bytes in use", info.allocated);
        let mut b = [0; 3];
        for (at, want) in [(0, [1, 7, 7]), (512 * MIB, [1, 8, 8]), (12 * GIB - 3, [0; 3])] {
            disk::open(&to).unwrap().read_at(at, &mut b).unwrap();
            assert_eq!(b, want);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn names_and_keys_are_checked() {
        for good in ["me", "_a", "anna-2", "ubuntu"] {
            check_user(good).unwrap();
        }
        for bad in ["", "Me", "2me", "a b", "a:b", "\u{e4}", "root", "sudo", "systemd-network", &"a".repeat(33)] {
            assert!(check_user(bad).is_err(), "{bad}");
        }
        assert_eq!(check_key(&format!("  {KEY}\n")).unwrap(), KEY);
        for bad in ["", "hello", "ssh-ed25519 short", "-----BEGIN OPENSSH PRIVATE KEY-----", &format!("{KEY}\n{KEY}")] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
        for (name, host) in [("My web server (new)", "my-web-server-new"), ("\u{30c6}", "linux"), ("a.b", "a-b")] {
            assert_eq!(host_name(name), host);
        }
        assert!(host_name(&"ab ".repeat(40)).len() <= 63);
        for (bad, says) in [(person("me", ""), "Choose a password"), (person("me", "a\nb"), "typed"), (person("Me", "a"), "small letters")] {
            assert!(bad.check().unwrap_err().message.contains(says));
        }
        let bad = Person { keyboard: Some("d\"e".into()), ..person("me", "a") };
        assert!(bad.check().is_err());
        assert!(!format!("{:?}", person("me", "hidden!")).contains("hidden!"));
    }

    /// The shell takes the script, and it arrives as it is here.
    #[cfg(unix)]
    #[test]
    fn the_desktop_is_set_up_by_a_script() {
        let folder = std::env::temp_dir().join(format!("bd-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(folder.join("bin")).unwrap();
        for f in [DESKTOP, DESKTOP_SERVICE] {
            assert!(f.ends_with('\n') && !f.contains("END OF FILE") && !f.contains('\r') && f.is_ascii());
        }
        // Whatever asks for the name on the first screen would cover the bar.
        for login in ["getty@tty1.service", "kmsconvt@tty1.service"] {
            for key in ["Conflicts=", "After="] {
                assert!(DESKTOP_SERVICE.lines().any(|l| l.starts_with(key) && l.contains(login)), "{key} {login}");
            }
        }
        // The same commands, for folders of our own and without systemd.
        let here = folder.to_str().unwrap();
        let setup = set_up_desktop().replace("/usr/local/sbin", here).replace("/etc/systemd/system", here).replace("systemctl ", ": ");
        let run = |args: &[&str]| assert!(std::process::Command::new("sh").args(args).status().unwrap().success());
        run(&["-e", "-c", &setup]);
        let script = folder.join("boxolotl-desktop");
        run(&["-n", script.to_str().unwrap()]);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), DESKTOP.replace("/usr/local/sbin", here).replace("/etc/systemd/system", here).replace("systemctl ", ": "));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_our_own_discs_get_another_identity() {
        let other = iso::with_files("cidata", &[("user-data", b"#cloud-config\n{}\n")]);
        assert_eq!(renew(&other, Uuid::nil(), "Web", true), None);
        // Another program may have written it by hand.
        let other = iso::with_files("cidata", &[("meta-data", b""), ("user-data", b"#cloud-config\nusers: []\n")]);
        assert_eq!(renew(&other, Uuid::nil(), "Web", false), None);
        for (notes, left) in [
            (format!("Sign in as anna.{DESKTOP_COMES}"), "Sign in as anna."),
            ("Mine. The desktop is installed at the first start, which can take half an hour or longer.\nWeb".into(), "Mine.\nWeb"),
            ("Mine".into(), "Mine"),
        ] {
            assert_eq!(settled(&notes), left);
        }
    }

    /// cloud-init itself reads what we write, where it is installed.
    #[cfg(target_os = "linux")]
    #[test]
    fn cloud_init_accepts_the_disc() {
        let text = |disc: &[u8], from: &str| {
            let s = String::from_utf8_lossy(disc).into_owned();
            let at = s.find(from).unwrap_or_else(|| panic!("{from} is not on the disc"));
            s[at..].split('\0').next().unwrap().to_owned()
        };
        let folder = std::env::temp_dir().join(format!("bc-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        for d in Distribution::ALL {
            for (connected, desktop) in [(true, false), (false, false), (true, true)] {
                let p = Person { ssh_key: connected.then(|| KEY.into()), desktop, ..person("anna", "open \"sesame\": #1") };
                let disc = p.disc(d, Uuid::new_v4(), "Web 1", connected).unwrap();
                let user = text(&disc, "#cloud-config");
                assert!(user.contains("$6$") && !user.contains("sesame"), "{user}");
                assert_eq!(user.contains("qemu-guest-agent"), connected && d == Distribution::Ubuntu);
                // Whatever runs at the end, asking for the name comes last. The
                // desktop asks for it by itself.
                assert_eq!(user.contains(&format!("{}\n  ]", serde_json::to_string(ASK_AGAIN).unwrap())), !desktop, "{user}");
                assert_eq!(user.contains("cloud-init-per"), desktop);
                assert!(text(&disc, "{\"instance-id\"").contains("\"local-hostname\":\"web-1\""));
                let mut all = vec![("cloud-config", user)];
                if d == Distribution::Ubuntu {
                    all.push(("network-config", text(&disc, "{\"ethernets\"")));
                }
                // A copy is another computer, but with the same user.
                let id = Uuid::new_v4();
                let copy = renew(&disc, id, "Web 2", false).unwrap();
                let user = text(&copy, "#cloud-config");
                assert!(user.contains("$6$") && !user.contains("\"packages\":") && !user.contains("\"package_update\":"), "{user}");
                assert_eq!(user.contains("cloud-init-per"), desktop);
                assert_eq!(text(&copy, "{\"instance-id\""), meta_data(id, "Web 2"));
                assert!(!String::from_utf8_lossy(&copy).contains("web-1"));
                assert_eq!(text(&renew(&disc, id, "Web 2", true).unwrap(), "#cloud-config"), all[0].1);
                all.push(("cloud-config", user));
                if d == Distribution::Ubuntu {
                    let network = text(&copy, "{\"ethernets\"");
                    assert!(network.contains("\"dhcp-identifier\":\"mac\",\"dhcp4\":true") && network.contains("\"optional\":true"), "{network}");
                    all.push(("network-config", network));
                }
                for (kind, content) in all {
                    let f = folder.join(kind);
                    std::fs::write(&f, &content).unwrap();
                    let out = std::process::Command::new("cloud-init").args(["schema", "-t", kind, "-c"]).arg(&f).output();
                    let Ok(out) = out else { return };
                    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
                    assert!(out.status.success() && said.contains("Valid schema"), "{kind}: {said}\n{content}");
                }
                std::fs::write(folder.join("disc"), &disc).unwrap();
                if let Ok(out) = std::process::Command::new("blkid").arg("-p").arg(folder.join("disc")).output() {
                    let said = String::from_utf8_lossy(&out.stdout).to_lowercase();
                    assert!(said.contains(" label=\"cidata\"") && said.contains("iso9660"), "{said}");
                }
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}

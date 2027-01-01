//! Puts a newer Boxolotl in the place of this one.
//!
//! Everything happens in a hidden folder next to the app. The new version is
//! checked against GitHub's sum, signed and tried there, while the old one stays
//! as it is. Then the two change places in one step. What is the old version by
//! now opens the new one, and changes them back if it does not come up.

use super::{FINISHED, PACKAGE, Update, number};
use crate::disk::Progress;
use crate::ready::{between, sum_of};
use crate::store::Paths;
use crate::{Error, Result, ipc, web};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const WINDOW: &str = "boxolotl-app";

pub struct Place {
    app: PathBuf,
    work: PathBuf,
}

/// Only one process may be at it.
fn turn(paths: &Paths) -> Result<File> {
    let f = File::create(paths.root().join("update.lock"))?;
    let start = Instant::now();
    // A program that we are just starting holds all our files for a moment, and
    // with them a lock that is over already.
    while f.try_lock().is_err() {
        if start.elapsed() > Duration::from_secs(2) {
            return Err(Error::state("Boxolotl is being updated already."));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(f)
}

/// Runs a program and keeps what it says in `log`. The error is its last line.
fn run(c: &mut Command, log: &Path, p: &mut Progress) -> Result<()> {
    let out = File::create(log)?;
    // The new version has to try its own programs, not ours.
    c.env_remove("BOXOLOTL_WORKER").stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    let mut child = c.spawn().map_err(|e| Error::io(format!("Could not start {}", c.get_program().display()), e))?;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if let Err(e) = p.step(0, 1) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&fs::read(log)?).into_owned();
    let last = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("It gave no reason.").trim().to_owned();
    Err(Error::new("update", last))
}

/// The name on GitHub that an app's own facts stand for.
fn tag_of(app: &Path) -> Option<String> {
    let facts = plist::Value::from_file(app.join("Contents/Info.plist")).ok()?;
    let text = |k: &str| facts.as_dictionary()?.get(k)?.as_string();
    let (version, build) = (text("CFBundleShortVersionString")?, text("CFBundleVersion")?);
    (text("CFBundleIdentifier")? == "app.boxolotl")
        .then(|| if build == version { format!("v{version}") } else { format!("v{version}-test.{build}") })
}

/// Two folders change places. There is no moment without either of them.
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
        let (a, b) = (name(a)?, name(b)?);
        // SAFETY: both are strings that end with a zero and live until the call is over.
        #[cfg(target_os = "macos")]
        let r = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
        #[cfg(target_os = "linux")]
        let r = unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_EXCHANGE) };
        if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (a, b);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return false };
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

impl Place {
    fn of(app: &Path) -> Self {
        Self { app: app.to_path_buf(), work: app.with_file_name(".Boxolotl-update") }
    }

    /// The app that this program is in.
    pub fn here() -> Result<Self> {
        let me = std::env::current_exe()?.canonicalize()?;
        let app = me.parent().filter(|d| d.ends_with("Contents/MacOS")).and_then(|d| d.parent()?.parent());
        app.filter(|a| a.extension().is_some_and(|e| e == "app"))
            .map(Self::of)
            .ok_or_else(|| Error::unsupported("This Boxolotl is not installed as an app, so it cannot update itself."))
    }

    fn new_app(&self) -> PathBuf {
        self.work.join("new/Boxolotl/Boxolotl.app")
    }
    /// Holds the version that only has to take its place.
    fn ready_file(&self) -> PathBuf {
        self.work.join("ready")
    }
    /// Is there until the new version has shown its window.
    fn starting(&self) -> PathBuf {
        self.work.join("starting")
    }

    pub fn ready(&self) -> Option<String> {
        fs::read_to_string(self.ready_file()).ok()
    }

    fn clear(&self) -> std::io::Result<()> {
        match fs::remove_dir_all(&self.work) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// macOS guards apps and the folders they are in.
    fn refused(&self, e: std::io::Error) -> Error {
        if e.kind() != std::io::ErrorKind::PermissionDenied {
            return Error::io("Boxolotl could not be updated, and is still the same", e);
        }
        Error::new(
            "update_refused",
            format!(
                "macOS does not let Boxolotl change {}, so it is still the same. Allow Boxolotl in System Settings under \
                 Privacy & Security, App Management, and try again. Or install the new version from the download page.",
                self.app.display()
            ),
        )
    }

    /// Whether the window of this app is open.
    pub fn is_open(&self) -> bool {
        // pgrep wants a pattern, and a folder can have any name.
        let path = self.app.join("Contents/MacOS").join(WINDOW);
        let safe = |c: char| if c.is_ascii_alphanumeric() || "/-_ ".contains(c) { c.to_string() } else { ".*".into() };
        let pattern: String = path.to_string_lossy().chars().map(safe).collect();
        Command::new("/usr/bin/pgrep").args(["-f", "--", &pattern]).stdout(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// Loads the new version, and makes sure that it runs on this Mac.
    pub fn prepare(&self, paths: &Paths, u: &Update, from: &str, p: &mut Progress) -> Result<()> {
        let _turn = turn(paths)?;
        self.clear().and_then(|()| fs::create_dir(&self.work)).map_err(|e| self.refused(e))?;
        let r = self.load(u, from, p);
        if r.is_err() {
            let _ = self.clear();
        }
        r
    }

    fn load(&self, u: &Update, from: &str, p: &mut Progress) -> Result<()> {
        let (file, new, log) = (self.work.join(PACKAGE), self.work.join("new"), self.work.join("log.txt"));
        between(p, 0, 70, |p| web::download(from, &self.work.join("part"), &file, p))?;
        if Some(between(p, 70, 75, |p| sum_of(&file, p))?) != u.sha256 {
            return Err(Error::corrupt("The new version was damaged on its way, so Boxolotl removed it. Try again."));
        }
        fs::create_dir(&new)?;
        between(p, 75, 80, |p| run(Command::new("/usr/bin/tar").arg("-xzf").arg(&file).arg("-C").arg(&new), &log, p))?;
        if tag_of(&self.new_app()).as_ref() != Some(&u.tag) {
            return Err(Error::corrupt(format!("The download is not Boxolotl {}.", u.version)));
        }
        // The new version knows best what it needs: it signs and tries itself.
        let mut script = Command::new("/bin/bash");
        script.args(["install.sh", "--prepare"]).current_dir(new.join("Boxolotl"));
        between(p, 80, 100, |p| run(&mut script, &log, p)).map_err(|e| match &*e.code {
            "update" => Error::new(
                "update",
                format!("Boxolotl {} does not run on this Mac, so you keep the one you have. It says: {}", u.version, e.message),
            ),
            _ => e,
        })?;
        fs::write(self.ready_file(), &u.tag)?;
        p.step(1, 1)
    }

    /// Puts the prepared version in place. With a window, the caller has to end
    /// right afterwards: a process that stays behind waits for that.
    pub fn finish(&self, paths: &Paths, tag: &str, window: bool) -> Result<()> {
        let _turn = turn(paths)?;
        if self.ready().as_deref() != Some(tag) {
            return Err(Error::state("The new version has to be loaded again."));
        }
        fs::rename(self.ready_file(), self.starting())?;
        let back = |e: Error| {
            let _ = fs::rename(self.starting(), self.ready_file());
            e
        };
        let new = self.new_app();
        swap(&self.app, &new).map_err(|e| back(self.refused(e)))?;
        if !window {
            let _ = self.clear();
            return Ok(());
        }
        let args = ["after-update".into(), std::process::id().to_string().into(), self.app.clone().into_os_string()];
        let (old, worker) = (new.join("Contents/MacOS/boxolotl"), self.app.join("Contents/MacOS/boxolotl-vm"));
        if let Err(e) = ipc::spawn_detached(&old, &worker, &args, paths, Some(&self.work.join("log.txt"))) {
            swap(&self.app, &new)?;
            return Err(back(e));
        }
        Ok(())
    }

    fn open(&self) -> Result<()> {
        // `open` can hand our settings on.
        let quiet = |c: &mut Command| {
            c.env_remove("BOXOLOTL_WORKER").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        };
        if cfg!(all(target_os = "macos", not(test))) && std::env::var_os("BOXOLOTL_PREVIEW").is_none() {
            let mut c = Command::new("/usr/bin/open");
            quiet(c.arg(&self.app));
            return match c.status() {
                Ok(s) if s.success() => Ok(()),
                _ => Err(Error::new("open", "macOS did not open Boxolotl.")),
            };
        }
        let mut c = Command::new(self.app.join("Contents/MacOS").join(WINDOW));
        quiet(&mut c);
        let mut child = c.spawn()?;
        // So that one which has ended does not count as running.
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    /// Opens the new version as soon as the process `old` has ended. Returns the
    /// version that did not come up, if the old one had to take its place again.
    fn bring_up(&self, old: u32, patience: Duration) -> Result<Option<String>> {
        let start = Instant::now();
        while alive(old) {
            if start.elapsed() > Duration::from_secs(60) {
                return Ok(None); // The new version is in place, and comes with the next start.
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // macOS can need a moment to notice that the old one is gone.
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(300));
            if self.open().is_ok() {
                break;
            }
        }
        let start = Instant::now();
        loop {
            let Ok(tag) = fs::read_to_string(self.starting()) else { return Ok(None) };
            let waited = start.elapsed();
            if waited > patience && !self.is_open() {
                swap(&self.app, &self.new_app())?;
                let _ = fs::remove_file(self.starting());
                return Ok(Some(tag));
            }
            // It runs, but is very slow. That is no reason to take it away.
            if waited > patience * 6 {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The window is there: what the update left behind can go. Returns the
    /// version that was installed just now.
    fn cleaned(&self, paths: &Paths) -> Option<String> {
        if !self.work.is_dir() {
            return None;
        }
        // Somebody else may be preparing one.
        let _turn = turn(paths).ok()?;
        let tag = fs::read_to_string(self.starting()).ok();
        let _ = fs::remove_file(self.starting());
        let _ = self.clear();
        tag
    }
}

/// What became of an update, to be told once.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Outcome {
    pub version: String,
    pub worked: bool,
}

/// For people: "0.2.0" or "0.2.0, test 3".
pub(super) fn version_of(tag: &str) -> Option<String> {
    let (x, y, z, test) = number(tag)?;
    Some(if test == FINISHED { format!("{x}.{y}.{z}") } else { format!("{x}.{y}.{z}, test {test}") })
}

/// The process that stays behind after an update, see `Place::finish`.
pub fn after(paths: &Paths, old: u32, app: &Path) -> Result<()> {
    let place = Place::of(app);
    if let Some(tag) = place.bring_up(old, Duration::from_secs(20))? {
        super::remember(paths, &tag, false)?;
        place.open()?;
    }
    Ok(())
}

/// The window calls this once, as soon as it shows something.
pub fn started(paths: &Paths) {
    if let Ok(place) = Place::here()
        && let Some(tag) = place.cleaned(paths)
    {
        let _ = super::remember(paths, &tag, true);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;

    struct Mac {
        root: PathBuf,
        paths: Paths,
        place: Place,
    }

    fn program(file: &Path, text: &str) {
        fs::write(file, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// An app whose programs are small scripts.
    fn app(at: &Path, version: &str, window: &str) {
        let programs = at.join("Contents/MacOS");
        fs::create_dir_all(&programs).unwrap();
        let facts = [("CFBundleIdentifier", "app.boxolotl"), ("CFBundleShortVersionString", version), ("CFBundleVersion", version)];
        let facts: plist::Dictionary = facts.map(|(k, v)| (k.to_owned(), plist::Value::from(v))).into_iter().collect();
        plist::Value::from(facts).to_file_xml(at.join("Contents/Info.plist")).unwrap();
        program(&programs.join("boxolotl"), "echo \"$1 $2 $3\" > \"${3%/*}/said.txt\"");
        program(&programs.join(WINDOW), window);
    }

    impl Mac {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("bi-{}", uuid::Uuid::new_v4().simple()));
            let place = Place::of(&root.join("My Apps (1)/Boxolotl.app"));
            let paths = Paths::at(root.join("home"));
            paths.ensure().unwrap();
            app(&place.app, "0.1.0", "exit 0");
            Self { root, paths, place }
        }
        /// Publishes a version. `script` is its install.sh.
        fn publish(&self, version: &str, script: &str, window: &str) -> (Update, String) {
            let box_ = self.root.join("box/Boxolotl");
            app(&box_.join("Boxolotl.app"), version, window);
            program(&box_.join("install.sh"), script);
            let file = self.root.join(PACKAGE);
            let made = Command::new("/usr/bin/tar").arg("-czf").arg(&file).arg("-C").arg(self.root.join("box")).arg("Boxolotl").status();
            assert!(made.unwrap().success());
            let mut quiet = Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} };
            let sum = format!("sha256:{}", sum_of(&file, &mut quiet).unwrap());
            (super::super::update(&format!("v{version}"), "", Some(&sum)).unwrap(), format!("file://{}", file.display()))
        }
        fn prepare(&self, (u, from): &(Update, String)) -> Result<()> {
            self.place.prepare(&self.paths, u, from, &mut Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} })
        }
        fn installed(&self) -> String {
            tag_of(&self.place.app).unwrap()
        }
    }
    impl Drop for Mac {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_new_version_takes_the_place_of_the_old_one() {
        let m = Mac::new();
        let good = m.publish("0.2.0", "[ \"$1\" = --prepare ] && echo signed > Boxolotl.app/signed", "exit 0");
        // Something from an update that was interrupted.
        fs::create_dir_all(m.place.work.join("new/old")).unwrap();
        m.prepare(&good).unwrap();
        assert_eq!((m.installed().as_str(), m.place.ready().as_deref()), ("v0.1.0", Some("v0.2.0")));
        assert!(m.place.finish(&m.paths, "v0.3.0", false).is_err());

        m.place.finish(&m.paths, "v0.2.0", false).unwrap();
        assert_eq!(m.installed(), "v0.2.0");
        assert!(m.place.app.join("signed").is_file() && !m.place.work.exists());
        assert!(m.place.finish(&m.paths, "v0.2.0", false).is_err(), "only once");
    }

    #[test]
    fn the_old_version_stays_when_the_new_one_is_not_right() {
        let m = Mac::new();
        let (mut u, from) = m.publish("0.2.0", "echo Signing...; echo 'Boxolotl needs macOS 99 or newer.' >&2; echo; exit 1", "");
        let e = m.prepare(&(u.clone(), from.clone())).unwrap_err();
        assert!(e.message.contains("0.2.0 does not run") && e.message.ends_with("needs macOS 99 or newer."), "{}", e.message);
        u.sha256 = Some("0".repeat(64));
        assert_eq!(m.prepare(&(u.clone(), from)).unwrap_err().code, "corrupt");
        // The right file under the name of another version.
        let (other, from) = m.publish("0.2.0", "exit 0", "");
        u = Update { tag: "v0.4.0".into(), version: "0.4.0".into(), ..other };
        assert!(m.prepare(&(u, from)).unwrap_err().message.contains("is not Boxolotl 0.4.0"));
        assert!(m.installed() == "v0.1.0" && !m.place.work.exists());

        // Not our folder to change.
        let good = m.publish("0.2.0", "exit 0", "");
        let folder = m.place.app.parent().unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
        let e = m.prepare(&good).unwrap_err();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(e.code == "update_refused" && e.message.contains("App Management"), "{}", e.message);
        // Only one at a time.
        let _turn = turn(&m.paths).unwrap();
        assert!(m.prepare(&good).unwrap_err().message.contains("already"));
    }

    #[test]
    fn a_version_that_does_not_open_goes_back() {
        let quick = Duration::from_millis(300);
        // An open window stays for a while, like a real one.
        let works = "rm \"${0%/Boxolotl.app/*}/.Boxolotl-update/starting\"; sleep 3";
        for (window, comes_up) in [(works, true), ("exit 1", false)] {
            let m = Mac::new();
            m.prepare(&m.publish("0.2.0", "exit 0", window)).unwrap();
            m.place.finish(&m.paths, "v0.2.0", true).unwrap();
            assert_eq!(m.installed(), "v0.2.0");
            // The old version was asked to stay behind.
            let said = m.place.app.with_file_name("said.txt");
            let start = Instant::now();
            let wanted = format!("after-update {} {}\n", std::process::id(), m.place.app.display());
            while fs::read_to_string(&said).unwrap_or_default() != wanted {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut window = Command::new("/bin/sleep").arg("0.2").spawn().unwrap();
            let old = window.id();
            let wait = std::thread::spawn(move || window.wait());
            let back = m.place.bring_up(old, quick).unwrap();
            wait.join().unwrap().unwrap();
            assert_eq!(back.as_deref(), (!comes_up).then_some("v0.2.0"));
            assert_eq!(m.installed(), if comes_up { "v0.2.0" } else { "v0.1.0" });
            assert_eq!(m.place.is_open(), comes_up);
            assert_eq!(m.place.cleaned(&m.paths), None);
            assert!(!m.place.work.exists());
        }
    }

    #[test]
    fn the_window_tells_how_it_went() {
        let m = Mac::new();
        m.prepare(&m.publish("0.2.0", "exit 0", "")).unwrap();
        m.place.finish(&m.paths, "v0.2.0", true).unwrap();
        assert_eq!(m.place.cleaned(&m.paths).as_deref(), Some("v0.2.0"));
        for worked in [true, false] {
            super::super::remember(&m.paths, "v0.2.0", worked).unwrap();
            let mut all = [(); 2].map(|()| super::super::check(&m.paths, false).unwrap().outcome).into_iter();
            assert_eq!(all.next().unwrap(), Some(Outcome { version: "0.2.0".into(), worked }));
            assert_eq!(all.next().unwrap(), None, "once is enough");
        }
    }
}

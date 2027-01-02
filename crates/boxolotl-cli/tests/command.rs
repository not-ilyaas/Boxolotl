//! The command itself, with simulated machines.
#![cfg(unix)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::io::Write;
use std::process::{Command, Stdio};

struct Home(PathBuf);
impl Home {
    fn run(&self, line: &[&str]) -> Result<String, String> {
        self.typed(line, "")
    }
    fn typed(&self, line: &[&str], input: &str) -> Result<String, String> {
        let program = Path::new(env!("CARGO_BIN_EXE_boxolotl"));
        let mut c = Command::new(program)
            .args(line)
            .env("BOXOLOTL_HOME", &self.0)
            .env("BOXOLOTL_PREVIEW", "1")
            .env("BOXOLOTL_DISK_TOOLS", self.0.join("tools"))
            .env("BOXOLOTL_WORKER", program.with_file_name("boxolotl-vm"))
            .env("BOXOLOTL_RELEASES", format!("file://{}/releases.json", self.0.display()))
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may be done before it reads anything.
        let _ = c.stdin.take().unwrap().write_all(input.as_bytes());
        let out = c.wait_with_output().unwrap();
        let text = |b| String::from_utf8(b).unwrap();
        if out.status.success() { Ok(text(out.stdout)) } else { Err(text(out.stderr)) }
    }
    fn ok(&self, line: &[&str]) -> String {
        self.run(line).unwrap_or_else(|e| panic!("{line:?}: {e}"))
    }
    fn json(&self, line: &[&str]) -> Value {
        serde_json::from_str(&self.ok(&[line, &["--json"]].concat())).unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn settings_and_disks() {
    let h = Home(std::env::temp_dir().join(format!("bc{}", std::process::id())));
    std::fs::create_dir_all(&h.0).unwrap();

    h.ok(&["new", "Old", "--guest", "windows", "--bios", "--disk", "2", "--memory", "1"]);
    h.ok(&["set", "old", "processor.weight=50", "drives.0.max_iops=500", "notes=42", "name=Older"]);
    let c = h.json(&["info", "older"])["config"].take();
    assert_eq!((&c["processor"]["weight"], &c["drives"][0]["max_iops"], &c["notes"]), (&50.into(), &500.into(), &"42".into()));
    assert_eq!((&c["boot"]["kind"], &c["nics"][0]["legacy"]), (&"bios".into(), &true.into()));
    for bad in ["processor.wait=1", "id=x", "processor.count", "processor.count=0"] {
        h.run(&["set", "older", bad]).unwrap_err();
    }
    std::fs::write(h.0.join("id.pub"), "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ1Wm0Xc3vYkq2mZr4bq0Vb1p7mXf0T3x1yQd9d2Jq5T me\n").unwrap();
    let ready = ["new", "Web", "--ready", "ubuntu", "--user", "anna", "--ssh-key", "id.pub", "--keyboard", "de", "--disk", "20"];
    h.typed(&ready, "Open sesame\n").unwrap();
    assert_eq!(h.json(&["info", "web"])["config"]["drives"][1]["path"], "Disks/First start.iso");
    assert!(h.typed(&ready, "").unwrap_err().contains("Choose a password"));
    assert!(h.run(&["new", "Web", "--ready", "ubuntu"]).unwrap_err().contains("--user"));
    h.ok(&["template-save", "web", "Base"]);
    assert!(h.run(&["template-save", "web", "base"]).unwrap_err().contains("already a template"));
    h.ok(&["template-save", "web", "base", "--yes"]);
    h.ok(&["new", "Web 3", "--template", "base", "--cpus", "1", "--memory", "2"]);
    let c = h.json(&["info", "web 3"])["config"].take();
    assert_eq!((&c["processor"]["count"], &c["memory"]["startup_mib"]), (&1.into(), &2048.into()));
    assert_eq!(h.json(&["info", "web"])["config"]["nics"][0]["switch"], c["nics"][0]["switch"]);
    assert!(h.run(&["new", "Web 4", "--template", "base", "--iso", "a.iso"]).unwrap_err().contains("--iso"));
    assert!(h.run(&["new", "Web 4", "--template", "nothing"]).unwrap_err().contains("no template called"));
    h.ok(&["template-rename", "base", "Plain"]);
    let list = h.ok(&["templates"]);
    assert!(list.contains("Plain") && list.contains("linux") && !list.contains("base"), "{list}");
    assert!(h.run(&["template-delete", "plain"]).unwrap_err().contains("--yes"));
    assert!(h.ok(&["template-delete", "plain", "--yes"]).contains("Moved to"));
    // Every option in the help is one that works.
    let help = h.ok(&["--help"]);
    for option in help.split(|c: char| !(c == '-' || c.is_ascii_lowercase())).filter(|w| w.starts_with("--") && w.len() > 3) {
        let e = h.run(&["info", "nothing", option, "1"]).err().unwrap_or_default();
        assert!(!e.contains("Unknown option"), "{option}: {e}");
    }
    h.ok(&["switch-add", "Desk", "--kind", "internal"]);
    assert!(h.ok(&["switches"]).contains("internal"));

    h.ok(&["disk", "create", "base.vhdx", "--size", "1"]);
    h.ok(&["disk", "create", "child.vhdx", "--parent", "base.vhdx"]);
    let i = h.json(&["disk", "info", "child.vhdx"]);
    assert_eq!((&i["layout"], &i["parent"]), (&"differencing".into(), &"base.vhdx".into()));
    h.ok(&["disk", "reconnect", "child.vhdx", "base.vhdx"]);
    // Nobody can answer here, so only --yes will do.
    assert!(h.run(&["disk", "merge", "child.vhdx"]).unwrap_err().contains("--yes"));
    assert!(h.0.join("child.vhdx").exists());
    h.ok(&["disk", "merge", "child.vhdx", "--yes"]);
    assert!(!h.0.join("child.vhdx").exists());
    h.ok(&["disk", "convert", "base.vhdx", "base.vhd", "--fixed"]);
    assert_eq!(h.json(&["disk", "info", "base.vhd"])["layout"], "fixed");
    h.run(&["disk", "create", "x.zip", "--size", "1"]).unwrap_err();
    // An existing disk is never replaced, not even with --yes.
    let before = std::fs::read(h.0.join("base.vhd")).unwrap();
    h.run(&["disk", "create", "base.vhd", "--size", "1", "--yes"]).unwrap_err();
    h.run(&["disk", "convert", "base.vhdx", "base.vhd", "--yes"]).unwrap_err();
    assert!(before == std::fs::read(h.0.join("base.vhd")).unwrap());

    h.ok(&["checkpoint", "older", "First"]);
    for line in [&["apply", "older", "First"][..], &["forget", "older", "First"], &["delete", "older"], &["switch-delete", "Desk"]] {
        assert!(h.run(line).unwrap_err().contains("--yes"), "{line:?}");
        h.ok(&[&["info", "older"], &["--json"][..]].concat());
    }
    h.ok(&["apply", "older", "First", "--yes"]);
    h.ok(&["delete", "older", "--yes"]);
    h.run(&["info", "older"]).unwrap_err();
}

#[test]
fn new_versions() {
    let h = Home(std::env::temp_dir().join(format!("be{}", std::process::id())));
    std::fs::create_dir_all(&h.0).unwrap();
    assert!(h.run(&["update"]).unwrap_err().contains("could not look for new versions"));
    let list = |tag: &str| {
        let r = serde_json::json!([{"tag_name": tag, "body": "Better", "assets": [{"name": "Boxolotl-mac.tar.gz", "state": "uploaded"}]}]);
        std::fs::write(h.0.join("releases.json"), r.to_string()).unwrap();
    };
    list("v0.0.1");
    assert_eq!(h.ok(&["update"]), "You have the newest version.\n");
    list("v99.0.0");
    let said = h.ok(&["update"]);
    assert_eq!(said, "Boxolotl 99.0.0 is out: https://github.com/not-ilyaas/Boxolotl/releases/tag/v99.0.0\n");
    assert_eq!(h.json(&["update"])["update"]["notes"], "Better");
    // Betas are only for those who want them, and it remembers who does.
    list("v99.0.0-test.1");
    assert_eq!(h.ok(&["update"]), "You have the newest version.\n");
    assert!(h.ok(&["update", "--channel", "beta"]).starts_with("Boxolotl 99.0.0 beta 1 is out: "));
    assert!(h.ok(&["update"]).starts_with("Boxolotl 99.0.0 beta 1 is out: "));
    assert_eq!(h.ok(&["update", "--channel", "release"]), "You have the newest version.\n");
    assert!(h.run(&["update", "--channel", "nightly"]).unwrap_err().contains("release or beta"));
    list("v99.0.0");
    // This one is not in an app.
    assert!(h.run(&["update", "--install"]).unwrap_err().contains("not installed as an app"));
}

/// The command in a small app replaces that app, and refuses while a machine runs.
#[test]
fn it_updates_itself() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home(std::env::temp_dir().join(format!("bf{}", std::process::id())));
    let tool = |name: &str, line: &[&str]| {
        let out = Command::new(name).args(line).current_dir(&h.0).output().unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let make = |app: &str, version: &str| {
        let programs = h.0.join(app).join("Contents/MacOS");
        std::fs::create_dir_all(&programs).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_boxolotl"), programs.join("boxolotl")).unwrap();
        let fact = |k: &str, v: &str| format!("<key>{k}</key><string>{v}</string>");
        let facts = [fact("CFBundleIdentifier", "app.boxolotl"), fact("CFBundleShortVersionString", version), fact("CFBundleVersion", version)];
        let list = format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{}</dict></plist>", facts.concat());
        std::fs::write(h.0.join(app).join("Contents/Info.plist"), list).unwrap();
    };
    make("Apps/Boxolotl.app", "0.1.0");
    make("box/Boxolotl/Boxolotl.app", "99.0.0");
    std::fs::write(h.0.join("box/Boxolotl/install.sh"), "Boxolotl.app/Contents/MacOS/boxolotl list").unwrap();
    tool("tar", &["-czf", "Boxolotl-mac.tar.gz", "-C", "box", "Boxolotl"]);
    let sum = if cfg!(target_os = "macos") { tool("shasum", &["-a", "256", "Boxolotl-mac.tar.gz"]) } else { tool("sha256sum", &["Boxolotl-mac.tar.gz"]) };
    let digest = format!("sha256:{}", sum.split(' ').next().unwrap());
    let file = serde_json::json!({"name": "Boxolotl-mac.tar.gz", "state": "uploaded", "digest": digest});
    std::fs::write(h.0.join("releases.json"), serde_json::json!([{"tag_name": "v99.0.0", "assets": [file]}]).to_string()).unwrap();

    let me = h.0.join("Apps/Boxolotl.app/Contents/MacOS/boxolotl");
    std::fs::set_permissions(&me, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |line: &[&str]| {
        let out = Command::new(&me)
            .args(line)
            .env("BOXOLOTL_HOME", h.0.join("home"))
            .env("BOXOLOTL_PREVIEW", "1")
            .env("BOXOLOTL_WORKER", Path::new(env!("CARGO_BIN_EXE_boxolotl")).with_file_name("boxolotl-vm"))
            .env("BOXOLOTL_RELEASES", format!("file://{}/releases.json", h.0.display()))
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned())
    };
    let now = || std::fs::read_to_string(h.0.join("Apps/Boxolotl.app/Contents/Info.plist")).unwrap();
    assert!(run(&["new", "Web", "--guest", "linux", "--disk", "1", "--memory", "1"]).0);
    assert!(run(&["start", "web"]).0);
    let (ok, said) = run(&["update", "--install"]);
    run(&["off", "web"]);
    assert!(!ok && said.contains("Shut down or save your machines first. Still on: Web."), "{said}");
    assert!(now().contains("0.1.0"));

    let (ok, said) = run(&["update", "--install"]);
    assert!(ok && said.ends_with("Boxolotl 99.0.0 is installed.\n"), "{said}");
    assert!(now().contains("99.0.0") && !h.0.join("Apps/.Boxolotl-update").exists());
    assert!(run(&["events"]).1.contains("Boxolotl was updated to 99.0.0."));
}

#[test]
fn usb_drives() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home(std::env::temp_dir().join(format!("bd{}", std::process::id())));
    let tool = h.0.join("tools/diskutil");
    std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
    std::fs::write(&tool, include_str!("../../boxolotl-vm/tests/diskutil.sh")).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    let list = h.ok(&["drives"]);
    let line: Vec<&str> = list.lines().nth(1).unwrap().split("  ").map(str::trim).filter(|w| !w.is_empty()).collect();
    assert_eq!(line, ["disk4", "Ultra Stick", "31.0 GB", "PHOTOS", "this Mac"]);
    h.ok(&["new", "Web", "--guest", "linux", "--disk", "1"]);
    let e = h.run(&["connect-drive", "web", "Ultra stick"]).unwrap_err();
    assert!(e.contains("It can also erase it") && e.contains("--yes"), "{e}");
    let e = h.run(&["connect-drive", "web", "disk4", "--read-only"]).unwrap_err();
    assert!(!e.contains("erase") && e.contains("--yes"), "{e}");
    assert!(h.run(&["connect-drive", "web", "disk0", "--yes"]).unwrap_err().contains("no drive called"));
    // The machine is off.
    h.run(&["connect-drive", "web", "disk4", "--yes"]).unwrap_err();
    assert!(!h.0.join("tools/asked").exists());
    std::fs::write(h.0.join("tools/gone"), "").unwrap();
    assert!(h.ok(&["drives"]).contains("No USB drive"));
}

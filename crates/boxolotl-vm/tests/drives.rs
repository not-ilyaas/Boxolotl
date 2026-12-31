//! USB drives, from the Mac to a machine and back, with real worker processes
//! and with pretend tools in place of macOS's.
#![cfg(target_os = "linux")]

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use boxolotl_core::{Error, fds};
use serde_json::{Value, json};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const DISKUTIL: &str = include_str!("diskutil.sh");

/// Gives the open file to its standard output, like macOS's program.
#[test]
#[ignore = "only the pretend authopen starts this"]
fn fake_authopen() {
    let Ok(asked) = std::env::var("BOXOLOTL_FAKE_ASKED") else { return };
    let folder = PathBuf::from(std::env::var("BOXOLOTL_DISK_TOOLS").unwrap());
    let writes = match asked.as_str() {
        "-stdoutpipe -o 2 /dev/rdisk4" => true,
        "-stdoutpipe -o 0 /dev/rdisk4" => false,
        _ => panic!("{asked}"),
    };
    if folder.join("refuse").exists() {
        eprintln!("authopen: not today");
        std::process::exit(1);
    }
    assert!(!folder.join("mounted").exists());
    let f = std::fs::File::options().read(true).write(writes).open(folder.join("rdisk4")).unwrap();
    // SAFETY: the standard output stays open as long as this process.
    let out = unsafe { BorrowedFd::borrow_raw(1) }.try_clone_to_owned().unwrap();
    fds::send(&out.into(), b"\0", f.as_fd()).unwrap();
}

struct Home {
    m: Manager,
    root: PathBuf,
}
impl Drop for Home {
    fn drop(&mut self) {
        for v in self.m.machines().unwrap_or_default() {
            let _ = self.m.call("vm.action", json!({"id": v.id, "action": "turn_off"}));
        }
        // The Mac gets its drive back first.
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("bx{}usb", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tools = root.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let me = std::env::current_exe().unwrap();
        let authopen = format!(
            "#!/bin/sh\nBOXOLOTL_FAKE_ASKED=\"$*\" exec '{}' --ignored --exact fake_authopen --nocapture\n",
            me.display()
        );
        for (name, text) in [("diskutil", DISKUTIL), ("authopen", &authopen)] {
            std::fs::write(tools.join(name), text).unwrap();
            std::fs::set_permissions(tools.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // SAFETY: nothing else in this process looks at these two.
        unsafe {
            std::env::set_var("BOXOLOTL_PREVIEW", "1");
            std::env::set_var("BOXOLOTL_DISK_TOOLS", &tools);
        }
        let m = Manager::new(Paths::at(root.join("home")), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
        let h = Self { m, root };
        h.say("mounted", true);
        h.empty_stick();
        h
    }
    fn file(&self, name: &str) -> PathBuf {
        self.root.join("tools").join(name)
    }
    fn say(&self, name: &str, on: bool) {
        if on { std::fs::write(self.file(name), "").unwrap() } else { std::fs::remove_file(self.file(name)).unwrap() }
    }
    fn empty_stick(&self) {
        std::fs::write(self.file("rdisk4"), [0; 4096]).unwrap();
    }
    fn used(&self) -> bool {
        std::fs::read(self.file("rdisk4")).unwrap().starts_with(b"used")
    }
    fn ask(&self, method: &str, p: Value) -> Value {
        self.m.call(method, p).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }
    fn fails(&self, method: &str, p: Value) -> Error {
        self.m.call(method, p).expect_err(method)
    }
    fn machine(&self, name: &str) -> Value {
        let id = self.ask("vm.create", json!({"name": name, "guest": "linux", "disk": {"new": {"size_gib": 1}}}))["id"].take();
        self.start(&id);
        id
    }
    fn start(&self, id: &Value) {
        self.ask("vm.action", json!({"id": id, "action": "start", "force": true}));
    }
    fn status(&self, id: &Value) -> Value {
        self.ask("vm.get", json!({"id": id}))["summary"]["status"].take()
    }
    fn until(&self, what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(25);
        while !f() {
            assert!(Instant::now() < end, "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn back(&self) {
        self.until("the drive to come back", || self.file("mounted").exists());
    }
}

#[test]
fn a_drive_goes_to_a_machine_and_back() {
    let h = Home::new();
    let (id, other) = (h.machine("Web"), h.machine("Desk"));
    let mut d = h.ask("usb.list", Value::Null)[0].take();
    assert_eq!(d["machine"].take(), Value::Null);
    assert_eq!((&d["name"], &d["volumes"]), (&json!("Ultra Stick"), &json!(["PHOTOS"])));
    let connect = |id: &Value, read_only: bool| json!({"id": id, "drive": d, "read_only": read_only});

    // The Mac loses it, and the machine writes to it.
    h.ask("vm.connect_drive", connect(&id, false));
    assert!(h.used() && !h.file("mounted").exists());
    let s = h.status(&id);
    assert_eq!((&s["drives"][0]["id"], &s["drives"][0]["read_only"], &s["drive_port"]), (&json!("disk4"), &json!(false), &json!("ready")));
    assert_eq!(h.ask("usb.list", Value::Null)[0]["machine"]["name"], "Web");
    let e = h.fails("vm.connect_drive", connect(&other, false));
    assert!(e.message.contains("\"Web\" already has"), "{}", e.message);
    // Its memory does not fit without the drive.
    for (method, p) in [
        ("vm.action", json!({"id": id, "action": "save"})),
        ("checkpoint.create", json!({"id": id, "kind": "standard"})),
    ] {
        let e = h.fails(method, p);
        assert!(e.message.contains("\"Ultra Stick\". Eject it"), "{}", e.message);
    }
    h.ask("vm.disconnect_drive", json!({"id": id, "drive": "disk4"}));
    h.back();
    assert_eq!(h.status(&id)["drives"], json!([]));
    assert_eq!(h.fails("vm.disconnect_drive", json!({"id": id, "drive": "disk4"})).code, "not_found");

    // Only to read, and into the other machine right away.
    h.empty_stick();
    h.ask("vm.connect_drive", connect(&other, true));
    assert!(!h.used());
    h.ask("vm.action", json!({"id": other, "action": "turn_off"}));
    h.back();

    // Whatever goes wrong, the Mac has the drive afterwards.
    h.say("busy", true);
    let e = h.fails("vm.connect_drive", connect(&id, false));
    assert!(e.code == "busy" && e.message.ends_with("macOS says: Unmount was dissented by PID 77 (Preview)"), "{}", e.message);
    h.say("busy", false);
    h.say("refuse", true);
    let e = h.fails("vm.connect_drive", connect(&id, false));
    assert!(e.message.ends_with("macOS says: authopen: not today"), "{}", e.message);
    h.back();
    h.say("refuse", false);
    let mut next = connect(&id, false);
    next["drive"]["name"] = json!("Another one");
    assert_eq!(h.fails("vm.connect_drive", next).code, "not_found");
    assert!(!h.used() && h.status(&id)["drives"] == json!([]));

    // A worker that crashes.
    h.ask("vm.connect_drive", connect(&id, false));
    assert!(!h.file("mounted").exists());
    let folder = h.ask("vm.get", json!({"id": id}))["folder"].as_str().unwrap().to_owned();
    assert!(Command::new("pkill").args(["-KILL", "-f", &format!("run {folder}")]).status().unwrap().success());
    h.back();

    // Somebody pulls it out.
    h.start(&id);
    h.ask("vm.connect_drive", connect(&id, false));
    h.say("gone", true);
    h.until("the machine to notice", || h.status(&id)["drives"] == json!([]));
    let events = h.ask("events.list", json!({"id": id})).to_string();
    assert!(events.contains("Was it pulled out?"), "{events}");
    assert_eq!(h.ask("usb.list", Value::Null), json!([]));
    let asked = std::fs::read_to_string(h.file("asked")).unwrap();
    assert!(!asked.contains("Not expected"), "{asked}");
}

/// Machines from before keep their devices until somebody wants the port.
#[test]
fn an_older_machine_gets_its_port_at_the_next_start() {
    let root = std::env::temp_dir().join(format!("bx{}old", std::process::id()));
    let m = Manager::new(Paths::at(root.clone()), Path::new(env!("CARGO_BIN_EXE_boxolotl-vm")).into()).unwrap();
    let h = Home { m, root };
    let id = h.ask("vm.create", json!({"name": "Old", "guest": "linux", "disk": {"new": {"size_gib": 1}}}))["id"].take();
    let d = json!({"id": "disk4", "name": "Ultra", "size": 1, "sector": 512, "volumes": [], "locked": false});
    let set = |on: bool| {
        let mut c = h.ask("vm.get", json!({"id": id}))["config"].take();
        c["usb_drives"] = json!(on);
        h.ask("vm.update", c);
    };
    set(false);
    h.start(&id);
    let refused = |port: &str, words: &str| {
        assert_eq!(h.status(&id)["drive_port"], port);
        let e = h.fails("vm.connect_drive", json!({"id": id, "drive": d}));
        assert!(e.message.contains(words), "{}", e.message);
    };
    refused("off", "Turn on \"Take USB drives while it runs\"");
    set(true);
    refused("next_start", "at the next start");
    h.ask("vm.action", json!({"id": id, "action": "turn_off"}));
    h.until("the end", || h.ask("vm.get", json!({"id": id}))["summary"]["state"] == "off");
    h.start(&id);
    assert_eq!(h.status(&id)["drive_port"], "ready");
}

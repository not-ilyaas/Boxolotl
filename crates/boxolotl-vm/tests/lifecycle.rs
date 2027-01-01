//! Drives real worker processes through the manager, with the preview engine.

use boxolotl_core::Error;
use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

struct Home {
    m: Manager,
    root: PathBuf,
}

impl Home {
    fn new(name: &str) -> Self {
        static ONCE: Once = Once::new();
        // SAFETY: runs once, before any test in this process starts a thread
        // that reads the environment.
        ONCE.call_once(|| unsafe {
            std::env::set_var("BOXOLOTL_PREVIEW", "1");
            // A Mac has its Trash there, and what tests delete does not belong in it.
            std::env::set_var("HOME", std::env::temp_dir().join(format!("bx{}home", std::process::id())));
        });
        // Unix sockets need a short path.
        let root = std::env::temp_dir().join(format!("bx{}{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
        Self { m, root }
    }
    fn ask(&self, method: &str, p: Value) -> Value {
        self.m.call(method, p).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }
    fn fails(&self, method: &str, p: Value) -> Error {
        self.m.call(method, p).expect_err(method)
    }
    fn create(&self, more: Value) -> Value {
        let mut p = json!({"name": "Test", "guest": "linux", "disk": {"new": {"size_gib": 1}}});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.ask("vm.create", p)["id"].clone()
    }
    fn act(&self, id: &Value, action: &str) {
        // Forced, so that the tests also pass on a computer with little memory.
        self.ask("vm.action", json!({"id": id, "action": action, "force": true}));
    }
    fn get(&self, id: &Value) -> Value {
        self.ask("vm.get", json!({"id": id}))
    }
    fn state(&self, id: &Value) -> String {
        self.get(id)["summary"]["state"].as_str().unwrap().into()
    }
    fn until(&self, what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < end, "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn job(&self, started: &Value) -> Value {
        let id = started["job"]["id"].clone();
        let mut last = Value::Null;
        self.until("a job", || {
            let all = self.ask("jobs.list", Value::Null);
            last = all.as_array().unwrap().iter().find(|j| j["id"] == id).unwrap().clone();
            last["state"] != "running"
        });
        assert_eq!(last["state"], "done", "{last}");
        last["result"].clone()
    }
    fn disk(&self, id: &Value) -> PathBuf {
        let v = self.get(id);
        Path::new(v["folder"].as_str().unwrap()).join(v["config"]["drives"][0]["path"].as_str().unwrap())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for v in self.m.machines().unwrap_or_default() {
            if v.state.is_live() {
                let _ = self.m.call("vm.action", json!({"id": v.id, "action": "turn_off"}));
            }
        }
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.root).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn write(p: &Path, s: &str) {
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).open(p).unwrap().write_all(s.as_bytes()).unwrap();
}
fn read(p: &Path) -> String {
    use std::io::Read;
    let mut b = [0; 6];
    std::fs::File::open(p).unwrap().read_exact(&mut b).unwrap();
    String::from_utf8_lossy(&b).into_owned()
}

#[test]
fn a_whole_life() {
    let h = Home::new("life");
    let id = h.create(json!({}));
    assert_eq!(h.state(&id), "off");
    h.act(&id, "start");
    assert_eq!(h.state(&id), "running");
    assert_eq!(h.fails("vm.action", json!({"id": id, "action": "start"})).code, "wrong_state");
    h.until("the heartbeat and guest information", || {
        let s = h.get(&id)["summary"]["status"].clone();
        s["heartbeat"] == true && s["guest"]["hostname"] == "Test"
    });
    // Only QEMU's screens speak its language.
    assert_eq!(h.fails("vm.action", json!({"id": id, "action": "screen_sharing"})).code, "unsupported");
    h.act(&id, "pause");
    assert_eq!(h.state(&id), "paused");
    h.act(&id, "resume");
    h.act(&id, "save");
    assert_eq!(h.state(&id), "saved");
    // The saved memory fits only the hardware it was made on.
    let mut c = h.get(&id)["config"].clone();
    c["processor"]["count"] = json!(1);
    assert_eq!(h.fails("vm.update", c).code, "wrong_state");
    h.act(&id, "start");
    assert_eq!(h.state(&id), "running");
    assert!(!Path::new(h.get(&id)["folder"].as_str().unwrap()).join("saved-state").exists());
    h.act(&id, "shut_down");
    h.until("the guest to shut down", || h.state(&id) == "off");
    assert_eq!(h.get(&id)["summary"]["interrupted"], false);
    for a in ["pause", "connect", "screen_sharing"] {
        assert_eq!(h.fails("vm.action", json!({"id": id, "action": a})).code, "wrong_state", "{a}");
    }
}

#[test]
fn checkpoints_bring_the_disk_back() {
    let h = Home::new("chk");
    let id = h.create(json!({}));
    let disk = h.disk(&id);
    write(&disk, "first!");
    let a = h.ask("checkpoint.create", json!({"id": id, "name": "A"}))["checkpoint"].clone();
    write(&disk, "second");
    h.act(&id, "start");
    // While running: disks only, then with memory.
    let b = h.ask("checkpoint.create", json!({"id": id, "name": "B", "kind": "production"}))["checkpoint"].clone();
    let c = h.ask("checkpoint.create", json!({"id": id, "name": "C", "kind": "standard"}))["checkpoint"].clone();
    assert_eq!(h.state(&id), "running");
    assert_eq!(h.fails("checkpoint.apply", json!({"id": id, "checkpoint": a})).code, "wrong_state");
    h.act(&id, "turn_off");

    let list = h.get(&id)["checkpoints"].clone();
    let by = |i: &Value| list.as_array().unwrap().iter().find(|x| x["id"] == *i).unwrap().clone();
    assert_eq!((by(&b)["parent"].clone(), by(&c)["parent"].clone()), (a.clone(), b.clone()));
    assert_eq!((by(&b)["has_state"].clone(), by(&c)["has_state"].clone()), (json!(false), json!(true)));

    h.ask("checkpoint.apply", json!({"id": id, "checkpoint": a}));
    assert_eq!(read(&disk), "first!");
    h.ask("checkpoint.apply", json!({"id": id, "checkpoint": c}));
    assert_eq!((read(&disk).as_str(), h.state(&id).as_str()), ("second", "saved"));
    h.act(&id, "start");
    h.act(&id, "turn_off");
    // Deleting the middle one keeps its child.
    h.ask("checkpoint.delete", json!({"id": id, "checkpoint": b}));
    let left = h.get(&id)["checkpoints"].clone();
    assert_eq!(left.as_array().unwrap().len(), 2);
    assert_eq!(left[1]["parent"], a);
}

#[test]
fn copies_are_independent() {
    let h = Home::new("copy");
    let id = h.create(json!({}));
    write(&h.disk(&id), "origin");
    let twin = h.job(&h.ask("vm.clone", json!({"id": id, "name": "Twin"})))["id"].clone();
    write(&h.disk(&twin), "twin!!");
    assert_eq!(read(&h.disk(&id)), "origin");
    assert_ne!(h.get(&id)["config"]["nics"][0]["mac"], h.get(&twin)["config"]["nics"][0]["mac"]);

    let out = h.root.join("Exports");
    let folder = h.job(&h.ask("vm.export", json!({"id": id, "to": out})))["folder"].clone();
    assert_eq!(h.ask("vm.inspect_import", json!({"path": folder}))["already_here"], true);
    assert_eq!(h.fails("vm.import", json!({"path": folder})).code, "exists");
    let back = h.job(&h.ask("vm.import", json!({"path": folder, "copy": true})))["id"].clone();
    assert_eq!(read(&h.disk(&back)), "origin");
    // Two machines with one name could not be told apart.
    let name = |id: &Value| h.get(id)["config"]["name"].as_str().unwrap().to_owned();
    let third = h.job(&h.ask("vm.import", json!({"path": folder, "copy": true})))["id"].clone();
    assert_eq!([name(&id), name(&back), name(&third)], ["Test", "Test 2", "Test 3"]);
    h.ask("vm.delete", json!({"id": third}));

    let gone = h.ask("vm.delete", json!({"id": twin}));
    assert!(Path::new(gone["trash"].as_str().unwrap()).is_dir());
    assert_eq!(h.ask("vms.list", Value::Null).as_array().unwrap().len(), 2);
}

#[test]
fn templates_make_new_machines() {
    let h = Home::new("tpl");
    let nat = h.ask("switches.list", Value::Null)[0]["id"].clone();
    let id = h.create(json!({"name": "Base", "switch": nat, "processors": 1, "notes": "Hello"}));
    write(&h.disk(&id), "base 1");
    std::fs::write(h.root.join("a.iso"), "x").unwrap();
    let mut c = h.get(&id)["config"].clone();
    c["nics"][0]["forwards"] = json!([{"protocol": "tcp", "mac_port": 28080, "port": 80, "local_only": true}]);
    c["automation"]["start"] = json!("always");
    let dvd = json!({"id": "11111111-2222-3333-4444-555555555555", "kind": "dvd", "bus": "usb", "path": h.root.join("a.iso")});
    c["drives"].as_array_mut().unwrap().push(dvd);
    h.ask("vm.update", c);
    let templates = || h.ask("templates.list", Value::Null).as_array().unwrap().clone();
    let save = |more: Value| {
        let mut p = json!({"id": id, "name": "Small"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        h.m.call("template.save", p)
    };

    // Only a disk that was shut down is complete.
    h.act(&id, "start");
    assert!(save(json!({})).unwrap_err().message.contains("Shut the machine down"));
    h.act(&id, "save");
    assert!(save(json!({})).unwrap_err().message.contains("not complete"));
    h.act(&id, "delete_saved_state");
    assert!(templates().is_empty());

    h.job(&save(json!({})).unwrap());
    let t = templates()[0].clone();
    assert_eq!((&t["name"], &t["notes"], &t["processors"], &t["switch"]), (&json!("Small"), &json!("Hello"), &json!(1), &nat));
    // Machines cannot be mistaken for it, nor it for a machine.
    assert_eq!(h.ask("vms.list", Value::Null).as_array().unwrap().len(), 1);
    assert_eq!(h.fails("vm.action", json!({"id": t["id"], "action": "start"})).code, "not_found");
    assert_eq!(h.fails("template.delete", json!({"id": id})).code, "not_found");
    let folder = h.root.join("Virtual Machines/Templates/Small.boxvm");
    assert!(h.fails("vm.import", json!({"path": folder})).message.contains("is a template"));
    assert_eq!(h.ask("disks.list", Value::Null).as_array().unwrap().len(), 1);

    // What happens to the original later does not matter.
    write(&h.disk(&id), "base 2");
    let made = h.ask("template.use", json!({"template": t["id"], "name": "One"}));
    let one = h.job(&made)["id"].clone();
    assert_eq!(read(&h.disk(&one)), "base 1");
    let (a, b) = (h.get(&id)["config"].clone(), h.get(&one)["config"].clone());
    assert_eq!((&b["name"], &b["nics"][0]["switch"], &b["nics"][0]["forwards"]), (&json!("One"), &nat, &json!([])));
    assert_eq!((&b["automation"]["start"], &b["drives"][1]["path"]), (&json!("if_was_running"), &Value::Null));
    for part in ["/id", "/nics/0/id", "/nics/0/mac"] {
        assert_ne!(a.pointer(part), b.pointer(part), "{part}");
    }
    h.act(&one, "start");
    h.act(&one, "turn_off");
    let two = h.job(&h.ask(
        "template.use",
        json!({"template": t["id"], "name": "Two", "processors": 2, "memory_mib": 3072, "switch": null}),
    ))["id"]
        .clone();
    let c = h.get(&two)["config"].clone();
    assert_eq!((&c["processor"]["count"], &c["memory"]["startup_mib"], &c["nics"][0]["switch"]), (&json!(2), &json!(3072), &Value::Null));
    for (change, says) in [
        (json!({"name": " "}), "Give it a name"),
        (json!({"processors": 0}), "virtual processors"),
        (json!({"memory_mib": 1}), "at least 32 MB"),
        (json!({"switch": two}), "switch no longer exists"),
        (json!({"template": two}), "template does not exist"),
    ] {
        let mut p = json!({"template": t["id"], "name": "Bad"});
        p.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        assert!(h.fails("template.use", p).message.contains(says), "{change}");
    }
    assert_eq!(h.ask("vms.list", Value::Null).as_array().unwrap().len(), 3);

    // One name, one template. The old one goes to the Trash when it is replaced.
    assert_eq!(save(json!({"name": "small"})).unwrap_err().code, "exists");
    h.job(&save(json!({"replace": true})).unwrap());
    let all = templates();
    assert!(all.len() == 1 && all[0]["id"] != t["id"] && !folder.exists());
    let trash = if cfg!(target_os = "macos") { std::env::home_dir().unwrap().join(".Trash") } else { h.root.join("Trash") };
    assert!(trash.join("Small.boxvm/machine.json").is_file());
    let last = h.job(&h.ask("template.use", json!({"template": all[0]["id"], "name": "Three"})))["id"].clone();
    assert_eq!(read(&h.disk(&last)), "base 2");
    h.job(&save(json!({"name": "Other"})).unwrap());
    let t = templates()[0].clone();
    assert_eq!(h.fails("template.rename", json!({"id": t["id"], "name": "Small"})).code, "exists");
    h.ask("template.rename", json!({"id": t["id"], "name": "other"}));
    assert_eq!(templates()[0]["name"], "other");
    let gone = h.ask("template.delete", json!({"id": t["id"]}));
    assert!(Path::new(gone["trash"].as_str().unwrap()).is_dir());
    assert_eq!(templates().len(), 1);

    // A disk that needs another one is refused.
    let (base, child) = (h.root.join("base.vhdx"), h.root.join("child.vhdx"));
    h.job(&h.ask("disk.create", json!({"path": base, "format": "vhdx", "layout": "dynamic", "size_gib": 1})));
    h.job(&h.ask("disk.create", json!({"path": child, "format": "vhdx", "layout": "differencing", "parent": base})));
    let part = h.create(json!({"name": "Part", "engine": "qemu", "disk": {"existing": {"path": child}}}));
    let e = h.fails("template.save", json!({"id": part, "name": "Part"}));
    assert!(e.message.contains("child.vhdx only holds the differences"), "{}", e.message);
}

#[test]
fn a_hyper_v_disk_becomes_a_machine() {
    let h = Home::new("vhd");
    std::fs::create_dir_all(&h.root).unwrap();
    let (raw, vhdx) = (h.root.join("a.img"), h.root.join("a.vhdx"));
    std::fs::File::create(&raw).unwrap().set_len(64 << 20).unwrap();
    write(&raw, "hyperv");
    h.job(&h.ask("disk.convert", json!({"from": raw, "to": vhdx, "format": "vhdx"})));
    let made = h.ask(
        "vm.create",
        json!({"name": "Moved", "guest": "linux", "disk": {"import": {"path": vhdx}}}),
    );
    let id = h.job(&made)["id"].clone();
    assert_eq!(read(&h.disk(&id)), "hyperv");
    h.act(&id, "start");
    assert_eq!(h.state(&id), "running");
}

#[test]
fn a_crash_is_noticed_and_repaired() {
    let h = Home::new("crash");
    let id = h.create(json!({}));
    h.act(&id, "start");
    let folder = PathBuf::from(h.get(&id)["folder"].as_str().unwrap());
    // Another worker must not touch a machine that is running.
    let second = std::process::Command::new(env!("CARGO_BIN_EXE_boxolotl-vm"))
        .arg("run")
        .arg(&folder)
        .env("BOXOLOTL_HOME", &h.root)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));
    assert_eq!(h.state(&id), "running");

    // What a power failure leaves behind: the marker, and nobody listening.
    h.act(&id, "turn_off");
    std::fs::write(folder.join("running"), "running").unwrap();
    assert_eq!(h.get(&id)["summary"]["interrupted"], true);
    let started = h.m.autostart().unwrap();
    assert!(started.len() == 1 && started[0].1.is_ok(), "{started:?}");
    assert_eq!(h.state(&id), "running");
}

#[test]
fn the_mac_stays_awake_while_a_machine_works() {
    let h = Home::new("awake");
    // A file from before the setting existed.
    std::fs::create_dir_all(&h.root).unwrap();
    std::fs::write(Paths::at(h.root.clone()).settings_file(), r#"{"confirm_turn_off": false}"#).unwrap();
    let mut s = h.ask("host.settings", Value::Null)["settings"].clone();
    assert_eq!((&s["keep_awake"], &s["confirm_turn_off"]), (&json!(true), &json!(false)));

    let id = h.create(json!({}));
    let awake = || h.get(&id)["summary"]["status"]["awake"] == true;
    let sleeps = || h.get(&id)["summary"]["status"]["awake"] == false;
    h.act(&id, "start");
    h.until("a machine that works", awake);
    h.act(&id, "pause");
    h.until("a machine that rests", sleeps);
    h.act(&id, "resume");
    h.until("a machine that works again", awake);
    // It counts at once, also for a machine that is on.
    s["keep_awake"] = json!(false);
    h.ask("host.save_settings", json!({"settings": s}));
    h.until("the setting", sleeps);
    s["keep_awake"] = json!(true);
    h.ask("host.save_settings", json!({"settings": s}));
    h.until("the setting to return", awake);
}

#[test]
fn settings_and_switches_respect_running_machines() {
    let h = Home::new("set");
    let s = h.ask(
        "switch.save",
        json!({"id": "00000000-0000-0000-0000-000000000000", "name": "Lab", "kind": "private"}),
    )["id"].clone();
    let id = h.create(json!({"switch": s}));
    h.act(&id, "start");
    let mut c = h.get(&id)["config"].clone();
    c["name"] = json!("Renamed");
    c["memory"]["weight"] = json!(80);
    h.ask("vm.update", c.clone());
    assert_eq!(h.get(&id)["summary"]["name"], "Renamed");
    // Not a fixed size: it could be the one that suits this computer.
    c["memory"]["startup_mib"] = json!(c["memory"]["startup_mib"].as_u64().unwrap() + 1024);
    assert_eq!(h.fails("vm.update", c).code, "wrong_state");
    assert_eq!(h.fails("switch.delete", json!({"id": s})).code, "wrong_state");
    assert_eq!(h.fails("vm.delete", json!({"id": id})).code, "wrong_state");
    h.act(&id, "turn_off");
    h.ask("switch.delete", json!({"id": s}));
    assert_eq!(h.get(&id)["config"]["nics"][0]["switch"], Value::Null);
}

#[test]
fn only_a_running_or_stopped_machine_gets_another_screen_size() {
    let h = Home::new("size");
    let id = h.create(json!({"guest": "windows"}));
    let mut c = h.get(&id)["config"].clone();
    h.act(&id, "start");
    c["display"]["width"] = json!(1600);
    assert_eq!(h.get(&id)["summary"]["resizes"], false);
    assert_eq!(h.fails("vm.update", c.clone()).code, "wrong_state");
    h.act(&id, "turn_off");
    c["display"]["virtio"] = json!(true);
    h.ask("vm.update", c.clone());
    h.act(&id, "start");
    c["display"]["width"] = json!(1920);
    assert_eq!(h.ask("vm.update", c.clone()), json!({"warning": null}));
    let now = h.get(&id);
    assert_eq!((&now["summary"]["resizes"], &now["config"]["display"]["width"]), (&json!(true), &json!(1920)));
    c["display"]["height"] = json!(100);
    assert_eq!(h.fails("vm.update", c.clone()).code, "invalid");
    h.act(&id, "save");
    c["display"]["height"] = json!(1080);
    assert_eq!(h.fails("vm.update", c).code, "wrong_state");
}

#[test]
fn macos_is_installed_on_first_start() {
    let h = Home::new("mac");
    let id = h.create(json!({"name": "Mac", "guest": "mac_os"}));
    h.act(&id, "start");
    let s = h.get(&id)["summary"].clone();
    assert_eq!(s["state"], "installing");
    assert!(s["status"]["progress"].is_number());
    h.until("the installation", || h.state(&id) == "running");
    assert_eq!(h.get(&id)["config"]["pending_restore_image"], Value::Null);
}

#[test]
fn machines_with_our_helper_say_how_their_clipboard_is_shared() {
    let h = Home::new("clip");
    let (linux, mac) = (h.create(json!({})), h.create(json!({"name": "Mac", "guest": "mac_os"})));
    let clipboard = |id: &Value| h.get(id)["summary"]["status"]["clipboard"].clone();
    // What the machine has is up to the program. Someone who changes the
    // settings may have an older view of it.
    let folder = h.get(&mac)["folder"].as_str().unwrap().to_owned();
    let file = Path::new(&folder).join("machine.json");
    let mut c = h.get(&mac)["config"].clone();
    let before = c.clone();
    c["clipboard_devices"] = json!(true);
    c["pending_restore_image"] = Value::Null;
    std::fs::write(&file, c.to_string()).unwrap();
    h.ask("vm.update", before.clone());
    assert_eq!(h.get(&mac)["config"]["clipboard_devices"], true);

    h.act(&linux, "start");
    h.act(&mac, "start");
    assert_eq!((clipboard(&linux), clipboard(&mac)), (Value::Null, json!("waiting")));
    let windows = json!({"name": "Windows", "guest": "windows", "engine": "qemu"});
    let mut old = windows.clone();
    (old["name"], old["arch"], old["bios"]) = (json!("Old"), json!("x86_64"), json!(true));
    let (windows, old) = (h.create(windows), h.create(old));
    h.act(&windows, "start");
    h.act(&old, "start");
    assert_eq!((clipboard(&windows), clipboard(&old)), (json!("waiting"), Value::Null));
    // The devices belong to the hardware, so the switch for them does too.
    let mut c = h.get(&mac)["config"].clone();
    c["clipboard"] = json!(false);
    assert_eq!(h.fails("vm.update", c.clone()).code, "wrong_state");
    h.act(&mac, "turn_off");
    h.ask("vm.update", c);
    h.act(&mac, "start");
    assert_eq!(clipboard(&mac), Value::Null);
}

#[test]
fn files_reach_the_guest_only_when_allowed() {
    let h = Home::new("file");
    let id = h.create(json!({}));
    let f = h.root.join("note.txt");
    std::fs::write(&f, vec![7u8; 100_000]).unwrap();
    h.act(&id, "start");
    let p = json!({"id": id, "from": f, "to": "/tmp/note.txt"});
    assert_eq!(h.fails("vm.copy_file", p.clone()).code, "wrong_state");
    let mut c = h.get(&id)["config"].clone();
    c["integration"]["guest_files"] = json!(true);
    h.ask("vm.update", c);
    assert_eq!(h.ask("vm.copy_file", p)["bytes"], 100_000);
}

#[test]
fn a_machine_from_hyper_v() {
    let h = Home::new("hv");
    let export = h.root.join("export/Old box");
    std::fs::create_dir_all(export.join("Virtual Machines")).unwrap();
    let vhdx = export.join("Virtual Hard Disks/System.vhdx");
    let raw = h.root.join("raw.img");
    h.job(&h.ask("disk.create", json!({"path": raw, "size_gib": 1})));
    write(&raw, "from-h");
    h.job(&h.ask("disk.convert", json!({"from": raw, "to": vhdx, "format": "vhdx"})));
    let settings = |name: &str| {
        format!(
            r#"<?xml version="1.0"?><configuration>
            <_83f8638b-8dca-4152-9eda-2ca8b33039b4_><controller0><drive0>
              <pathname type="string">D:\VMs\Old box\Virtual Hard Disks\System.vhdx</pathname><type type="string">VHD</type>
            </drive0></controller0></_83f8638b-8dca-4152-9eda-2ca8b33039b4_>
            <properties><name type="string">{name}</name><subtype type="integer">0</subtype></properties>
            <settings><memory><bank><size type="integer">1024</size></bank></memory>
              <processors><count type="integer">1</count></processors></settings></configuration>"#
        )
    };
    let xml = export.join("Virtual Machines/55225880-49C0-4438-9CE2-5A01402FD8CB.xml");
    std::fs::write(&xml, settings("Old box")).unwrap();

    let seen = h.ask("vm.inspect_import", json!({"path": export}));
    assert_eq!((&seen["hyperv"], &seen["config"]["boot"]["kind"]), (&json!(true), &json!("bios")));
    let r = h.job(&h.ask("vm.import", json!({"path": export, "guest": "windows"})));
    let c = h.get(&r["id"])["config"].clone();
    assert_eq!((&c["name"], &c["guest"], &c["drives"][0]["bus"]), (&json!("Old box"), &json!("windows"), &json!("ide")));
    assert_eq!(read(&h.disk(&r["id"])), "from-h");
    assert!(vhdx.is_file());
    let again = h.job(&h.ask("vm.import", json!({"path": export, "guest": "windows"})));
    assert_eq!(h.get(&again["id"])["config"]["name"], "Old box 2");
    h.ask("vm.delete", json!({"id": again["id"]}));
    h.act(&r["id"], "start");

    // With two machines in the folder, one has to be chosen.
    let second = xml.with_file_name("6C09BB55-D683-4DA0-8931-C9BF705F6480.xml");
    std::fs::write(&second, settings("Second")).unwrap();
    let all = h.ask("vm.inspect_import", json!({"path": export}));
    assert_eq!(all["machines"].as_array().unwrap().len(), 2);
    assert_eq!(h.fails("vm.import", json!({"path": export})).code, "invalid");
    h.job(&h.ask("vm.import", json!({"path": second})));
    assert_eq!(h.m.machines().unwrap().len(), 2);
}

#[test]
fn a_picture_of_the_screen() {
    let h = Home::new("pic");
    let id = h.create(json!({}));
    h.act(&id, "start");
    let p = h.ask("vm.picture", json!({"id": id}));
    assert_eq!(p["mime"], "image/svg+xml");
    assert!(p["data"].as_str().unwrap().len() > 100);
}

#[test]
fn text_goes_in_and_comes_out() {
    let h = Home::new("text");
    let id = h.create(json!({}));
    let paste = |text: &str| json!({"id": id, "text": text});
    assert_eq!(h.fails("vm.type_text", paste("ls")).code, "not_running");
    h.act(&id, "start");
    h.ask("vm.type_text", paste("root\r\necho 'Hi' | wc\n"));
    let screen = h.ask("vm.screen_text", json!({"id": id}))["text"].as_str().unwrap().to_owned();
    assert!(screen.ends_with("Test login: root\necho 'Hi' | wc"), "{screen}");
    // The events say that something was typed, but never what.
    let events = h.ask("events.list", Value::Null).to_string();
    assert!(events.contains("pasted characters into the machine") && !events.contains("echo"), "{events}");
    // Nothing of a text that cannot be typed completely.
    let e = h.fails("vm.type_text", paste("rm -r ./é"));
    assert!(e.message.contains("for: é."), "{}", e.message);
    assert_eq!(h.fails("vm.type_text", paste("\n")).code, "invalid");
    assert_eq!(h.ask("vm.screen_text", json!({"id": id}))["text"], screen);
    h.act(&id, "pause");
    assert_eq!(h.fails("vm.type_text", paste("ls")).code, "wrong_state");
    assert_eq!(h.ask("app.about", Value::Null)["author"], "not-ilyaas");
}

/// As in the installed app, where each machine is an app of its own in the Dock.
#[test]
fn each_machine_runs_under_its_name() {
    let mut h = Home::new("dock");
    let inside = h.root.join("Boxolotl.app/Contents/MacOS");
    std::fs::create_dir_all(&inside).unwrap();
    let worker = inside.join("boxolotl-vm");
    std::fs::copy(env!("CARGO_BIN_EXE_boxolotl-vm"), &worker).unwrap();
    h.m = Manager::new(Paths::at(h.root.clone()), worker.clone()).unwrap();
    let id = h.create(json!({"name": "Web shop"}));
    h.act(&id, "start");
    assert_eq!(h.state(&id), "running");
    let own = h.root.join("Dock").join(id.as_str().unwrap()).join("Web shop.app/Contents/MacOS/boxolotl-vm");
    assert!(own.is_file());
    #[cfg(target_os = "linux")]
    let runs = |p: &Path| {
        let all = std::fs::read_dir("/proc").unwrap().flatten().map(|d| d.path());
        let mine: Vec<_> = all.filter(|d| std::fs::read_link(d.join("exe")).is_ok_and(|e| e == p)).collect();
        // Switches and replication start from the real program, not from the copy.
        for d in &mine {
            let env = std::fs::read(d.join("environ")).unwrap();
            let wanted = format!("BOXOLOTL_WORKER={}", worker.display());
            assert!(env.split(|b| *b == 0).any(|v| v == wanted.as_bytes()));
        }
        mine.len()
    };
    #[cfg(target_os = "linux")]
    assert_eq!((runs(&own), runs(&worker)), (1, 0));
    h.act(&id, "turn_off");
    h.until("the process to end", || h.state(&id) == "off");

    // An app that does not run is no reason not to start.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Not into the old file: its process may still be leaving.
        std::fs::remove_file(&own).unwrap();
        std::fs::write(&own, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        h.act(&id, "start");
        assert_eq!(h.state(&id), "running");
        #[cfg(target_os = "linux")]
        assert_eq!((runs(&own), runs(&worker)), (0, 1));
        h.act(&id, "turn_off");
        h.until("the process to end", || h.state(&id) == "off");
    }
    // Windows keeps the folder of a process that is still leaving.
    h.until("the machine to go", || match h.m.call("vm.delete", json!({"id": id})) {
        Err(e) if !cfg!(windows) => panic!("{e:?}"),
        r => r.is_ok(),
    });
    assert!(!own.exists());
}

/// Four gigabytes stay with macOS, unless someone insists.
#[test]
fn memory_for_the_mac() {
    let h = Home::new("mem");
    // The very first request, before anything has asked about the memory.
    let first = h.create(json!({"memory": {"startup_mib": 256}}));
    let h = Home { m: Manager::new(Paths::at(h.root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap(), root: h.root.clone() };
    h.ask("vm.action", json!({"id": first, "action": "start"}));
    h.act(&first, "turn_off");
    h.until("the first machine to be off", || h.state(&first) == "off");

    let i = h.ask("host.info", Value::Null);
    let total = i["memory_total_mib"].as_u64().unwrap() / 1024 * 1024;
    let start = |id: &Value| h.m.call("vm.action", json!({"id": id, "action": "start"}));
    let sized = |name: &str, mib: u64| h.create(json!({"name": name, "memory": {"startup_mib": mib}}));

    // Nobody chose a size, so it is a share of this computer.
    let id = h.create(json!({}));
    let c = h.get(&id)["config"].clone();
    assert_eq!(c["memory"]["startup_mib"], i["shares"]["linux"]["memory_mib"]);
    assert_eq!(c["processor"]["count"], i["shares"]["linux"]["processors"]);

    let large = sized("Large", total);
    let e = start(&large).unwrap_err();
    assert_eq!(e.code, "memory_short");
    assert!(e.message.contains("4 GB should stay with macOS"), "{}", e.message);
    assert_eq!(h.state(&large), "off");
    h.act(&large, "start");
    // What runs already counts, also when it was forced.
    let small = sized("Small", 512);
    assert_eq!(start(&small).unwrap_err().code, "memory_short");
    h.act(&large, "turn_off");
    h.until("the machine to be off", || h.state(&large) == "off");

    // Two that only fit one at a time, started at the same moment.
    if total > 5120 {
        let half = (total - 4096) / 2 + 512;
        let two = [sized("One", half), sized("Two", half)];
        let done: Vec<_> = std::thread::scope(|s| {
            let t: Vec<_> = two.iter().map(|id| s.spawn(|| start(id).map_err(|e| e.code))).collect();
            t.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(done.iter().filter(|r| r.is_ok()).count(), 1, "{done:?}");
        assert!(done.contains(&Err("memory_short".into())));
    }
}

/// In the Finder a machine is one file, so people choose the folder around it.
#[test]
fn import_from_the_folder_around() {
    let h = Home::new("around");
    let to = h.root.join("Exports");
    let id = h.create(json!({}));
    h.job(&h.ask("vm.export", json!({"id": id, "to": to})));
    let seen = h.ask("vm.inspect_import", json!({"path": to}));
    assert_eq!((&seen["config"]["name"], &seen["already_here"]), (&json!("Test"), &json!(true)));
    assert_eq!(Path::new(seen["path"].as_str().unwrap()), to.join("Test.boxvm"));
    h.job(&h.ask("vm.import", json!({"path": to, "copy": true})));

    h.job(&h.ask("vm.export", json!({"id": id, "to": to})));
    let all = h.ask("vm.inspect_import", json!({"path": to}));
    assert_eq!(all["machines"].as_array().unwrap().len(), 2);
    assert_eq!(h.fails("vm.import", json!({"path": to})).code, "invalid");

    let disks = h.ask("disks.list", Value::Null);
    assert_eq!(disks.as_array().unwrap().len(), 2);
    assert!(Path::new(disks[0]["path"].as_str().unwrap()).is_file());
}

#[test]
fn old_screens_change_once_and_the_zoom_anytime() {
    let h = Home::new("zoom");
    let id = h.create(json!({}));
    let folder = PathBuf::from(h.get(&id)["folder"].as_str().unwrap());
    let file = folder.join("machine.json");
    let display = || h.get(&id)["config"]["display"].clone();
    assert_eq!((&display()["width"], &display()["zoom"]), (&json!(1280), &json!(100)));
    // As the first versions wrote it.
    let old = || {
        let mut c: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        c["display"] = json!({"width": 1920, "height": 1200, "ppi": 110, "auto_resize": true});
        std::fs::write(&file, c.to_string()).unwrap();
    };
    old();
    h.act(&id, "start");
    assert_eq!((&display()["width"], &display()["zoom"]), (&json!(1280), &json!(100)));

    let mut c = h.get(&id)["config"].clone();
    c["display"]["zoom"] = json!(150);
    h.ask("vm.update", c.clone());
    assert_eq!(display()["zoom"], 150);
    c["display"]["width"] = json!(1024);
    assert_eq!(h.fails("vm.update", c.clone()).code, "wrong_state");
    c["display"]["zoom"] = json!(20);
    assert_eq!(h.fails("vm.update", c).code, "invalid");

    // A saved machine only fits the screen that it was saved with.
    h.act(&id, "save");
    old();
    h.act(&id, "start");
    assert_eq!((&display()["width"], &display()["zoom"]), (&json!(1920), &json!(0)));
}

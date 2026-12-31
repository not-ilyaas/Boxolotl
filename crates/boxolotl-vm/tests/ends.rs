//! Machines that do not stay on, and installers that cannot start.

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SECTOR: usize = 2048;

/// The least a disc needs to be started by UEFI: EFI/BOOT with one file.
fn installer(path: &Path, boot_file: &str) {
    let mut d = vec![0u8; 24 * SECTOR];
    let mut put = |at: usize, name: &[u8], sector: u32| {
        let len = 34 + name.len();
        d[at] = len as u8;
        d[at + 2..at + 6].copy_from_slice(&sector.to_le_bytes());
        d[at + 10..at + 14].copy_from_slice(&(SECTOR as u32).to_le_bytes());
        d[at + 25] = 2;
        d[at + 32] = name.len() as u8;
        d[at + 33..at + 33 + name.len()].copy_from_slice(name);
    };
    put(16 * SECTOR + 156, b"\0", 20);
    put(20 * SECTOR, b"EFI", 21);
    put(21 * SECTOR, b"BOOT", 22);
    put(22 * SECTOR, boot_file.as_bytes(), 23);
    d[16 * SECTOR..16 * SECTOR + 7].copy_from_slice(b"\x01CD001\x01");
    std::fs::write(path, d).unwrap();
}

struct Home(Manager, PathBuf);

impl Home {
    fn ask(&self, method: &str, p: Value) -> Value {
        self.0.call(method, p).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }
    fn start(&self, id: &Value) {
        self.ask("vm.action", json!({"id": id, "action": "start", "force": true}));
    }
    fn summary(&self, id: &Value) -> Value {
        self.ask("vm.get", json!({"id": id}))["summary"].clone()
    }
    /// Waits until the machine is off and says why.
    fn trouble(&self, id: &Value) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.summary(id);
            if let (Some("off"), Some(t)) = (s["state"].as_str(), s["trouble"].as_str())
                // How a process ended is only noted where machines are real.
                && (s["interrupted"] == false || t.contains("Ended with") || (cfg!(windows) && t.contains("terrible")))
            {
                return t.into();
            }
            assert!(Instant::now() < end, "still {s}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for m in self.0.machines().unwrap_or_default() {
            let _ = self.0.call("vm.action", json!({"id": m.id, "action": "turn_off"}));
        }
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// One test, because the environment belongs to the whole process.
#[test]
fn a_machine_says_why_it_stopped() {
    let ends = |how: &str| {
        // SAFETY: nothing else in this process uses the environment meanwhile.
        unsafe { std::env::set_var("BOXOLOTL_PREVIEW_END", how) }
    };
    // SAFETY: as above.
    unsafe { std::env::set_var("BOXOLOTL_PREVIEW", "1") };
    let root = std::env::temp_dir().join(format!("bx{}ends", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let h = Home(Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap(), root.clone());
    let arm = cfg!(target_arch = "aarch64");
    let (right, wrong) = (root.join("right.iso"), root.join("wrong.iso"));
    installer(&right, if arm { "BOOTAA64.EFI;1" } else { "BOOTX64.EFI;1" });
    installer(&wrong, if arm { "BOOTX64.EFI;1" } else { "BOOTAA64.EFI;1" });
    let new = |name: &str, media: Option<&Path>| {
        json!({"name": name, "guest": "linux", "disk": {"new": {"size_gib": 1}}, "media": media})
    };

    // An installer for another processor is refused, and leaves nothing behind.
    let e = h.0.call("vm.create", new("Wrong", Some(&wrong))).unwrap_err();
    assert_eq!(e.code, "wrong_processor");
    assert!(e.message.starts_with("wrong.iso is for "), "{}", e.message);
    assert!(h.0.machines().unwrap().is_empty());

    // It can still get into a drive later. That only matters while nothing
    // else could start.
    let id = h.ask("vm.create", new("Test", Some(&right)))["id"].clone();
    let mut v = h.ask("vm.get", json!({"id": id}));
    let folder = PathBuf::from(v["folder"].as_str().unwrap());
    v["config"]["drives"][1]["path"] = json!(wrong);
    h.ask("vm.update", v["config"].clone());
    let e = h.0.call("vm.action", json!({"id": id, "action": "start", "force": true})).unwrap_err();
    assert_eq!(e.code, "wrong_processor");
    let disk = folder.join(v["config"]["drives"][0]["path"].as_str().unwrap());
    {
        use std::io::{Seek, Write};
        let mut f = std::fs::OpenOptions::new().write(true).open(disk).unwrap();
        f.seek(std::io::SeekFrom::Start(512)).unwrap();
        f.write_all(b"EFI PART").unwrap();
    }
    h.start(&id);
    // Turned off on purpose, so there is nothing to explain.
    h.ask("vm.action", json!({"id": id, "action": "turn_off"}));
    assert_eq!(h.summary(&id)["trouble"], Value::Null);
    // The same when the guest was asked to shut down right away.
    h.start(&id);
    h.ask("vm.action", json!({"id": id, "action": "shut_down"}));
    let end = Instant::now() + Duration::from_secs(20);
    while h.summary(&id)["state"] != "off" {
        assert!(Instant::now() < end, "did not shut down");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(h.summary(&id)["trouble"], Value::Null);

    ends("stop");
    h.start(&id);
    let t = h.trouble(&id);
    assert!(t.starts_with("Stopped by itself after ") && t.contains("Open its screen"), "{t}");
    let empty = h.ask("vm.create", new("Empty", None))["id"].clone();
    h.start(&empty);
    let t = h.trouble(&empty);
    assert!(t.contains("no installer"), "{t}");
    let fits = h.ask("vm.create", new("Fits", Some(&right)))["id"].clone();
    h.start(&fits);
    let t = h.trouble(&fits);
    assert!(t.contains("right.iso is made for its processor"), "{t}");

    ends("crash");
    h.start(&empty);
    let t = h.trouble(&empty);
    assert!(t.contains("ended unexpectedly") && t.contains("*** Something terrible happened"), "{t}");
    assert_eq!(h.summary(&empty)["interrupted"], true);

    // The next good start clears it.
    ends("");
    h.start(&empty);
    let s = h.summary(&empty);
    assert_eq!((&s["state"], &s["trouble"]), (&json!("running"), &Value::Null));
}

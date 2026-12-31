//! A Mac that shuts down or restarts while a big machine runs.
#![cfg(unix)]

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

struct Home {
    m: Manager,
    root: PathBuf,
    id: Value,
}

impl Home {
    /// With a running machine whose memory takes 6 seconds to save.
    fn new(name: &str) -> Self {
        static ONCE: Once = Once::new();
        // SAFETY: runs once, before any test in this process starts a thread
        // that reads the environment.
        ONCE.call_once(|| unsafe {
            std::env::set_var("BOXOLOTL_PREVIEW", "1");
            std::env::set_var("BOXOLOTL_PREVIEW_SAVE_MS", "6000");
        });
        let root = std::env::temp_dir().join(format!("bh{}{name}", std::process::id()));
        let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
        let new = json!({"name": "Big", "guest": "linux", "disk": {"new": {"size_gib": 1}}});
        let id = m.call("vm.create", new).unwrap()["id"].clone();
        let h = Self { m, root, id };
        h.act("start");
        h
    }
    fn act(&self, action: &str) {
        self.m.call("vm.action", json!({"id": self.id, "action": action, "force": true})).unwrap();
    }
    fn vm(&self) -> Value {
        self.m.call("vm.get", json!({"id": self.id})).unwrap()
    }
    fn until(&self, state: &str) {
        let end = Instant::now() + Duration::from_secs(25);
        while self.vm()["summary"]["state"] != state {
            assert!(Instant::now() < end, "never {state}: {:?}", self.events());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn events(&self) -> Vec<String> {
        let all = self.m.call("events.list", Value::Null).unwrap();
        all.as_array().unwrap().iter().map(|e| e["message"].as_str().unwrap().into()).collect()
    }
    /// macOS sends a quit event and a signal. Two signals do the same here.
    fn the_mac_stops(&self) {
        for _ in 0..2 {
            let s = Command::new("pkill").args(["-TERM", "-f", self.vm()["folder"].as_str().unwrap()]).status();
            assert!(s.unwrap().success());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    /// The machine was saved once and without a fight, and continues.
    fn all_is_well(&self) {
        self.until("saved");
        std::thread::sleep(Duration::from_millis(400));
        let e = self.events();
        let count = |what: &str| e.iter().filter(|e| e.contains(what)).count();
        assert_eq!((count("instead of saving"), count("Turned off."), count("Mac is shutting down")), (0, 0, 1), "{e:?}");
        self.act("start");
        assert!(self.events().iter().any(|e| e.contains("Restored")), "{:?}", self.events());
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.m.call("vm.action", json!({"id": self.id, "action": "turn_off"}));
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.root).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn a_mac_that_says_twice_that_it_stops() {
    let h = Home::new("twice");
    h.the_mac_stops();
    h.all_is_well();
}

#[test]
fn a_mac_that_stops_while_someone_saves() {
    let h = Home::new("save");
    std::thread::scope(|s| {
        s.spawn(|| h.act("save"));
        h.until("saving");
        h.the_mac_stops();
    });
    h.all_is_well();
}

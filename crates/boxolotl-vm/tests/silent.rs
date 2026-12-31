//! Guests without an agent, which is how most of them start out.

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// One test, because the environment belongs to the whole process.
#[test]
fn a_silent_guest_never_blocks_a_step() {
    // SAFETY: nothing else in this process uses the environment.
    unsafe {
        std::env::set_var("BOXOLOTL_PREVIEW", "1");
        std::env::set_var("BOXOLOTL_PREVIEW_SILENT", "1");
    }
    let root = std::env::temp_dir().join(format!("bx{}silent", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
    let id = m.call("vm.create", json!({"name": "Quiet", "guest": "linux", "disk": {"new": {"size_gib": 1}}})).unwrap()["id"].clone();
    let act = |a: &str| m.call("vm.action", json!({"id": id, "action": a, "force": true}));
    let status = || -> Value { m.call("vm.get", json!({"id": id})).unwrap()["summary"].clone() };

    // After a pause the clock is late, which only an agent can change.
    let mut wrong = Vec::new();
    act("start").unwrap();
    let end = Instant::now() + Duration::from_secs(7);
    while Instant::now() < end {
        for a in ["pause", "resume"] {
            let begin = Instant::now();
            if let Err(e) = act(a) {
                wrong.push(format!("{a}: {}", e.message));
            } else if begin.elapsed() > Duration::from_secs(1) {
                wrong.push(format!("{a} took {:?}", begin.elapsed()));
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // A save can take long, so it has to show that it is going on.
    let (saved, seen) = std::thread::scope(|s| {
        let save = s.spawn(|| act("save").map(drop));
        let mut seen = Value::Null;
        while !save.is_finished() {
            let v = status();
            if v["state"] == "saving" {
                seen = v["status"].clone();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        (save.join().unwrap(), seen)
    });
    let state = status()["state"].clone();

    // The guest goes down by itself while it is being asked to.
    // SAFETY: as above.
    unsafe { std::env::set_var("BOXOLOTL_PREVIEW_END", "stop") };
    act("start").unwrap();
    let down = act("shut_down").map(drop);
    let after = status()["state"].clone();
    let events = m.call("events.list", Value::Null).unwrap().to_string();
    let _ = act("turn_off");
    let _ = std::fs::remove_dir_all(&root);
    assert!(wrong.is_empty(), "{} failed, first {}", wrong.len(), wrong[0]);
    saved.unwrap();
    assert_eq!(state, "saved");
    down.unwrap();
    assert_eq!(after, "off");
    assert!(!events.contains("connection") && !events.contains("requested"), "{events}");
    assert!(seen["saving_ms"].is_u64() && seen["saved_bytes"].is_u64(), "{seen}");
}

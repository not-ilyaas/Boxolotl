//! Machines that need a switch while it is ending, slow or broken.
#![cfg(unix)]

use boxolotl_core::Result;
use boxolotl_core::ipc::spawn_detached;
use boxolotl_core::model::{PortPolicy, Switch, SwitchKind};
use boxolotl_core::net::daemon::{Port, plug};
use boxolotl_core::store::Paths;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

const REAL: &str = env!("CARGO_BIN_EXE_boxolotl-vm");

struct Net {
    paths: Paths,
    switch: Switch,
}
impl Drop for Net {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.paths.root());
    }
}
impl Net {
    fn new() -> Self {
        let id = Uuid::new_v4();
        let switch = Switch { id, name: "Test".into(), notes: String::new(), kind: SwitchKind::Private, interface: None };
        let paths = Paths::at(std::env::temp_dir().join(format!("bs-{}", &id.simple().to_string()[..8])));
        paths.ensure().unwrap();
        std::fs::write(paths.switches_file(), serde_json::json!([switch]).to_string()).unwrap();
        Self { paths, switch }
    }
    fn plug(&self, worker: &Path) -> Result<Port> {
        plug(&self.paths, worker, &self.switch, Uuid::new_v4(), "02:00:00:00:00:01", &PortPolicy::default())
    }
    /// Stands in for the real program.
    fn script(&self, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.paths.root().join("worker");
        // A new file, as the old one may still run.
        let _ = std::fs::remove_file(&p);
        std::fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
}

/// A switch that nobody used for a while closes its sockets first, and is gone
/// a moment later. Until then, no other process can be this switch.
#[test]
fn a_switch_that_is_just_ending_comes_back() {
    let n = Net::new();
    let id = &n.switch.id.simple().to_string()[..12];
    let old = File::create(n.paths.run_dir().join(format!("s-{id}.lock"))).unwrap();
    old.try_lock().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        drop(old);
    });
    n.plug(Path::new(REAL)).unwrap();
}

/// macOS looks at a program before it runs for the first time.
#[test]
fn a_switch_may_take_a_while_to_start() {
    let n = Net::new();
    let slow = n.script(&format!("sleep 7; exec '{REAL}' \"$@\""));
    n.plug(&slow).unwrap();
}

/// Linux refuses to run a file that is still open for writing. A process that
/// another thread starts at that moment keeps it open a little longer.
#[test]
fn a_program_that_is_still_being_written_runs_a_moment_later() {
    let n = Net::new();
    let program = n.script("exit 0");
    let open = File::options().append(true).open(&program).unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(open);
    });
    spawn_detached(&program, &program, &["x"], &n.paths, None).unwrap();
}

#[test]
fn a_switch_that_cannot_start_says_why() {
    let n = Net::new();
    let begin = Instant::now();
    let e = n.plug(&n.script("echo 'Library not loaded: libtest' >&2; exit 1")).err().unwrap();
    assert!(e.message.contains("Library not loaded: libtest"), "{}", e.message);
    assert!(begin.elapsed() < Duration::from_secs(5), "{:?}", begin.elapsed());
}

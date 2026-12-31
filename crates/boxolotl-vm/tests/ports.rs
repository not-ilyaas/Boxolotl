//! Ports of this Mac that lead to a machine, through a real worker process.
#![cfg(unix)]

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Home {
    m: Manager,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        // SAFETY: the only test in this process has not started a thread yet.
        unsafe {
            std::env::set_var("BOXOLOTL_PREVIEW", "1");
            std::env::set_var("BOXOLOTL_PREVIEW_ADDRESS", "127.0.0.1");
        }
        let root = std::env::temp_dir().join(format!("bp{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
        Self { m, root }
    }
    fn ask(&self, method: &str, p: Value) -> Value {
        self.m.call(method, p).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }
    fn create(&self, name: &str) -> Value {
        let nat = self.ask("switches.list", Value::Null)[0]["id"].clone();
        self.ask("vm.create", json!({"name": name, "guest": "linux", "switch": nat, "disk": {"new": {"size_gib": 1}}}))["id"].clone()
    }
    fn act(&self, id: &Value, action: &str) {
        self.ask("vm.action", json!({"id": id, "action": action, "force": true}));
    }
    fn get(&self, id: &Value) -> Value {
        self.ask("vm.get", json!({"id": id}))
    }
    fn lead(&self, id: &Value, rules: Value) -> boxolotl_core::Result<Value> {
        let mut c = self.get(id)["config"].take();
        c["nics"][0]["forwards"] = rules;
        self.m.call("vm.update", c)
    }
    fn problem(&self, id: &Value, i: usize) -> Value {
        self.get(id)["summary"]["status"]["ports"][i]["problem"].clone()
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

/// Below those that the system gives to other tests at the same time.
fn free() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let n = std::process::id().wrapping_mul(40) + NEXT.fetch_add(1, Ordering::Relaxed);
        let port = 10_000 + (n % 20_000) as u16;
        if TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return port;
        }
    }
}

/// What the program in the machine says, if someone gets through to it.
fn visit(port: u16) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(b"?").ok()?;
    let mut all = String::new();
    s.read_to_string(&mut all).ok()?;
    (!all.is_empty()).then_some(all)
}

fn until(what: &str, limit: u64, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(limit);
    while !f() {
        assert!(Instant::now() < end, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn ports_of_this_mac_lead_to_the_machine() {
    let h = Home::new();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let inside = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in server.incoming().flatten() {
            let _ = s.read(&mut [0; 1]).and_then(|_| s.write_all(b"welcome"));
        }
    });
    let (web, other, wanted) = (free(), free(), TcpListener::bind(("0.0.0.0", free())).unwrap());
    let taken = wanted.local_addr().unwrap().port();
    let to = |mac_port: u16| json!({"mac_port": mac_port, "port": inside, "local_only": true});

    let id = h.create("Web");
    h.lead(&id, json!([to(web)])).unwrap();
    assert_eq!(visit(web), None, "the machine is off");
    h.act(&id, "start");
    assert_eq!(visit(web).as_deref(), Some("welcome"));
    let ports = h.get(&id)["summary"]["status"]["ports"].clone();
    assert_eq!((&ports[0]["mac_port"], &ports[0]["port"], &ports[0]["problem"]), (&json!(web), &json!(inside), &Value::Null));

    // Another port, while the machine runs. The old one is free again.
    h.lead(&id, json!([to(other), to(taken)])).unwrap();
    assert_eq!(visit(other).as_deref(), Some("welcome"));
    drop(TcpListener::bind(("0.0.0.0", web)).unwrap());
    let in_use = format!("Another program or machine already uses port {taken} of this Mac.");
    assert_eq!(h.problem(&id, 1), in_use);
    let told = h.ask("events.list", Value::Null);
    assert_eq!(told.as_array().unwrap().iter().filter(|e| e["message"] == in_use.as_str()).count(), 1);

    // Two machines cannot have the same one, and a copy gets none.
    let second = h.create("Second");
    let e = h.lead(&second, json!([to(other)])).unwrap_err();
    assert!(e.message.contains(&format!("Port {other} of this Mac already leads to Web")), "{}", e.message);
    let twin = h.create("Off");
    h.lead(&twin, json!([to(web)])).unwrap();
    h.ask("vm.clone", json!({"id": twin, "name": "Twin"}));
    let copy = || h.m.machines().unwrap().into_iter().find(|v| v.name == "Twin").map(|v| json!(v.id));
    until("the copy", 20, || copy().is_some());
    assert_eq!(h.get(&copy().unwrap())["config"]["nics"][0]["forwards"], json!([]));

    // The other program ends. Nobody has to do anything.
    drop(wanted);
    until("the port", 25, || visit(taken).is_some());
    assert_eq!(h.problem(&id, 1), Value::Null);

    // Saved and started again: the ports come back with the machine.
    h.act(&id, "save");
    until("the end", 10, || visit(other).is_none() && !h.m.machines().unwrap()[0].state.is_live());
    h.act(&id, "start");
    assert_eq!(visit(other).as_deref(), Some("welcome"));
    h.act(&id, "turn_off");
    until("the ports to close", 5, || visit(other).is_none());
}

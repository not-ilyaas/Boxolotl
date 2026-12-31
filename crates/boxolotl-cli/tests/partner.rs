//! Replicates and moves machines between two homes on one computer. A script
//! takes the place of `ssh`, everything else is real.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{FileExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Pair {
    root: PathBuf,
}

impl Pair {
    fn new(name: &str) -> Self {
        // Unix sockets need a short path.
        let root = std::env::temp_dir().join(format!("bp{}{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["bin", "a", "b"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let program = Path::new(env!("CARGO_BIN_EXE_boxolotl"));
        let worker = program.with_file_name("boxolotl-vm");
        assert!(worker.is_file(), "build the whole workspace first: {} is missing", worker.display());
        symlink(program, root.join("bin/boxolotl")).unwrap();
        let script = |name: &str, text: String| {
            let p = root.join("bin").join(name);
            fs::write(&p, text).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let r = root.display();
        script(
            "ssh",
            format!(
                "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\n[ -d \"{r}/$2\" ] || {{ echo \"no route to $2\" >&2; exit 255; }}\nexport BOXOLOTL_HOME=\"{r}/$2\" HOME=\"{r}/$2\"\nexec sh -c \"$3\"\n"
            ),
        );
        // Machines do not start on a Mac with a file called "broken".
        script(
            "worker",
            format!(
                "#!/bin/sh\n[ \"$1\" = run ] && [ -e \"$BOXOLOTL_HOME/broken\" ] && exit 1\nexec \"{}\" \"$@\"\n",
                worker.display()
            ),
        );
        Self { root }
    }

    fn try_ask(&self, mac: &str, method: &str, params: Value) -> Result<Value, Value> {
        let home = self.root.join(mac);
        let path = format!("{}:{}", self.root.join("bin").display(), std::env::var("PATH").unwrap());
        let mut c = Command::new(self.root.join("bin/boxolotl"))
            .arg("rpc")
            .env("PATH", path)
            .env("HOME", &home)
            .env("BOXOLOTL_HOME", &home)
            .env("BOXOLOTL_PREVIEW", "1")
            .env("BOXOLOTL_WORKER", self.root.join("bin/worker"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        write!(c.stdin.take().unwrap(), "{}", json!({"method": method, "params": params})).unwrap();
        let out = c.wait_with_output().unwrap();
        let mut v: Value = serde_json::from_slice(&out.stdout).expect("an answer");
        if v.get("ok").is_some() { Ok(v["ok"].take()) } else { Err(v["error"].take()) }
    }
    fn ask(&self, mac: &str, method: &str, params: Value) -> Value {
        self.try_ask(mac, method, params).unwrap_or_else(|e| panic!("{mac} {method}: {e}"))
    }
    fn fails(&self, mac: &str, method: &str, params: Value) -> String {
        self.try_ask(mac, method, params).expect_err(method)["code"].as_str().unwrap().into()
    }
    fn act(&self, mac: &str, id: &Value, action: &str) {
        // Forced, so that the tests also pass on a computer with little memory.
        self.ask(mac, "vm.action", json!({"id": id, "action": action, "force": true}));
    }
    fn get(&self, mac: &str, id: &Value) -> Value {
        self.ask(mac, "vm.get", json!({"id": id}))
    }
    fn state(&self, mac: &str, id: &Value) -> Value {
        self.get(mac, id)["summary"]["state"].clone()
    }
    fn disk(&self, mac: &str, id: &Value) -> PathBuf {
        let v = self.get(mac, id);
        Path::new(v["folder"].as_str().unwrap()).join(v["config"]["drives"][0]["path"].as_str().unwrap())
    }
    /// The guest's data: six bytes at the start and six far behind.
    fn write(&self, mac: &str, id: &Value, s: &str) {
        let f = fs::OpenOptions::new().write(true).open(self.disk(mac, id)).unwrap();
        f.write_all_at(s.as_bytes(), 0).unwrap();
        f.write_all_at(s.as_bytes(), 700 << 20).unwrap();
    }
    fn read(&self, mac: &str, id: &Value) -> String {
        let f = fs::File::open(self.disk(mac, id)).unwrap();
        let (mut a, mut b) = ([0; 6], [0; 6]);
        f.read_exact_at(&mut a, 0).unwrap();
        f.read_exact_at(&mut b, 700 << 20).unwrap();
        assert_eq!(a, b);
        String::from_utf8_lossy(&a).into_owned()
    }
    fn until(&self, what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < end, "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    fn create(&self, mac: &str, more: Value) -> Value {
        let mut p = json!({"name": "Shop", "guest": "linux", "disk": {"new": {"size_gib": 1}}});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = self.ask(mac, "vm.create", p)["id"].clone();
        self.write(mac, &id, "first ");
        id
    }
    fn switch(&self, mac: &str) -> Value {
        let s = json!({"id": "00000000-0000-0000-0000-000000000000", "name": "Lab", "kind": "private"});
        self.ask(mac, "switch.save", s)["id"].clone()
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        for mac in ["a", "b"] {
            let _ = fs::remove_file(self.root.join(mac).join("broken"));
            let all = self.try_ask(mac, "vms.list", Value::Null).unwrap_or_default();
            for v in all.as_array().into_iter().flatten().filter(|v| v["state"] != "off" && v["state"] != "saved") {
                let _ = self.try_ask(mac, "vm.action", json!({"id": v["id"], "action": "turn_off"}));
            }
        }
        for _ in 0..40 {
            if fs::remove_dir_all(&self.root).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn a_replica_keeps_up_and_takes_over() {
    let p = Pair::new("r");
    let (here, there) = (p.switch("a"), p.switch("b"));
    let id = p.create("a", json!({"switch": here}));
    let of = json!({"id": id});
    assert_eq!(p.fails("a", "replica.enable", json!({"id": id, "address": "nowhere"})), "unreachable");
    p.ask("a", "replica.enable", json!({"id": id, "address": "b", "points": 2, "interval_min": 5}));

    // The replica is complete, uses the switch of the same name, and rests.
    let r = p.get("b", &id);
    assert_eq!(p.read("b", &id), "first ");
    assert_eq!(r["config"]["nics"][0]["switch"], there);
    assert_eq!((&r["summary"]["replication"]["role"], &r["summary"]["replication"]["health"]), (&json!("replica"), &json!("good")));
    assert_eq!(p.fails("b", "vm.action", json!({"id": id, "action": "start"})), "replica");
    assert_eq!(p.fails("b", "vm.update", r["config"].clone()), "replica");

    // A running machine sends only what changed.
    p.act("a", &id, "start");
    p.write("a", &id, "second");
    let sent = p.ask("a", "replica.sync", of.clone())["job"]["result"]["sent_bytes"].as_u64().unwrap();
    assert_eq!(sent, 2 * 128 * 1024);
    assert_eq!((p.read("b", &id), p.state("a", &id)), ("second".into(), json!("running")));
    let old = p.get("b", &id)["summary"]["replication"]["recovery_points"].clone();
    assert_eq!(old.as_array().unwrap().len(), 1);

    // A test leaves the replica alone.
    let t = p.ask("b", "replica.failover", json!({"id": id, "test": true}))["job"]["result"]["id"].clone();
    assert_eq!(p.read("b", &t), "second");
    assert_eq!(p.get("b", &t)["config"]["nics"][0]["switch"], Value::Null);

    // Fail over to the older state, use it, and change our mind.
    p.ask("b", "replica.failover", json!({"id": id, "point": old[0]}));
    assert_eq!(p.read("b", &id), "first ");
    p.act("b", &id, "start");
    p.write("b", &id, "wrong ");
    assert_eq!(p.fails("a", "replica.sync", of.clone()), "failed_over");
    let now = p.get("a", &id)["summary"]["replication"].clone();
    assert_eq!((&now["health"], now["error"].is_string()), (&json!("warning"), true));
    assert_eq!(p.fails("b", "replica.cancel_failover", of.clone()), "wrong_state");
    p.act("b", &id, "turn_off");
    p.ask("b", "replica.cancel_failover", of.clone());
    assert_eq!(p.read("b", &id), "second");
    p.ask("a", "replica.sync", of.clone());
    assert_eq!(p.get("a", &id)["summary"]["replication"]["health"], "good");

    // The last changes go over by themselves when the machine stops.
    p.write("a", &id, "third ");
    p.act("a", &id, "turn_off");
    p.until("the last changes", || p.read("b", &id) == "third ");

    // Swap the roles without any loss, and send changes the other way.
    p.ask("a", "replica.hand_over", json!({"id": id, "start": true}));
    assert_eq!(p.state("b", &id), "running");
    assert_eq!(p.fails("a", "vm.action", json!({"id": id, "action": "start"})), "replica");
    p.write("b", &id, "fourth");
    p.ask("b", "replica.enable", json!({"id": id, "address": "a"}));
    assert_eq!(p.read("a", &id), "fourth");
    assert_eq!(p.get("a", &id)["config"]["nics"][0]["switch"], here);

    // A failover for good.
    p.ask("a", "replica.failover", of.clone());
    p.ask("a", "replica.complete", of.clone());
    assert_eq!(p.get("a", &id)["summary"]["replication"], Value::Null);
    p.act("a", &id, "start");
    assert_eq!(p.fails("b", "replica.sync", of), "exists");
}

#[test]
fn a_machine_moves_with_everything() {
    let p = Pair::new("m");
    let here = p.switch("a");
    let id = p.create("a", json!({"switch": here}));
    let to_b = json!({"id": id, "address": "b"});
    p.ask("a", "checkpoint.create", json!({"id": id, "name": "Before"}));
    p.act("a", &id, "start");
    p.write("a", &id, "second");

    // Too little memory over there is found out before anything is copied.
    let i = p.ask("b", "host.info", Value::Null);
    let all = i["memory_total_mib"].as_u64().unwrap() / 1024 * 1024;
    let large = p.create("a", json!({"name": "Large", "memory": {"startup_mib": all}}));
    p.act("a", &large, "start");
    assert_eq!(p.fails("a", "vm.send", json!({"id": large, "address": "b"})), "memory_short");
    p.act("a", &large, "turn_off");
    p.ask("a", "vm.delete", json!({"id": large}));

    // When it does not start there, it goes on here and is not there twice.
    fs::write(p.root.join("b/broken"), "").unwrap();
    p.try_ask("a", "vm.send", to_b.clone()).unwrap_err();
    assert_eq!(p.state("a", &id), "running");
    assert_eq!(p.ask("b", "vms.list", Value::Null), json!([]));
    fs::remove_file(p.root.join("b/broken")).unwrap();

    let notes = p.ask("a", "vm.send", to_b)["job"]["result"]["notes"].clone();
    assert!(notes.to_string().contains("no switch called"), "{notes}");
    assert_eq!(p.ask("a", "vms.list", Value::Null), json!([]));
    assert_eq!((p.state("b", &id), p.read("b", &id)), (json!("running"), "second".into()));

    // The checkpoint came along and still works.
    p.act("b", &id, "turn_off");
    let k = p.get("b", &id)["checkpoints"][0].clone();
    assert_eq!(k["name"], "Before");
    p.ask("b", "checkpoint.apply", json!({"id": id, "checkpoint": k["id"]}));
    assert_eq!(p.read("b", &id), "first ");

    // Back again while it is off.
    p.ask("b", "vm.send", json!({"id": id, "address": "a"}));
    assert_eq!((p.state("a", &id), p.read("a", &id)), (json!("off"), "first ".into()));
}

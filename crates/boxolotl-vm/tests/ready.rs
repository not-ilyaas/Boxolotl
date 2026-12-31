//! Ready-made systems, with the preview's stand-in for the download.

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ1Wm0Xc3vYkq2mZr4bq0Vb1p7mXf0T3x1yQd9d2Jq5T me@mac";

#[test]
fn a_ready_made_machine_has_a_disc_for_its_first_start() {
    // SAFETY: the only test in this process.
    unsafe { std::env::set_var("BOXOLOTL_PREVIEW", "1") };
    let root = std::env::temp_dir().join(format!("bx{}rdy", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
    let ask = |method: &str, p: Value| m.call(method, p).unwrap_or_else(|e| panic!("{method}: {e:?}"));
    let finish = |started: Value| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let j = ask("jobs.list", Value::Null).as_array().unwrap().iter().find(|j| j["id"] == started["job"]["id"]).unwrap().clone();
            if j["state"] != "running" {
                assert_eq!(j["state"], "done", "{j}");
                return j["result"]["id"].clone();
            }
            assert!(Instant::now() < end, "waited too long");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let switch = ask("switches.list", Value::Null)[0]["id"].clone();
    let new = |change: Value, ready: Value| {
        let mut r = json!({"system": "ubuntu", "size_gib": 20, "user": "anna", "password": "Open sesame", "ssh_key": KEY});
        r.as_object_mut().unwrap().extend(ready.as_object().unwrap().clone());
        let mut p = json!({"name": "Web", "guest": "linux", "switch": switch, "disk": {"ready": r}});
        p.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        m.call("vm.create", p)
    };

    let id = finish(new(json!({}), json!({})).unwrap());
    let v = ask("vm.get", json!({"id": id}));
    let drives = v["config"]["drives"].as_array().unwrap();
    let short: Vec<_> = drives.iter().map(|d| (d["kind"].as_str().unwrap(), d["bus"].as_str().unwrap(), Path::new(d["path"].as_str().unwrap()), d["read_only"] == true)).collect();
    // As paths, since Windows writes them with "\\".
    assert_eq!(short, [("hard", "virtio", Path::new("Disks/Web.img"), false), ("hard", "virtio", Path::new("Disks/First start.iso"), true)]);
    let folder = std::path::PathBuf::from(v["folder"].as_str().unwrap());
    let disc = folder.join("Disks/First start.iso");
    let text = String::from_utf8_lossy(&std::fs::read(&disc).unwrap()).into_owned();
    assert!(text.contains("#cloud-config") && text.contains(KEY) && text.contains("\"anna\""));
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&disc).unwrap().permissions()) & 0o777, 0o600);
    // The password is nowhere: not in the folder, the events or the tasks.
    let files = [disc.clone(), folder.join("machine.json"), root.join("events.jsonl")];
    for f in files {
        let all = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(!all.contains("sesame"), "{}", f.display());
    }
    assert!(!ask("jobs.list", Value::Null).to_string().contains("sesame"));
    assert!(ask("events.list", json!({"limit": 5})).to_string().contains("Created from Ubuntu"));
    assert!(ask("events.list", json!({"limit": 5})).to_string().contains("Sign in as "));

    // It starts, and a copy gets an identity of its own.
    ask("vm.action", json!({"id": id, "action": "start", "force": true}));
    ask("vm.action", json!({"id": id, "action": "turn_off", "force": true}));
    let copy = finish(ask("vm.clone", json!({"id": id, "name": "Web 2"})));
    let c = ask("vm.get", json!({"id": copy}));
    let read = |v: &Value| {
        let disc = Path::new(v["folder"].as_str().unwrap()).join("Disks/First start.iso");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&disc).unwrap().permissions()) & 0o777, 0o600);
        String::from_utf8_lossy(&std::fs::read(disc).unwrap()).into_owned()
    };
    let hash = |disc: &str| disc[disc.find("$6$").unwrap()..].split('"').next().unwrap().to_owned();
    let is = |disc: &str, id: &Value, name: &str| disc.contains(&format!("{{\"instance-id\":{id},\"local-hostname\":\"{name}\"}}"));
    assert!(is(&read(&v), &id, "web") && !is(&read(&c), &id, "web"));
    assert!(is(&read(&c), &copy, "web-2") && hash(&read(&c)) == hash(&text));
    // So does a machine from a template, where "no network" means no waiting for one.
    let j = ask("template.save", json!({"id": id, "name": "Ubuntu"}));
    finish(j);
    let t = ask("templates.list", Value::Null)[0].clone();
    assert_eq!((&t["name"], &t["notes"], &t["switch"]), (&json!("Ubuntu"), &json!("Sign in as anna."), &switch));
    let made = finish(ask("template.use", json!({"template": t["id"], "name": "Third", "switch": null})));
    let c = ask("vm.get", json!({"id": made}));
    assert!(is(&read(&c), &made, "third") && !read(&c).contains("qemu-guest-agent\"") && read(&c).contains(KEY));
    ask("vm.delete", json!({"id": made}));

    for (change, ready, says) in [
        (json!({"guest": "windows"}), json!({}), "is Linux"),
        (json!({"bios": true}), json!({}), "is Linux"),
        (json!({"media": "/a.iso"}), json!({}), "is Linux"),
        (json!({}), json!({"size_gib": 9}), "10 GB or more"),
        (json!({}), json!({"desktop": true}), "25 GB or more"),
        (json!({"switch": null}), json!({"desktop": true, "size_gib": 25}), "Connect it to a switch"),
        (json!({}), json!({"user": "Anna"}), "small letters"),
        (json!({}), json!({"user": "sudo"}), "uses the name"),
        (json!({}), json!({"password": ""}), "Choose a password"),
        (json!({}), json!({"ssh_key": "-----BEGIN OPENSSH PRIVATE KEY-----"}), "private key"),
        (json!({}), json!({"system": "windows"}), "unknown variant"),
    ] {
        let e = new(change.clone(), ready.clone()).unwrap_err();
        assert!(e.message.contains(says), "{change} {ready}: {}", e.message);
        assert!(!e.message.contains("sesame"));
    }
    assert_eq!(m.machines().unwrap().len(), 2, "a refused machine leaves nothing behind");
    let _ = std::fs::remove_dir_all(&root);
}

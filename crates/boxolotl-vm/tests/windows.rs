//! A new Windows machine gets what Windows Setup needs.

use boxolotl_core::manager::Manager;
use boxolotl_core::store::Paths;
use serde_json::{Value, json};

#[test]
fn a_windows_machine_is_ready_for_setup() {
    let root = std::env::temp_dir().join(format!("bx{}win", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let m = Manager::new(Paths::at(root.clone()), env!("CARGO_BIN_EXE_boxolotl-vm").into()).unwrap();
    let (installer, drivers) = (root.join("windows.iso"), root.join("virtio-win.iso"));
    for f in [&installer, &drivers] {
        std::fs::write(f, vec![0; 40 * 2048]).unwrap();
    }
    let new = |change: Value| {
        let mut p = json!({
            "name": "W", "guest": "windows", "arch": "arm64", "disk": {"new": {"size_gib": 64}},
            "media": installer, "drivers": drivers, "skip_windows_check": true,
        });
        p.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        m.call("vm.create", p)
    };

    let id = new(json!({})).unwrap()["id"].clone();
    let c = m.call("vm.get", json!({"id": id})).unwrap()["config"].clone();
    let discs: Vec<_> = c["drives"].as_array().unwrap().iter().skip(1).map(|d| (&d["kind"], &d["path"])).collect();
    assert_eq!(discs, [(&json!("dvd"), &json!(installer)), (&json!("dvd"), &json!(drivers))]);
    assert_eq!(c["security"], json!({"secure_boot": false, "tpm": false, "skip_windows_check": true}));
    assert_eq!(c["engine"], "qemu");

    // Only on request, and only where it means something.
    let id = new(json!({"skip_windows_check": false, "drivers": null})).unwrap()["id"].clone();
    let c = m.call("vm.get", json!({"id": id})).unwrap()["config"].clone();
    assert_eq!((c["security"]["skip_windows_check"].clone(), c["drives"].as_array().unwrap().len()), (json!(false), 2));
    for (change, says) in [
        (json!({"guest": "linux", "drivers": null}), "Only Windows"),
        (json!({"guest": "linux", "skip_windows_check": false}), "Only Windows"),
        (json!({"bios": true, "arch": null}), "Only Windows"),
        (json!({"drivers": root.join("nothing.iso")}), "does not exist"),
    ] {
        let e = new(change.clone()).unwrap_err();
        assert!(e.message.contains(says), "{change}: {}", e.message);
    }
    assert_eq!(m.machines().unwrap().len(), 2, "a refused machine leaves nothing behind");
    let _ = std::fs::remove_dir_all(&root);
}

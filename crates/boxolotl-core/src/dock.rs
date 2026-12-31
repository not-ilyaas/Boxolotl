//! A machine's name in the Dock.
//!
//! macOS takes the name and icon of a program from the app it is in, and does
//! not let it change them. The process of a machine is in Boxolotl.app, so all
//! machines would be called Boxolotl. Each one therefore gets a small app that
//! only has its name, the icon and the same program. On APFS the copies take no
//! space. Nothing in here is worth keeping: it is made again when it is gone.

use crate::Result;
use crate::store::{Paths, safe_name};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use uuid::Uuid;

const ICON: &str = "Boxolotl.icns";

fn place(paths: &Paths, id: Uuid) -> PathBuf {
    paths.root().join("Dock").join(id.to_string())
}

fn plist(id: Uuid, name: &str, program: &str, made_from: &str) -> String {
    let safe = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    // Apple allows 15 characters for the short name.
    let short: String =
        if name.chars().count() > 15 { name.chars().take(14).chain(['…']).collect() } else { name.into() };
    let (name, short) = (safe(name), safe(&short));
    let version = env!("CARGO_PKG_VERSION");
    let facts = [
        ("CFBundleName", short.as_str()),
        ("CFBundleDisplayName", &name),
        ("CFBundleIdentifier", &format!("app.boxolotl.vm.{id}")),
        ("CFBundleExecutable", program),
        ("CFBundleIconFile", ICON),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleShortVersionString", version),
        ("CFBundleVersion", version),
        // What macOS shows when it asks. The same as in assemble.sh.
        (
            "NSLocalNetworkUsageDescription",
            "Machines are in a network of their own on this Mac. Boxolotl needs this so that forwarded ports can lead to \
             them, and to reach other Macs.",
        ),
        (
            "NSRemovableVolumesUsageDescription",
            "You are connecting a USB drive to this machine, which then reads and writes it by itself.",
        ),
        // Tells whether Boxolotl was updated since.
        ("BoxolotlMadeFrom", made_from),
    ]
    .map(|(k, v)| format!("\t<key>{k}</key><string>{v}</string>\n"))
    .concat();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n{facts}\t<key>NSHighResolutionCapable</key><true/>\n</dict>\n</plist>\n"
    )
}

/// The program that runs this machine under its own name. `None` when Boxolotl
/// itself is not in an app.
pub fn program(paths: &Paths, worker: &Path, id: Uuid, name: &str) -> Result<Option<PathBuf>> {
    let (Some(folder), Some(file)) = (worker.parent(), worker.file_name()) else { return Ok(None) };
    if !folder.ends_with("Contents/MacOS") {
        return Ok(None);
    }
    let m = fs::metadata(worker)?;
    let age = m.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let wanted = plist(id, name.trim(), &file.to_string_lossy(), &format!("{} {age}", m.len()));
    let all = place(paths, id);
    let contents = all.join(format!("{}.app", safe_name(name))).join("Contents");
    let program = contents.join("MacOS").join(file);
    // It is written last, so the rest is there too.
    let list = contents.join("Info.plist");
    if fs::read_to_string(&list).is_ok_and(|l| l == wanted) && program.is_file() {
        return Ok(Some(program));
    }
    forget(paths, id);
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir_all(contents.join("Resources"))?;
    fs::copy(worker, &program)?;
    // Without it the name is still right.
    let _ = fs::copy(folder.with_file_name("Resources").join(ICON), contents.join("Resources").join(ICON));
    fs::write(list, wanted)?;
    Ok(Some(program))
}

pub fn forget(paths: &Paths, id: Uuid) {
    let _ = fs::remove_dir_all(place(paths, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_machine_has_its_name() {
        let root = std::env::temp_dir().join(format!("boxolotl-dock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::at(root.join("home"));
        let app = root.join("Boxolotl.app/Contents");
        let worker = app.join("MacOS/boxolotl-vm");
        fs::create_dir_all(app.join("MacOS")).unwrap();
        fs::create_dir_all(app.join("Resources")).unwrap();
        fs::write(&worker, "one").unwrap();
        fs::write(app.join("Resources").join(ICON), "icon").unwrap();
        let id = Uuid::new_v4();
        let make = |name: &str| program(&paths, &worker, id, name).unwrap().unwrap();

        let a = make("R&D: <web>");
        assert!(a.ends_with("R&D- -web-.app/Contents/MacOS/boxolotl-vm"), "{}", a.display());
        let list = a.parent().unwrap().with_file_name("Info.plist");
        let text = fs::read_to_string(&list).unwrap();
        assert!(text.contains("<key>CFBundleName</key><string>R&amp;D: &lt;web&gt;</string>"), "{text}");
        assert!(text.contains(&format!("<string>app.boxolotl.vm.{id}</string>")));
        assert_eq!(fs::read(a.parent().unwrap().with_file_name("Resources").join(ICON)).unwrap(), b"icon");

        // It stays until something changes.
        fs::write(&a, "mine").unwrap();
        make("R&D: <web>");
        assert_eq!(fs::read(&a).unwrap(), b"mine");
        fs::write(&worker, "newer").unwrap();
        make("R&D: <web>");
        assert_eq!(fs::read(&a).unwrap(), b"newer");
        let b = make("Windows Server 2025");
        let text = fs::read_to_string(b.parent().unwrap().with_file_name("Info.plist")).unwrap();
        assert!(text.contains("<key>CFBundleName</key><string>Windows Server…</string>"), "{text}");
        assert!(text.contains("<key>CFBundleDisplayName</key><string>Windows Server 2025</string>"));
        assert!(b.is_file() && !a.exists());

        forget(&paths, id);
        assert!(!b.exists() && worker.exists());
        // Not in an app, as when Boxolotl is developed.
        let bare = root.join("boxolotl-vm");
        fs::write(&bare, "one").unwrap();
        assert_eq!(program(&paths, &bare, id, "x").unwrap(), None);
        fs::remove_dir_all(&root).unwrap();
    }
}

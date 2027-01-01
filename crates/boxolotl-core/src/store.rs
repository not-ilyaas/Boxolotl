//! Where everything is kept on disk.

use crate::model::{DEFAULT_SWITCH, HostSettings, Switch, SwitchKind, VmConfig};
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// The folders Boxolotl uses. `BOXOLOTL_HOME` moves all of them, for testing.
#[derive(Debug, Clone)]
pub struct Paths {
    root: PathBuf,
    run: PathBuf,
}

impl Paths {
    pub fn standard() -> Result<Self> {
        if let Some(h) = std::env::var_os("BOXOLOTL_HOME") {
            return Ok(Self::at(PathBuf::from(h)));
        }
        let home = std::env::home_dir()
            .ok_or_else(|| Error::new("no_home", "Could not find your home folder."))?;
        let root = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Boxolotl")
        } else {
            home.join(".boxolotl")
        };
        // Unix socket paths may be 104 bytes at most, so these stay short.
        Ok(Self { root, run: home.join(".boxolotl/run") })
    }

    pub fn at(root: PathBuf) -> Self {
        let run = root.join("run");
        Self { root, run }
    }

    pub fn ensure(&self) -> Result<()> {
        for d in [&self.root, &self.run] {
            fs::create_dir_all(d).map_err(|e| Error::io(format!("Could not create {}", d.display()), e))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(d, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn run_dir(&self) -> &Path {
        &self.run
    }
    /// Large files that are kept for the next time.
    pub fn downloads(&self) -> PathBuf {
        self.root.join("Downloads")
    }
    pub fn events(&self) -> PathBuf {
        self.root.join("events.jsonl")
    }
    pub fn updates_file(&self) -> PathBuf {
        self.root.join("updates.json")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.root.join("settings.json")
    }
    pub fn switches_file(&self) -> PathBuf {
        self.root.join("switches.json")
    }
    pub fn registry_file(&self) -> PathBuf {
        self.root.join("machines.json")
    }
    pub fn templates_file(&self) -> PathBuf {
        self.root.join("templates.json")
    }
    pub fn hosts_file(&self) -> PathBuf {
        self.root.join("hosts.json")
    }
    pub fn vm_socket(&self, id: Uuid) -> PathBuf {
        self.run.join(format!("v-{}.sock", &id.simple().to_string()[..12]))
    }
    /// The serial port of a machine. The path in its settings leads here.
    pub fn serial_socket(&self, id: Uuid) -> PathBuf {
        self.run.join(format!("s-{}.sock", &id.simple().to_string()[..12]))
    }

    pub fn settings(&self) -> Result<HostSettings> {
        Ok(read_json(&self.settings_file())?.unwrap_or_default())
    }
    pub fn default_vm_folder(&self) -> Result<PathBuf> {
        Ok(self.settings()?.vm_folder.unwrap_or_else(|| self.root.join("Virtual Machines")))
    }
    pub fn default_disk_folder(&self) -> Result<PathBuf> {
        Ok(self.settings()?.disk_folder.unwrap_or_else(|| self.root.join("Virtual Disks")))
    }

    pub fn switches(&self) -> Result<Vec<Switch>> {
        Ok(read_json(&self.switches_file())?.unwrap_or_else(|| {
            vec![Switch {
                id: DEFAULT_SWITCH,
                name: "Default Switch".into(),
                notes: "Shares this Mac's internet connection with VMs.".into(),
                kind: SwitchKind::Nat,
                interface: None,
            }]
        }))
    }

    pub fn registry(&self) -> Result<Registry> {
        Ok(read_json(&self.registry_file())?.unwrap_or_default())
    }

    /// The templates, in the same form as the machines.
    pub fn templates(&self) -> Result<Registry> {
        Ok(read_json(&self.templates_file())?.unwrap_or_default())
    }

    /// Serialises changes made by the app and the command-line tool.
    pub fn lock(&self) -> Result<StoreLock> {
        self.ensure()?;
        let f = File::create(self.root.join("store.lock"))?;
        f.lock()?;
        Ok(StoreLock(f))
    }
}

pub struct StoreLock(#[allow(dead_code)] File);

/// The folders of all registered VMs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registry {
    pub machines: Vec<RegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub id: Uuid,
    pub folder: PathBuf,
}

impl Registry {
    pub fn folder(&self, id: Uuid) -> Result<PathBuf> {
        self.machines
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.folder.clone())
            .ok_or_else(|| Error::not_found("That virtual machine does not exist."))
    }
}

/// `None` when the file does not exist. A damaged file is an error, never a
/// silent reset.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| Error::new("bad_data", format!("{} is damaged: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(format!("Could not read {}", path.display()), e)),
    }
}

/// Writes to a temporary file first, so a crash never leaves half a file.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let r = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(value)?)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok::<_, Error>(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r.map_err(|e| Error::new(&e.code, format!("Could not save {}: {}", path.display(), e.message)))
}

/// One VM's folder.
#[derive(Debug, Clone)]
pub struct VmDir(pub PathBuf);

impl VmDir {
    pub fn config_file(&self) -> PathBuf {
        self.0.join("machine.json")
    }
    pub fn disks(&self) -> PathBuf {
        self.0.join("Disks")
    }
    pub fn checkpoints(&self) -> PathBuf {
        self.0.join("Checkpoints")
    }
    pub fn saved_state(&self) -> PathBuf {
        self.0.join("saved-state")
    }
    /// Present while the VM runs; left behind when the Mac goes down with it.
    pub fn running_marker(&self) -> PathBuf {
        self.0.join("running")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.0.join("machine.lock")
    }
    pub fn firmware(&self) -> PathBuf {
        self.0.join("firmware")
    }
    pub fn log(&self) -> PathBuf {
        self.0.join("worker.log")
    }
    /// Why the machine stopped by itself the last time, until the next start.
    pub fn trouble(&self) -> PathBuf {
        self.0.join("trouble.txt")
    }

    pub fn load(&self) -> Result<VmConfig> {
        read_json(&self.config_file())?.ok_or_else(|| {
            Error::not_found(format!("{} holds no virtual machine.", self.0.display()))
        })
    }
    pub fn save(&self, c: &VmConfig) -> Result<()> {
        write_json(&self.config_file(), c)
    }

    /// Turns a path from the config into a real one. Relative paths may not
    /// leave the VM's folder, because configs can come from other people.
    pub fn resolve(&self, p: &Path) -> Result<PathBuf> {
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        if p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
            Ok(self.0.join(p))
        } else {
            Err(Error::invalid(format!("{} points outside the machine's folder.", p.display())))
        }
    }

    /// The opposite of [`resolve`](Self::resolve): keeps the folder movable.
    pub fn relative(&self, p: &Path) -> PathBuf {
        p.strip_prefix(&self.0).map_or_else(|_| p.to_path_buf(), Path::to_path_buf)
    }
}

/// A folder name made from a VM name that is safe on every file system.
pub fn safe_name(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '-' } else { c })
        .take(60)
        .collect();
    let s = s.trim_matches(['.', ' ']);
    if s.is_empty() { "Machine".into() } else { s.into() }
}

/// `dir/name`, `dir/name 2`, ... whichever is free.
pub fn unused(dir: &Path, name: &str, extension: Option<&str>) -> PathBuf {
    (1..)
        .map(|i| {
            let n = if i == 1 { name.to_owned() } else { format!("{name} {i}") };
            dir.join(extension.map_or(n.clone(), |e| format!("{n}.{e}")))
        })
        .find(|p| !p.exists())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_cannot_escape() {
        let d = VmDir(PathBuf::from("vm"));
        assert!(d.resolve(Path::new("Disks/a.img")).is_ok());
        assert!(d.resolve(Path::new("../other/a.img")).is_err());
        assert!(d.resolve(Path::new("Disks/../../a.img")).is_err());
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(safe_name("a/b:c"), "a-b-c");
        assert_eq!(safe_name(" .. "), "Machine");
        assert_eq!(safe_name("Größe 日本"), "Größe 日本");
    }
}

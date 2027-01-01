//! What every virtualization stack has to offer.

use crate::picture::{Picture, none};
use boxolotl_core::drives::UsbDrive;
use boxolotl_core::ipc::{Clipboard, DrivePort};
use boxolotl_core::model::{Forward, VmConfig};
#[cfg(unix)]
use boxolotl_core::{model::SerialPort, store::{Paths, VmDir}};
use boxolotl_core::{Error, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;
use std::sync::Arc;

/// Why a machine stopped without being told to.
pub enum Stopped {
    /// The guest shut itself down.
    ByGuest,
    #[cfg_attr(not(unix), allow(dead_code))]
    Failed(String),
}
pub type Notify = Arc<dyn Fn(Stopped) + Send + Sync>;

/// Prepares the socket of a serial port and says where to open it. macOS refuses
/// paths beyond 103 bytes, which a machine's folder easily has, so the path in
/// the settings is a link to a short one.
#[cfg(unix)]
pub fn serial_socket(paths: &Paths, dir: &VmDir, c: &VmConfig) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::{FileTypeExt, symlink};
    let Some(SerialPort::Socket { path }) = &c.serial else { return Ok(None) };
    let (link, socket) = (dir.resolve(path)?, paths.serial_socket(c.id));
    let failed = |e| Error::io(format!("Could not open the serial port at {}", link.display()), e);
    match std::fs::symlink_metadata(&link).map(|m| m.file_type()) {
        Ok(t) if t.is_socket() => std::fs::remove_file(&link).map_err(failed)?,
        // From the last start, perhaps on another Mac.
        Ok(t) if t.is_symlink() && std::fs::read_link(&link).is_ok_and(|to| to.extension().is_some_and(|e| e == "sock")) => {
            std::fs::remove_file(&link).map_err(failed)?;
        }
        Ok(_) => {
            return Err(Error::invalid(format!("There is something else at {}. Choose another path for the serial port.", link.display())));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(e)),
    }
    let _ = std::fs::remove_file(&socket);
    symlink(&socket, &link).map_err(failed)?;
    Ok(Some(socket))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    /// Percent of the machine's own processors.
    pub cpu: Option<f32>,
    pub memory_mib: Option<u64>,
}

/// How long to wait for the agent inside the guest. Most guests have none, and
/// someone may be waiting for the end of the question. An agent that did answer
/// can be slow for good reasons.
#[derive(Default)]
pub struct Patience {
    heard: bool,
}
impl Patience {
    pub fn limit(&self) -> Duration {
        Duration::from_secs(if self.heard { 10 } else { 2 })
    }
    pub fn note(&mut self, r: std::io::Result<usize>) -> std::io::Result<usize> {
        self.heard = matches!(r, Ok(1..));
        r
    }
}

/// A connection to the agent inside the guest. Reads must time out.
pub trait Link: Read + Write + Send {}
impl<T: Read + Write + Send> Link for T {}

/// Between two key presses. Keyboards on USB are asked about every 10 ms, and
/// what happens faster than that can get lost.
#[cfg_attr(not(unix), allow(dead_code))]
pub const KEY_PACE: Duration = Duration::from_millis(12);

/// All calls block until the step is finished. The supervisor never runs two
/// of them at once, except for `usage`, `connect` and `type_text`.
pub trait Engine: Send + Sync {
    /// Boots, or continues from memory saved by [`save`](Self::save).
    fn start(&self, saved: Option<&Path>) -> Result<()>;
    fn pause(&self) -> Result<()>;
    fn resume(&self) -> Result<()>;
    /// Presses the power button. The guest decides what to do.
    fn power_button(&self) -> Result<()>;
    fn turn_off(&self) -> Result<()>;
    fn reset(&self) -> Result<()>;
    /// Says why memory cannot be saved, if it cannot.
    fn can_save(&self) -> Result<()>;
    /// Writes the paused machine's memory and devices to a file.
    fn save(&self, to: &Path) -> Result<()>;
    /// Shows the machine's screen.
    fn connect(&self) -> Result<()>;
    /// Shows it in macOS's own program for screens of other computers.
    fn screen_sharing(&self) -> Result<()> {
        Err(Error::unsupported("Only the screens of QEMU machines can be opened in Screen Sharing."))
    }
    /// Presses the keys that write this.
    fn type_text(&self, text: &str) -> Result<()>;
    /// Asks the guest to live with this much memory.
    fn set_memory(&self, mib: u64) -> Result<()>;
    /// Takes over what can change while the machine runs.
    fn apply(&self, _old: &VmConfig, _new: &VmConfig) -> Result<()> {
        Ok(())
    }
    /// Opens a port of this Mac that leads to the adapter at this place, or
    /// closes it. `None`: this Mac can reach the machine at an address of its
    /// own, so someone else can do it.
    fn forward(&self, _place: usize, _rule: &Forward, _open: bool) -> Option<Result<()>> {
        None
    }
    /// Where this Mac can reach the adapter, as far as it knows without asking
    /// the guest. The likeliest address comes first.
    fn addresses(&self, _mac: &str) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    fn picture(&self) -> Result<Picture> {
        Err(none())
    }
    fn usage(&self) -> Usage;
    /// The clipboard that a macOS or Windows guest shares with this Mac.
    fn clipboard(&self) -> Option<Clipboard> {
        None
    }
    /// Makes sure that the guest has the disc with the helper for the shared
    /// clipboard.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn insert_clipboard_disc(&self) -> Result<()> {
        Err(Error::unsupported("Only macOS and Windows machines have a helper for the clipboard."))
    }
    /// Whether it can take USB drives now, or with these settings later.
    fn drive_port(&self, c: &VmConfig) -> DrivePort;
    /// Connects a drive of this Mac to the running machine.
    fn plug_drive(&self, d: &UsbDrive, file: File, read_only: bool) -> Result<()>;
    fn unplug_drive(&self, id: &str) -> Result<()>;
    /// Whether the machine still has it.
    fn has_drive(&self, _id: &str) -> bool {
        true
    }
    fn agent(&self) -> Option<Box<dyn Link>>;
    /// Installs macOS from a restore image. `latest` downloads one.
    fn install(&self, _image: &Path, _progress: &dyn Fn(f64)) -> Result<()> {
        Err(Error::unsupported("Only Apple's engine can install macOS."))
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn clipboard_is_off() -> Error {
    Error::state(
        "Shut the machine down, turn on \"Share the clipboard\" in its settings under Screen and sound, and start it again.",
    )
}

/// The disc with the helper for the shared clipboard of macOS guests. The
/// helper is in Boxolotl itself, not in the copy that runs a machine.
#[cfg(any(target_os = "macos", test))]
pub fn clipboard_disc() -> Result<Vec<u8>> {
    use boxolotl_clipboard::{HELPER, SCRIPTS};
    let helper = boxolotl_core::ipc::worker()?.with_file_name(HELPER);
    let helper = std::fs::read(&helper).map_err(|e| Error::io(format!("Could not read {}", helper.display()), e))?;
    let mut files: Vec<(&str, &[u8])> = SCRIPTS.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    files.push((HELPER, &helper));
    Ok(boxolotl_core::disk::iso::with_files("Boxolotl", &files))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As on a Mac, where a machine runs from its own app in the Dock.
    #[test]
    fn the_clipboard_disc_is_made_from_boxolotl_itself() {
        let root = std::env::temp_dir().join(format!("boxolotl-disc-{}", std::process::id()));
        let inside = root.join("Boxolotl.app/Contents/MacOS");
        std::fs::create_dir_all(&inside).unwrap();
        let helper = b"the real helper".repeat(1000);
        std::fs::write(inside.join(boxolotl_clipboard::HELPER), &helper).unwrap();
        let made = root.join("made.iso");
        // This program stands for the copy: the helper is not next to it.
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "engine::tests::makes_the_clipboard_disc"])
            .env("BOXOLOTL_WORKER", inside.join("boxolotl-vm"))
            .env("BOXOLOTL_DISC", &made)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let disc = std::fs::read(&made).unwrap();
        assert!(disc.windows(helper.len()).step_by(2048).any(|w| w == helper));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    #[ignore = "started by the test above"]
    fn makes_the_clipboard_disc() {
        let made = std::env::var_os("BOXOLOTL_DISC").expect("started by the test above");
        std::fs::write(made, clipboard_disc().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_serial_port_opens_however_long_the_path_is() {
        use std::os::unix::net::{UnixListener, UnixStream};
        let root = std::env::temp_dir().join(format!("bxs-{}", std::process::id()));
        let paths = Paths::at(root.clone());
        paths.ensure().unwrap();
        let dir = VmDir(root.join("A machine with a long name ".repeat(6)));
        std::fs::create_dir_all(&dir.0).unwrap();
        let c: VmConfig = serde_json::from_value(serde_json::json!({
            "version": 1, "id": uuid::Uuid::new_v4(), "name": "L", "created_ms": 1, "guest": "other",
            "engine": "qemu", "arch": "x86_64", "boot": {"kind": "bios"}, "serial": {"kind": "socket", "path": "serial.sock"},
        }))
        .unwrap();
        let link = dir.0.join("serial.sock");
        assert!(UnixListener::bind(&link).is_err());
        // The second start finds what the first one left.
        for _ in 0..2 {
            let socket = serial_socket(&paths, &dir, &c).unwrap().unwrap();
            let _door = UnixListener::bind(&socket).unwrap();
            assert_eq!(std::fs::canonicalize(&link).unwrap(), std::fs::canonicalize(&socket).unwrap());
            UnixStream::connect(&socket).unwrap();
        }
        // A file is not ours to replace.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "a disk").unwrap();
        assert!(serial_socket(&paths, &dir, &c).unwrap_err().message.contains("something else"));
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "a disk");
        std::fs::remove_dir_all(root).unwrap();
    }
}

//! Gets a USB drive of this Mac for the machine.
//!
//! Only the administrator may open a whole disk. A machine must not run as one,
//! so macOS's own `authopen` opens the drive, after macOS has asked the user for
//! the password, and hands over the open file. Boxolotl never sees the password.

use boxolotl_core::drives::UsbDrive;
use boxolotl_core::store::Paths;
use boxolotl_core::{Error, Result};
use std::fs::File;

/// A drive that is open and belongs to this machine alone.
pub struct Taken {
    pub drive: UsbDrive,
    pub file: File,
    /// The Mac gets the drive back when this is gone, also after a crash.
    pub claim: File,
}

#[cfg(not(unix))]
pub fn take(_: &Paths, _: &UsbDrive, _: bool, _: &str) -> Result<Taken> {
    Err(Error::unsupported("USB drives need a Mac."))
}

#[cfg(unix)]
pub fn take(paths: &Paths, wanted: &UsbDrive, read_only: bool, machine: &str) -> Result<Taken> {
    use boxolotl_core::{drives, ipc};
    let drive = drives::find(wanted)?;
    if drive.locked && !read_only {
        return Err(Error::invalid(format!("\"{}\" is locked against writing. Connect it as read-only.", drive.name)));
    }
    let claim = drives::claim(paths, &drive)?;
    let me = ipc::worker()?;
    ipc::spawn_detached(&me, &me, &["give-back", &drive.id], paths, None)?;
    drives::unmount(&drive)?;
    let file = open(&drive, read_only, machine)?;
    // The user may have needed a while for the password, and changed the drive.
    drives::find(&drive)?;
    Ok(Taken { drive, file, claim })
}

#[cfg(unix)]
fn open(d: &UsbDrive, read_only: bool, machine: &str) -> Result<File> {
    use boxolotl_core::{drives::tool, fds};
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};

    let device = d.device();
    let leave = permission::ask(&device, read_only, &d.name, machine)?;
    let (ours, theirs) = UnixStream::pair()?;
    let flags = if read_only { libc::O_RDONLY } else { libc::O_RDWR };
    let mut child = {
        let mut c = Command::new(tool("authopen")?);
        c.arg("-stdoutpipe");
        if leave.is_some() {
            c.arg("-extauth");
        }
        c.args(["-o", &flags.to_string(), &device]);
        // The command keeps its end of the pair, so it has to go right after.
        c.stdin(Stdio::piped()).stdout(OwnedFd::from(theirs)).stderr(Stdio::piped());
        c.spawn().map_err(|e| Error::io("macOS's tool for opening drives did not start", e))?
    };
    if let (Some(mut to), Some(leave)) = (child.stdin.take(), &leave) {
        // One that ended early says why below.
        let _ = to.write_all(&leave.form);
    }
    let file = fds::receive(&ours);
    drop(ours);
    let mut why = String::new();
    if let Some(e) = child.stderr.take() {
        let _ = e.take(4096).read_to_string(&mut why);
    }
    let _ = child.wait();
    drop(leave);
    file?.map(File::from).ok_or_else(|| {
        let why = why.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("It gave no reason.").trim();
        Error::new(
            "drive",
            format!(
                "macOS did not open \"{}\". If it asked about removable volumes, allow that under System Settings > \
                 Privacy & Security > Files & Folders. macOS says: {why}",
                d.name
            ),
        )
    })
}

/// macOS's question for the password of an administrator.
#[cfg(all(unix, not(target_os = "macos")))]
mod permission {
    pub struct Leave {
        pub form: [u8; 32],
    }
    pub fn ask(_: &str, _: bool, _: &str, _: &str) -> boxolotl_core::Result<Option<Leave>> {
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
mod permission {
    use boxolotl_core::{Error, Result};
    use std::ffi::{CString, c_char, c_void};

    /// Of Security/Authorization.h.
    #[repr(C)]
    struct Item {
        name: *const c_char,
        length: usize,
        value: *mut c_void,
        flags: u32,
    }
    #[repr(C)]
    struct Set {
        count: u32,
        items: *mut Item,
    }
    const INTERACTION_ALLOWED: u32 = 1;
    const EXTEND_RIGHTS: u32 = 1 << 1;
    const DESTROY_RIGHTS: u32 = 1 << 3;
    const PRE_AUTHORIZE: u32 = 1 << 4;
    const DENIED: i32 = -60005;
    const CANCELED: i32 = -60006;
    const NOBODY_THERE: i32 = -60007;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn AuthorizationCreate(rights: *const Set, environment: *const Set, flags: u32, out: *mut *mut c_void) -> i32;
        fn AuthorizationMakeExternalForm(authorization: *mut c_void, form: *mut [u8; 32]) -> i32;
        fn AuthorizationFree(authorization: *mut c_void, flags: u32) -> i32;
    }

    /// The right to open this one drive. It ends with this value.
    pub struct Leave {
        authorization: *mut c_void,
        /// What another program needs to use it.
        pub form: [u8; 32],
    }
    impl Drop for Leave {
        fn drop(&mut self) {
            // SAFETY: made below and freed only here.
            unsafe { AuthorizationFree(self.authorization, DESTROY_RIGHTS) };
        }
    }

    /// Blocks until the user has answered.
    pub fn ask(device: &str, read_only: bool, drive: &str, machine: &str) -> Result<Option<Leave>> {
        let clean = |s: String| CString::new(s.replace('\0', "")).unwrap_or_default();
        let right = clean(format!("sys.openfile.{}.{device}", if read_only { "readonly" } else { "readwrite" }));
        let prompt = clean(format!("Boxolotl wants to connect the USB drive \"{drive}\" to the machine \"{machine}\"."));
        let mut wanted = Item { name: right.as_ptr(), length: 0, value: std::ptr::null_mut(), flags: 0 };
        let mut text = Item {
            name: c"prompt".as_ptr(),
            length: prompt.as_bytes().len(),
            value: prompt.as_ptr().cast_mut().cast(),
            flags: 0,
        };
        let rights = Set { count: 1, items: &raw mut wanted };
        let environment = Set { count: 1, items: &raw mut text };
        let mut leave = Leave { authorization: std::ptr::null_mut(), form: [0; 32] };
        // SAFETY: both sets and their texts live until the call is over. macOS
        // only fills in the authorization if it succeeds.
        let r = unsafe {
            AuthorizationCreate(
                &raw const rights,
                &raw const environment,
                INTERACTION_ALLOWED | EXTEND_RIGHTS | PRE_AUTHORIZE,
                &raw mut leave.authorization,
            )
        };
        if r != 0 {
            // There is nothing to free.
            std::mem::forget(leave);
            return Err(match r {
                CANCELED => Error::new("canceled", "Not connected, because the question for the password was canceled."),
                NOBODY_THERE => Error::new(
                    "denied",
                    "macOS cannot ask for the password. Somebody has to be logged in at the screen of this Mac.",
                ),
                DENIED => Error::new("denied", "Not connected. macOS needs the name and password of an administrator."),
                _ => Error::new("denied", format!("macOS did not ask for the password (error {r}).")),
            });
        }
        // SAFETY: a valid authorization, and a buffer of the size of Apple's
        // `AuthorizationExternalForm`.
        let r = unsafe { AuthorizationMakeExternalForm(leave.authorization, &raw mut leave.form) };
        if r == 0 { Ok(Some(leave)) } else { Err(Error::new("denied", format!("macOS did not pass the permission on (error {r})."))) }
    }
}

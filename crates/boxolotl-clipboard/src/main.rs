//! The helper in a virtual Mac. macOS starts it when its user logs in.

#[cfg(target_os = "macos")]
fn main() {
    use boxolotl_clipboard::mac::{MacBoard, forbidden};
    use boxolotl_clipboard::{Gate, Role, Side, run};
    use std::cell::RefCell;
    use std::time::Duration;

    if std::env::args().nth(1).as_deref() == Some("--version") {
        return println!("{}", boxolotl_clipboard::VERSION);
    }
    // It tries for as long as the Mac runs, so only news is worth a line.
    let last = RefCell::new(String::new());
    let say = |s: String| {
        if *last.borrow() != s {
            eprintln!("{s}");
            *last.borrow_mut() = s;
        }
    };
    let mut side = Side::new(MacBoard, Role::Guest);
    loop {
        if !in_front() {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        let r = connect().and_then(|line| {
            run(line, &mut side, &|| in_front().then_some(Gate::OPEN), &mut |_| {
                say("Connected to Boxolotl.".into());
                if forbidden() {
                    say("macOS does not let this program read the clipboard. Allow it in System Settings, Privacy & Security.".into());
                }
            })
        });
        say(match r {
            Ok(()) => "Boxolotl closed the connection.".into(),
            Err(e) => format!("Not connected: {e}"),
        });
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// With several users logged in, only the one at the screen shares. macOS gives
/// the console to that user.
#[cfg(target_os = "macos")]
fn in_front() -> bool {
    use std::os::unix::fs::MetadataExt;
    /// Those below belong to the system.
    const FIRST_PERSON: u32 = 500;
    // SAFETY: has no preconditions and cannot fail.
    let me = unsafe { libc::getuid() };
    std::fs::metadata("/dev/console").map_or(true, |m| m.uid() == me || m.uid() < FIRST_PERSON)
}

/// Calls the Mac that this one runs on.
#[cfg(target_os = "macos")]
fn connect() -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: plain system calls. The descriptor is new and belongs to the file,
    // and the address is as long as it says.
    unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let line = std::fs::File::from_raw_fd(fd);
        let mut to: libc::sockaddr_vm = std::mem::zeroed();
        let size = size_of::<libc::sockaddr_vm>();
        to.svm_len = size as u8;
        to.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        to.svm_port = boxolotl_clipboard::PORT;
        to.svm_cid = libc::VMADDR_CID_HOST;
        if libc::connect(line.as_raw_fd(), (&raw const to).cast(), size as libc::socklen_t) != 0
            || libc::fcntl(line.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(line)
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This program is for virtual Macs.");
    std::process::exit(1);
}

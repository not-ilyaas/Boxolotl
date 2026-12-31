//! How the manager talks to the process that runs a VM: one JSON line each way
//! over a Unix socket that only this user can open.

use crate::drives::UsbDrive;
use crate::model::{CheckpointKind, Forward, VmState};
use crate::store::Paths;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};

const MAX_LINE: u64 = 4 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Start,
    Pause,
    Resume,
    /// Ask the guest to shut down.
    ShutDown,
    /// Pull the plug.
    TurnOff,
    Reset,
    Save,
    /// Show the VM's screen in a window.
    Connect,
    /// Show it in macOS's Screen Sharing instead.
    ScreenSharing,
    Checkpoint { id: Uuid, name: String, kind: CheckpointKind, automatic: bool },
    /// The config file changed; pick up what can change while running.
    Reload,
    CopyToGuest { from: PathBuf, to: String },
    /// Copy the disks as they are now to the machine's `outgoing` folder.
    Snapshot,
    /// A small picture of the machine's screen.
    Picture,
    /// Press the keys that write this.
    TypeText { text: String },
    /// What the guest's text console shows.
    ScreenText,
    /// Give the machine a USB drive of this Mac. macOS asks for a password first.
    ConnectDrive { drive: UsbDrive, read_only: bool },
    /// Give it back to the Mac.
    DisconnectDrive { id: String },
}

impl Request {
    fn timeout(&self) -> Duration {
        Duration::from_secs(match self {
            Self::Status => 2,
            Self::Reload | Self::Connect | Self::ScreenSharing | Self::Picture => 10,
            Self::ScreenText | Self::DisconnectDrive { .. } => 30,
            // Somebody has to find the password.
            Self::ConnectDrive { .. } => 1800,
            Self::TypeText { .. } => 1800,
            Self::Start | Self::ShutDown | Self::TurnOff | Self::Reset => 60,
            Self::Pause | Self::Resume => 60,
            Self::Save | Self::Snapshot | Self::Checkpoint { .. } | Self::CopyToGuest { .. } => 1800,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GuestInfo {
    pub hostname: Option<String>,
    pub system: Option<String>,
    pub addresses: Vec<String>,
    /// Which adapter has which address, by its MAC address.
    #[serde(skip)]
    pub adapters: Vec<(String, std::net::Ipv4Addr)>,
}

/// A port of this Mac that leads to the machine, while it is on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PortState {
    pub nic: Uuid,
    #[serde(flatten)]
    pub rule: Forward,
    /// Why the port is closed, or why nobody gets through.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub state: VmState,
    pub uptime_ms: u64,
    /// Percent of the VM's own processors, 0 to 100.
    pub cpu: Option<f32>,
    pub memory_assigned_mib: u64,
    /// Memory of this Mac that the VM really occupies.
    pub memory_used_mib: Option<u64>,
    /// `None`: heartbeat is off or the guest has no agent.
    pub heartbeat: Option<bool>,
    pub guest: Option<GuestInfo>,
    /// Installing, 0 to 1.
    pub progress: Option<f64>,
    /// How long the memory has been on its way to the disk. Nobody knows how
    /// much it will be, so there is no percentage.
    pub saving_ms: Option<u64>,
    pub saved_bytes: Option<u64>,
    /// This computer does not fall asleep, because of this machine.
    #[serde(default)]
    pub awake: bool,
    /// Only for macOS and Windows guests that should share the clipboard.
    #[serde(default)]
    pub clipboard: Option<Clipboard>,
    #[serde(default)]
    pub ports: Vec<PortState>,
    /// The USB drives of this Mac that the machine has.
    #[serde(default)]
    pub drives: Vec<DriveState>,
    #[serde(default)]
    pub drive_port: DrivePort,
    /// The machine is a stand-in, because this computer cannot run real ones.
    pub preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriveState {
    #[serde(flatten)]
    pub drive: UsbDrive,
    pub read_only: bool,
}

/// Whether the machine can take USB drives while it runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrivePort {
    Ready,
    /// After it was shut down and started again.
    NextStart,
    /// Not chosen in its settings.
    #[default]
    Off,
    /// This macOS cannot do it.
    TooOld,
}

/// How far the shared clipboard of a macOS or Windows guest is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clipboard {
    /// The machine was started without the devices for it.
    NextStart,
    /// The helper in the guest is not installed, or does not run yet.
    Waiting,
    Shared,
    /// It works, but the helper is older than this version of Boxolotl.
    Old,
    /// The user does not let Boxolotl read this Mac's clipboard.
    Forbidden,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Ok(Value),
    Error(Error),
}

fn read_line(stream: impl Read) -> Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_LINE)).read_line(&mut line)?;
    if line.ends_with('\n') {
        Ok(line)
    } else {
        Err(Error::new("closed", "The connection closed before the answer arrived."))
    }
}

/// Sends one request to a VM's worker.
pub fn call(socket: &Path, req: &Request) -> Result<Value> {
    let mut s = UnixStream::connect(socket).map_err(|e| Error::new("not_running", e.to_string()))?;
    s.set_read_timeout(Some(req.timeout()))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    s.write_all(&line)?;
    match serde_json::from_str(&read_line(s)?)? {
        Reply::Ok(v) => Ok(v),
        Reply::Error(e) => Err(e),
    }
}

/// Answers requests until the process ends. Each connection has its own
/// thread, so a slow save never blocks a status query.
pub fn serve<F>(listener: UnixListener, handle: F) -> !
where
    F: Fn(Request) -> Result<Value> + Send + Sync + Clone + 'static,
{
    loop {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let handle = handle.clone();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Ok(peer) = stream.try_clone() else { return };
            let reply = match read_line(peer)
                .and_then(|l| serde_json::from_str::<Request>(&l).map_err(Into::into))
                .and_then(handle)
            {
                Ok(v) => Reply::Ok(v),
                Err(e) => Reply::Error(e),
            };
            if let Ok(mut line) = serde_json::to_vec(&reply) {
                line.push(b'\n');
                let _ = stream.write_all(&line);
            }
        });
    }
}

/// Boxolotl's own program for machines and switches. The process of a machine
/// runs from a copy (see `dock`), which is no place to start others from.
pub fn worker() -> Result<PathBuf> {
    std::env::var_os(WORKER).map_or_else(|| Ok(std::env::current_exe()?), |p| Ok(p.into()))
}

const WORKER: &str = "BOXOLOTL_WORKER";

/// Starts a process that keeps running after the manager quits. `program` is
/// `worker` or a copy of it.
pub fn spawn_detached(
    program: &Path,
    worker: &Path,
    args: &[impl AsRef<OsStr>],
    paths: &Paths,
    log: Option<&Path>,
) -> Result<Ended> {
    let out = || -> Stdio {
        log.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
            .map_or_else(Stdio::null, Stdio::from)
    };
    let mut c = Command::new(program);
    c.args(args).env(WORKER, worker).stdin(Stdio::null()).stdout(out()).stderr(out());
    if paths.run_dir().starts_with(paths.root()) {
        c.env("BOXOLOTL_HOME", paths.root());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no memory of ours.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;
        c.creation_flags(DETACHED);
    }
    // A copy that was written a moment ago can still be open in a process that
    // another thread is starting right now. Nothing can run it until then.
    let mut tries = 0;
    let mut child = loop {
        match c.spawn() {
            Ok(child) => break child,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(Error::io(format!("Could not start {}", program.display()), e)),
        }
    };
    // Collect the exit status so no zombie stays behind.
    let ended = Ended::default();
    let tell = ended.clone();
    let log = log.map(Path::to_path_buf);
    std::thread::spawn(move || {
        // A process that crashed cannot say so itself.
        let status = child.wait();
        if let (Ok(s), Some(log)) = (&status, log)
            && s.code().is_none()
            && let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(log)
        {
            let _ = writeln!(f, "Ended with {s}.");
        }
        let _ = tell.0.set(status.is_ok_and(|s| s.success()));
    });
    Ok(ended)
}

/// Whether a started process is over, and how it went.
#[derive(Clone, Default)]
pub struct Ended(Arc<OnceLock<bool>>);

impl Ended {
    pub fn is_over(&self) -> bool {
        self.0.get().is_some()
    }
    pub fn has_failed(&self) -> bool {
        self.0.get() == Some(&false)
    }
}

/// Waits for a freshly started worker to listen.
pub fn wait_for(socket: &Path, worker: &Ended, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end && !worker.is_over() {
        if UnixStream::connect(socket).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    false
}

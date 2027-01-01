//! Runs one virtual machine.
//!
//! Like Hyper-V's worker process, every running machine has a process of its
//! own. Closing the app does not stop a machine, and a crash takes down only one.

mod awake;
mod drives;
mod engine;
mod machine;
mod picture;
mod ports;
mod sim;

#[cfg(target_os = "macos")]
mod apple;
#[cfg(unix)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod input;
#[cfg(unix)]
mod nbd;
#[cfg(unix)]
mod qemu;
#[cfg(unix)]
mod rfb;
#[cfg(target_os = "macos")]
mod vmnet;

use boxolotl_core::host::Probe;
use boxolotl_core::ipc::{self, UnixListener};
use boxolotl_core::memory::Pressure;
use boxolotl_core::model::VmConfig;
use boxolotl_core::store::{Paths, VmDir};
use boxolotl_core::{Error, Result};
use engine::{Engine, Notify, Stopped};
use machine::Machine;
use std::fs::File;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args[..] {
        ["probe"] => {
            println!("{}", serde_json::to_string(&probe()).unwrap_or_default());
            Ok(())
        }
        ["run", folder] => run(VmDir(folder.into())),
        ["replicate", id, when] => id
            .parse()
            .map_err(|_| Error::invalid("That is not a machine's id."))
            .and_then(|id| replicate(id, when == "last")),
        ["give-back", drive] => Paths::standard().and_then(|p| boxolotl_core::drives::give_back(&p, drive)),
        #[cfg(unix)]
        ["switch", id] => id
            .parse()
            .map_err(|_| Error::invalid("That is not a switch id."))
            .and_then(switch),
        _ => Err(Error::invalid("This program is started by Boxolotl. Use the app or the boxolotl command.")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", e.message);
            ExitCode::FAILURE
        }
    }
}

/// Sends a machine's changes to its replica. The result is in its folder.
fn replicate(id: uuid::Uuid, last: bool) -> Result<()> {
    #[cfg(unix)]
    // SAFETY: takes any number. The machines come first.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10)
    };
    let m = boxolotl_core::manager::Manager::new(Paths::standard()?, boxolotl_core::ipc::worker()?)?;
    let go = std::sync::atomic::AtomicBool::new(false);
    m.replicate(id, last, &mut boxolotl_core::disk::Progress { cancel: &go, report: &mut |_, _| {} }).map(drop)
}

#[cfg(unix)]
fn switch(id: uuid::Uuid) -> Result<()> {
    let paths = Paths::standard()?;
    let s = paths
        .switches()?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| Error::not_found("This switch no longer exists."))?;
    boxolotl_core::net::daemon::serve(&paths, &s, |inlet| {
        #[cfg(target_os = "macos")]
        return vmnet::connect(&s, inlet);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (&s, inlet);
            Ok(None)
        }
    })
}

/// `BOXOLOTL_PREVIEW=1` gives the preview on a Mac too, for testing.
fn preview() -> bool {
    !cfg!(target_os = "macos") || std::env::var_os("BOXOLOTL_PREVIEW").is_some_and(|v| v == "1")
}

fn probe() -> Probe {
    #[cfg(target_os = "macos")]
    if !preview() {
        return apple::probe();
    }
    Probe {
        preview: true,
        apple: true,
        macos_guests: true,
        save_state: true,
        external_switch: true,
        internal_switch: true,
        interfaces: vec![boxolotl_core::host::Interface { id: "en0".into(), label: "Wi-Fi (preview)".into(), in_use: true }],
        ..Probe::default()
    }
}

fn run(dir: VmDir) -> Result<()> {
    let paths = Paths::standard()?;
    paths.ensure()?;
    let config = dir.load()?;
    let lock = lock(&dir)?;
    let sock = paths.vm_socket(config.id);
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).map_err(|e| Error::io(format!("Could not open {}", sock.display()), e))?;

    // The engine reports to a supervisor that does not exist yet.
    let slot: Arc<OnceLock<Arc<Machine>>> = Arc::default();
    let notify: Notify = {
        let slot = slot.clone();
        Arc::new(move |why: Stopped| {
            if let Some(m) = slot.get() {
                m.stopped(why);
            }
        })
    };
    let preview = preview();
    let engine = match pick(&config, &dir, &paths, notify, preview) {
        Ok(e) => e,
        Err(e) => {
            let _ = std::fs::remove_file(&sock);
            return Err(e);
        }
    };
    let m = Machine::new(paths, dir, config, engine, preview, lock);
    let _ = slot.set(m.clone());
    m.look_after(pressure);
    watch_signals(&m);
    let served = m.clone();
    let server = std::thread::spawn(move || ipc::serve(listener, move |r| served.handle(r)));
    #[cfg(target_os = "macos")]
    if !preview {
        apple::run_app(m);
    }
    drop(server.join());
    Ok(())
}

fn pick(c: &VmConfig, dir: &VmDir, paths: &Paths, notify: Notify, preview: bool) -> Result<Box<dyn Engine>> {
    if preview {
        return Ok(Box::new(sim::Sim::new(c, notify)));
    }
    #[cfg(target_os = "macos")]
    {
        use boxolotl_core::model::EngineKind;
        Ok(match c.engine {
            EngineKind::Apple => Box::new(apple::Apple::new(c, dir, paths, notify)?),
            EngineKind::Qemu => Box::new(qemu::Qemu::new(c, dir, paths, notify)?),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, paths);
        Err(Error::unsupported("Virtual machines need a Mac."))
    }
}

/// Only one process may run a machine. The last one may still be leaving.
fn lock(dir: &VmDir) -> Result<File> {
    let f = File::create(dir.lock_file()).map_err(|e| Error::io("Could not write to the machine's folder", e))?;
    let end = Instant::now() + Duration::from_secs(3);
    while f.try_lock().is_err() {
        if Instant::now() > end {
            return Err(Error::state("Another process is already running this machine."));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(f)
}

/// How short this computer is of memory.
fn pressure() -> Pressure {
    #[cfg(target_os = "macos")]
    {
        let mut level: libc::c_int = 0;
        let mut size = size_of::<libc::c_int>();
        // SAFETY: the value is a c_int and `size` says so.
        let r = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&raw mut level).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if r == 0 {
            return match level {
                4 => Pressure::Critical,
                2 => Pressure::Warning,
                _ => Pressure::Normal,
            };
        }
    }
    Pressure::Normal
}

#[cfg(unix)]
fn watch_signals(m: &Arc<Machine>) {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let m = m.clone();
    if let Ok(mut s) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM]) {
        std::thread::spawn(move || {
            for _ in s.forever() {
                let m = m.clone();
                std::thread::spawn(move || m.host_stopping());
            }
        });
    }
}
#[cfg(not(unix))]
fn watch_signals(_: &Arc<Machine>) {}

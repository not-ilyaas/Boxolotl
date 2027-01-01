//! Apple's Virtualization framework, and the window of every machine.
//!
//! Both are used on the main thread only, where the app's event loop runs.
//! Requests arrive on other threads, hop over, and wait for the answer.

use crate::engine::{Engine, KEY_PACE, Link, Notify, Patience, Stopped, Usage, serial_socket};
use crate::input;
use crate::machine::Machine;
use block2::{DynBlock, RcBlock};
use boxolotl_core::disk::Progress;
use boxolotl_core::host::{Interface, Probe};
use boxolotl_core::drives::UsbDrive;
use boxolotl_core::ipc::{DrivePort, Request};
use boxolotl_core::model::*;
use boxolotl_core::net::daemon::{Port, plug};
use boxolotl_core::store::{Paths, VmDir};
use boxolotl_core::typing::{Key, Layout, tidy};
use boxolotl_core::{Error, Result};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, available, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType};
use objc2_foundation::*;
use objc2_virtualization::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod clipboard;
mod drives;
mod viewer;
use clipboard::usb;

pub use clipboard::serve_windows as share_clipboard;

/// How far the shared clipboard of a Windows machine is.
pub fn clipboard_state() -> boxolotl_core::ipc::Clipboard {
    clipboard::state(boxolotl_core::windows::CLIPBOARD_VERSION)
}

const MIB: u64 = 1 << 20;

// ---- Small helpers ---------------------------------------------------------

fn url(p: &Path) -> Result<Retained<NSURL>> {
    let s = p.to_str().ok_or_else(|| Error::invalid(format!("macOS cannot use the path {}.", p.display())))?;
    Ok(NSURL::fileURLWithPath(&NSString::from_str(s)))
}

fn failure(what: &str, e: &NSError) -> Error {
    let mut s = e.localizedDescription().to_string();
    if let Some(r) = e.localizedFailureReason() {
        let r = r.to_string();
        if !s.contains(&r) {
            s = format!("{s} {r}");
        }
    }
    s = format!("{s} ({} {})", e.domain(), e.code());
    // The framework's own errors are vague; what caused them is in here.
    for u in e.underlyingErrors().iter() {
        s = format!("{s} {} ({} {})", u.localizedDescription(), u.domain(), u.code());
    }
    Error::new("apple", format!("{what} {s}"))
}

/// Runs `f` on the main thread and waits for it.
fn on_main<T: Send>(f: impl FnOnce(MainThreadMarker) -> T + Send) -> T {
    if let Some(m) = MainThreadMarker::new() {
        return f(m);
    }
    let mut out = None;
    DispatchQueue::main().exec_sync(|| {
        out = Some(f(MainThreadMarker::new().expect("the main queue runs on the main thread")));
    });
    out.expect("exec_sync waits")
}

fn read_or_create(path: &Path, make: impl FnOnce() -> Vec<u8>) -> Result<Vec<u8>> {
    if let Ok(b) = std::fs::read(path) {
        return Ok(b);
    }
    let b = make();
    std::fs::write(path, &b)?;
    Ok(b)
}

/// A pair of pipes between this process and a port of the machine.
struct Pipes {
    from_guest: File,
    to_guest: File,
    guest_reads: File,
    guest_writes: File,
}

fn pipe() -> io::Result<(File, File)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for two descriptors, which are new and ours.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        Ok((File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])))
    }
}

impl Pipes {
    fn new() -> io::Result<Self> {
        let (guest_reads, to_guest) = pipe()?;
        let (from_guest, guest_writes) = pipe()?;
        Ok(Self { from_guest, to_guest, guest_reads, guest_writes })
    }

    fn attachment(&self) -> Retained<VZFileHandleSerialPortAttachment> {
        let handle = |f: &File| {
            NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), f.as_raw_fd(), false)
        };
        // SAFETY: both descriptors stay open for as long as `self`, which
        // outlives the machine.
        unsafe {
            VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                Some(&handle(&self.guest_reads)),
                Some(&handle(&self.guest_writes)),
            )
        }
    }
}

/// The guest agent's end of the pipes. A guest without an agent never answers,
/// so reading gives up after a while.
struct AgentLink {
    from: File,
    to: File,
    patience: Patience,
}

fn ready(f: &File, events: libc::c_short, limit: Duration) -> io::Result<()> {
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events, revents: 0 };
    // SAFETY: one valid pollfd.
    match unsafe { libc::poll(&raw mut p, 1, limit.as_millis() as libc::c_int) } {
        0 => Err(io::ErrorKind::TimedOut.into()),
        n if n < 0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl Read for AgentLink {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let r = ready(&self.from, libc::POLLIN, self.patience.limit()).and_then(|()| self.from.read(b));
        self.patience.note(r)
    }
}
impl Write for AgentLink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        // A pipe takes at least 512 bytes at once when it is writable.
        ready(&self.to, libc::POLLOUT, Duration::from_secs(2))?;
        self.to.write(&b[..b.len().min(512)])
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Lets other programs open the machine's serial port as a Unix socket.
fn serve_serial(path: &Path, pipes: &Pipes) -> Result<()> {
    let l = UnixListener::bind(path).map_err(|e| Error::io(format!("Could not open {}", path.display()), e))?;
    let client: Arc<Mutex<Option<UnixStream>>> = Arc::default();
    let mut out = pipes.from_guest.try_clone()?;
    let mut to = pipes.to_guest.try_clone()?;
    let current = client.clone();
    std::thread::spawn(move || {
        // Always read, or the guest would hang when nobody listens.
        let mut b = [0u8; 4096];
        while let Ok(n) = out.read(&mut b) {
            if n == 0 {
                break;
            }
            let mut c = current.lock().unwrap();
            if c.as_mut().is_some_and(|c| c.write_all(&b[..n]).is_err()) {
                *c = None;
            }
        }
    });
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
            let Ok(mut from) = s.try_clone() else { continue };
            *client.lock().unwrap() = Some(s);
            let _ = io::copy(&mut from, &mut to);
            *client.lock().unwrap() = None;
        }
    });
    Ok(())
}

// ---- What this Mac can do ----------------------------------------------------

pub fn probe() -> Probe {
    // SAFETY: class methods without preconditions, on macOS 13 or newer.
    unsafe {
        let apple = VZVirtualMachine::isSupported();
        let mut p = Probe {
            apple,
            apple_reason: (!apple).then(|| {
                "Apple's virtualization is not available here. This happens inside another virtual machine, \
                 or when Boxolotl is not signed with the virtualization entitlement."
                    .into()
            }),
            macos_guests: apple && cfg!(target_arch = "aarch64"),
            save_state: available!(macos = 14.0),
            max_processors: VZVirtualMachineConfiguration::maximumAllowedCPUCount() as u32,
            max_memory_mib: VZVirtualMachineConfiguration::maximumAllowedMemorySize() / MIB,
            ..Probe::default()
        };
        if available!(macos = 15.0) {
            p.nested = VZGenericPlatformConfiguration::isNestedVirtualizationSupported();
        }
        #[cfg(target_arch = "aarch64")]
        {
            p.rosetta = match VZLinuxRosettaDirectoryShare::availability() {
                VZLinuxRosettaAvailability::Installed => "installed",
                VZLinuxRosettaAvailability::NotInstalled => "available",
                _ => "unsupported",
            }
            .into();
        }
        // Before macOS 27, the list was empty without Apple's entitlement.
        p.interfaces = VZBridgedNetworkInterface::networkInterfaces()
            .iter()
            .map(|i| {
                let id = i.identifier().to_string();
                let label = i.localizedDisplayName().map_or_else(|| id.clone(), |n| n.to_string());
                Interface { id, label, in_use: false }
            })
            .collect();
        p.internal_switch = crate::vmnet::allowed();
        p.external_switch = crate::vmnet::entitled() || p.internal_switch;
        if p.interfaces.is_empty() && p.external_switch {
            p.interfaces = hardware_ports();
        }
        p
    }
}

/// The network connections of this Mac, as System Settings names them.
fn hardware_ports() -> Vec<Interface> {
    let o = std::process::Command::new("/usr/sbin/networksetup").arg("-listallhardwareports").output();
    let text = o.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut label = None;
    let mut all = Vec::new();
    for l in text.lines() {
        if let Some(n) = l.strip_prefix("Hardware Port: ") {
            label = Some(n.trim().to_owned());
        } else if let (Some(id), Some(l)) = (l.strip_prefix("Device: "), label.take()) {
            let id = id.trim().to_owned();
            if id.starts_with("en") {
                all.push(Interface { label: format!("{l} ({id})"), id, in_use: false });
            }
        }
    }
    all
}

/// Apple's own bridge is faster, but knows none of the adapter rules.
fn native_bridge(n: &Nic, s: &Switch) -> Option<Retained<VZBridgedNetworkInterface>> {
    if s.kind != SwitchKind::External || n.policy != PortPolicy::default() || !crate::vmnet::entitled() {
        return None;
    }
    // SAFETY: a class method without preconditions.
    unsafe { VZBridgedNetworkInterface::networkInterfaces() }
        .iter()
        // SAFETY: as above.
        .find(|i| Some(unsafe { i.identifier() }.to_string()) == s.interface)
}

// ---- The machine ---------------------------------------------------------------

/// What the window shows.
enum Screen {
    Apple(Retained<VZVirtualMachine>),
    Qemu(Retained<viewer::Screen>),
}

/// Everything that belongs to the main thread.
struct Ui {
    screen: Screen,
    delegate: Retained<Delegate>,
    window: Option<Retained<NSWindow>>,
    display: Display,
    /// We set the size of the guest's screen, not the framework.
    follows: bool,
    /// The size in which the window opened. It shows the screen as configured.
    opened: NSSize,
    /// The size of the guest's screen in such a window, if somebody chose it
    /// while the machine runs.
    chosen: Option<(u32, u32)>,
}
impl Ui {
    fn new(screen: Screen, delegate: Retained<Delegate>, display: Display, follows: bool) -> Self {
        Self { screen, delegate, window: None, display, follows, opened: NSSize::ZERO, chosen: None }
    }
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static APP: OnceCell<Retained<AppDelegate>> = const { OnceCell::new() };
    static RESIZES: Cell<u64> = const { Cell::new(0) };
    static ZOOM_EXPLAINED: Cell<bool> = const { Cell::new(false) };
}

fn with_vm<T>(f: impl FnOnce(&VZVirtualMachine) -> T) -> Result<T> {
    UI.with_borrow(|u| match u.as_ref().map(|u| &u.screen) {
        Some(Screen::Apple(vm)) => Ok(f(vm)),
        _ => Err(Error::state("The machine is not running.")),
    })
}

struct DelegateIvars {
    notify: Notify,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl VZVirtualMachineDelegate for Delegate {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop(&self, _vm: &VZVirtualMachine) {
            self.tell(Stopped::ByGuest);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn did_stop_with_error(&self, _vm: &VZVirtualMachine, error: &NSError) {
            self.tell(Stopped::Failed(failure("", error).message.trim().to_owned()));
        }
    }

    // The machine's window only hides; closing it never stops the machine. The
    // icon stays in the Dock and opens the window again.
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, window: &NSWindow) -> bool {
            hide(window);
            false
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _: &NSNotification) {
            fit_soon();
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            clipboard::window_in_use(true);
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            clipboard::window_in_use(false);
            viewer::release();
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn window_did_change_occlusion_state(&self, n: &NSNotification) {
            let window = n.object().and_then(|w| w.downcast::<NSWindow>().ok());
            if let Some(w) = window {
                viewer::window_is_seen(w.occlusionState().contains(NSWindowOcclusionState::Visible));
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, notify: Notify) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { notify });
        // SAFETY: NSObject's plain initialiser.
        unsafe { msg_send![super(this), init] }
    }
    fn tell(&self, why: Stopped) {
        // Do not hold up the main thread: the supervisor may need it.
        let n = self.ivars().notify.clone();
        std::thread::spawn(move || n(why));
    }
}

pub struct Apple {
    dir: VmDir,
    config: VmConfig,
    paths: Paths,
    notify: Notify,
    agent: Pipes,
    serial: Option<Pipes>,
    serial_open: AtomicBool,
    /// Adapters plugged into private switches. Dropping one unplugs it.
    ports: Mutex<HashMap<Uuid, Port>>,
    no_save: Mutex<Option<String>>,
    /// The framework runs the guest in a helper process of its own.
    helper: AtomicU32,
    meter: Mutex<crate::qemu::Meter>,
    /// The machine has the devices for the shared clipboard of macOS guests.
    clipboard_devices: AtomicBool,
    /// It has a port for USB drives.
    usb_port: AtomicBool,
}

/// Points at a machine that only the main thread touches.
struct Restore(PathBuf);

impl Apple {
    pub fn new(c: &VmConfig, dir: &VmDir, paths: &Paths, notify: Notify) -> Result<Self> {
        std::fs::create_dir_all(dir.firmware())?;
        Ok(Self {
            dir: dir.clone(),
            config: c.clone(),
            paths: paths.clone(),
            notify,
            agent: Pipes::new()?,
            serial: matches!(c.serial, Some(SerialPort::Socket { .. })).then(Pipes::new).transpose()?,
            serial_open: AtomicBool::new(false),
            ports: Mutex::default(),
            no_save: Mutex::new(None),
            helper: AtomicU32::new(0),
            meter: Mutex::default(),
            clipboard_devices: AtomicBool::new(c.clipboard_devices && available!(macos = 15.0)),
            usb_port: AtomicBool::new(c.usb_port && drives::possible()),
        })
    }

    fn switches(&self) -> Result<Vec<Option<Switch>>> {
        let all = self.paths.switches()?;
        self.config
            .nics
            .iter()
            .map(|n| match n.switch {
                None => Ok(None),
                Some(id) => all
                    .iter()
                    .find(|s| s.id == id)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| Error::not_found(format!("The switch of \"{}\" no longer exists.", n.name))),
            })
            .collect()
    }

    /// Gives the machine its controller for USB devices that come and go.
    ///
    /// A port that nobody may ever use must not cost the machine anything. So a
    /// `fresh` one goes without, if macOS could otherwise start and save it.
    unsafe fn usb(&self, v: &VZVirtualMachineConfiguration, fresh: bool) {
        let clipboard = self.clipboard_devices.load(Ordering::Relaxed);
        if !clipboard && !self.usb_port.load(Ordering::Relaxed) {
            return;
        }
        // SAFETY: on the main thread. Both only happen on macOS 15 or newer.
        unsafe {
            let one = NSArray::from_retained_slice(&[VZXHCIControllerConfiguration::new().into_super()]);
            let good = || v.validateWithError().is_ok() && v.validateSaveRestoreSupportWithError().is_ok();
            v.setUsbControllers(&one);
            if fresh && !clipboard && !good() {
                v.setUsbControllers(&NSArray::new());
                if good() {
                    eprintln!("macOS cannot save this machine with a port for USB drives, so it has none.");
                    self.usb_port.store(false, Ordering::Relaxed);
                } else {
                    v.setUsbControllers(&one);
                }
            }
        }
    }

    /// Builds the framework's description of the machine and the machine itself.
    fn build(&self, fresh: bool) -> Result<()> {
        let switches = self.switches()?;
        {
            let worker = boxolotl_core::ipc::worker()?;
            let mut ports = self.ports.lock().unwrap();
            for (n, s) in self.config.nics.iter().zip(&switches) {
                if let Some(s) = s
                    && s.kind != SwitchKind::Nat
                    && native_bridge(n, s).is_none()
                    && !ports.contains_key(&n.id)
                {
                    ports.insert(n.id, plug(&self.paths, &worker, s, n.id, &n.mac, &n.policy)?);
                }
            }
        }
        if let Some(p) = &self.serial
            && !self.serial_open.load(Ordering::Relaxed)
            && let Some(socket) = serial_socket(&self.paths, &self.dir, &self.config)?
        {
            serve_serial(&socket, p)?;
            self.serial_open.store(true, Ordering::Relaxed);
        }
        let notify = self.notify.clone();
        let display = self.config.display.clone();
        // Only needs a look at the system: older ones cannot change the size.
        let follows = display.auto_resize && self.config.guest != GuestOs::MacOs && available!(macos = 14.0);
        on_main(|mtm| {
            // SAFETY: on the main thread, with objects made for this machine only.
            unsafe {
                let c = self.configuration(&switches)?;
                self.usb(&c, fresh);
                c.validateWithError().map_err(|e| failure("macOS does not accept these settings.", &e))?;
                *self.no_save.lock().unwrap() = if !available!(macos = 14.0) {
                    Some("Saving a machine's memory needs macOS 14 or newer.".into())
                } else {
                    c.validateSaveRestoreSupportWithError()
                        .err()
                        .map(|e| failure("macOS cannot save a machine with this hardware.", &e).message)
                };
                let vm = VZVirtualMachine::initWithConfiguration(VZVirtualMachine::alloc(), &c);
                let delegate = Delegate::new(mtm, notify);
                vm.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                if self.clipboard_devices.load(Ordering::Relaxed) {
                    clipboard::listen(mtm, &vm, clipboard::disc_file(&self.dir))?;
                }
                UI.set(Some(Ui::new(Screen::Apple(vm), delegate, display, follows)));
                Ok(())
            }
        })
    }

    unsafe fn configuration(&self, switches: &[Option<Switch>]) -> Result<Retained<VZVirtualMachineConfiguration>> {
        let c = &self.config;
        let mac = c.guest == GuestOs::MacOs;
        unsafe {
            let v = VZVirtualMachineConfiguration::new();
            v.setCPUCount(c.processor.count as usize);
            v.setMemorySize(c.memory.ceiling_mib() * MIB);
            self.platform(&v)?;
            self.storage(&v)?;
            self.network(&v, switches)?;

            // Screen, keyboard and pointer.
            let d = &c.display;
            let (w, h) = (d.width as isize, d.height as isize);
            if mac {
                let g = VZMacGraphicsDeviceConfiguration::new();
                g.setDisplays(&NSArray::from_retained_slice(&[
                    VZMacGraphicsDisplayConfiguration::initWithWidthInPixels_heightInPixels_pixelsPerInch(
                        VZMacGraphicsDisplayConfiguration::alloc(),
                        w,
                        h,
                        d.ppi as isize,
                    ),
                ]));
                v.setGraphicsDevices(&NSArray::from_retained_slice(&[g.into_super()]));
            } else {
                let g = VZVirtioGraphicsDeviceConfiguration::new();
                g.setScanouts(&NSArray::from_retained_slice(&[
                    VZVirtioGraphicsScanoutConfiguration::initWithWidthInPixels_heightInPixels(
                        VZVirtioGraphicsScanoutConfiguration::alloc(),
                        w,
                        h,
                    ),
                ]));
                v.setGraphicsDevices(&NSArray::from_retained_slice(&[g.into_super()]));
            }
            let mut keys: Vec<Retained<VZKeyboardConfiguration>> = vec![VZUSBKeyboardConfiguration::new().into_super()];
            let mut pointers: Vec<Retained<VZPointingDeviceConfiguration>> =
                vec![VZUSBScreenCoordinatePointingDeviceConfiguration::new().into_super()];
            if mac {
                // Older guests only know the USB devices, so offer both.
                if available!(macos = 14.0) {
                    keys.insert(0, VZMacKeyboardConfiguration::new().into_super());
                }
                pointers.insert(0, VZMacTrackpadConfiguration::new().into_super());
            }
            v.setKeyboards(&NSArray::from_retained_slice(&keys));
            v.setPointingDevices(&NSArray::from_retained_slice(&pointers));

            if c.audio {
                let out = VZVirtioSoundDeviceOutputStreamConfiguration::new();
                out.setSink(Some(&VZHostAudioOutputStreamSink::new().into_super()));
                let s = VZVirtioSoundDeviceConfiguration::new();
                s.setStreams(&NSArray::from_retained_slice(&[out.into_super()]));
                v.setAudioDevices(&NSArray::from_retained_slice(&[s.into_super()]));
            }
            v.setEntropyDevices(&NSArray::from_retained_slice(&[VZVirtioEntropyDeviceConfiguration::new().into_super()]));
            v.setMemoryBalloonDevices(&NSArray::from_retained_slice(&[
                VZVirtioTraditionalMemoryBalloonDeviceConfiguration::new().into_super(),
            ]));

            // The guest agent, and the clipboard for Linux.
            let console = VZVirtioConsoleDeviceConfiguration::new();
            let agent = VZVirtioConsolePortConfiguration::new();
            agent.setName(Some(&NSString::from_str(boxolotl_core::agent::PORT_NAME)));
            agent.setAttachment(Some(&self.agent.attachment()));
            console.ports().setObject_atIndexedSubscript(Some(&agent), 0);
            if c.clipboard && !mac {
                let spice = VZSpiceAgentPortAttachment::new();
                spice.setSharesClipboard(true);
                let p = VZVirtioConsolePortConfiguration::new();
                p.setName(Some(&VZSpiceAgentPortAttachment::spiceAgentPortName()));
                p.setAttachment(Some(&spice));
                console.ports().setObject_atIndexedSubscript(Some(&p), 1);
            }
            v.setConsoleDevices(&NSArray::from_retained_slice(&[console.into_super()]));

            let serial: Option<Retained<VZSerialPortAttachment>> = match (&c.serial, &self.serial) {
                (Some(SerialPort::File { path }), _) => Some(
                    VZFileSerialPortAttachment::initWithURL_append_error(
                        VZFileSerialPortAttachment::alloc(),
                        &*url(&self.dir.resolve(path)?)?,
                        true,
                    )
                    .map_err(|e| failure("The serial port's file cannot be used.", &e))?
                    .into_super(),
                ),
                (Some(SerialPort::Socket { .. }), Some(p)) => Some(p.attachment().into_super()),
                _ => None,
            };
            if let Some(a) = serial {
                let p = VZVirtioConsoleDeviceSerialPortConfiguration::new();
                p.setAttachment(Some(&a));
                v.setSerialPorts(&NSArray::from_retained_slice(&[p.into_super()]));
            }
            self.shares(&v)?;
            if self.clipboard_devices.load(Ordering::Relaxed) {
                clipboard::add_devices(&v);
            }
            Ok(v)
        }
    }

    unsafe fn platform(&self, v: &VZVirtualMachineConfiguration) -> Result<()> {
        let c = &self.config;
        let fw = self.dir.firmware();
        unsafe {
            if c.guest == GuestOs::MacOs {
                #[cfg(target_arch = "aarch64")]
                {
                    let missing = || Error::corrupt("The machine's macOS identity is missing. Install macOS again.");
                    let model = std::fs::read(fw.join("hardware-model")).map_err(|_| missing())?;
                    let model = VZMacHardwareModel::initWithDataRepresentation(
                        VZMacHardwareModel::alloc(),
                        &NSData::with_bytes(&model),
                    )
                    .ok_or_else(missing)?;
                    if !model.isSupported() {
                        return Err(Error::unsupported("This macOS machine needs a newer version of macOS on this Mac."));
                    }
                    let id = read_or_create(&fw.join("machine-id"), || {
                        VZMacMachineIdentifier::new().dataRepresentation().to_vec()
                    })?;
                    let id = VZMacMachineIdentifier::initWithDataRepresentation(
                        VZMacMachineIdentifier::alloc(),
                        &NSData::with_bytes(&id),
                    )
                    .ok_or_else(missing)?;
                    let p = VZMacPlatformConfiguration::new();
                    p.setHardwareModel(&model);
                    p.setMachineIdentifier(&id);
                    p.setAuxiliaryStorage(Some(&VZMacAuxiliaryStorage::initWithURL(
                        VZMacAuxiliaryStorage::alloc(),
                        &*url(&fw.join("aux-storage"))?,
                    )));
                    v.setPlatform(&p);
                    v.setBootLoader(Some(&VZMacOSBootLoader::new()));
                    return Ok(());
                }
                #[cfg(not(target_arch = "aarch64"))]
                return Err(Error::unsupported("macOS machines need a Mac with Apple silicon."));
            }
            let p = VZGenericPlatformConfiguration::new();
            let id = read_or_create(&fw.join("machine-id"), || {
                VZGenericMachineIdentifier::new().dataRepresentation().to_vec()
            })?;
            let id = VZGenericMachineIdentifier::initWithDataRepresentation(
                VZGenericMachineIdentifier::alloc(),
                &NSData::with_bytes(&id),
            )
            .ok_or_else(|| Error::corrupt("The machine's identity file is damaged."))?;
            p.setMachineIdentifier(&id);
            if c.processor.nested {
                if !(available!(macos = 15.0) && VZGenericPlatformConfiguration::isNestedVirtualizationSupported()) {
                    return Err(Error::unsupported(
                        "Nested virtualization needs macOS 15 and an M3 or newer. Turn it off for this machine.",
                    ));
                }
                p.setNestedVirtualizationEnabled(true);
            }
            v.setPlatform(&p);
            match &c.boot {
                Boot::Linux { kernel, initrd, command_line } => {
                    let b = VZLinuxBootLoader::initWithKernelURL(
                        VZLinuxBootLoader::alloc(),
                        &*url(&self.dir.resolve(kernel)?)?,
                    );
                    b.setCommandLine(&NSString::from_str(command_line));
                    if let Some(i) = initrd {
                        b.setInitialRamdiskURL(Some(&*url(&self.dir.resolve(i)?)?));
                    }
                    v.setBootLoader(Some(&b));
                }
                _ => {
                    let f = fw.join("efi-vars");
                    let u = url(&f)?;
                    let store = if f.is_file() {
                        VZEFIVariableStore::initWithURL(VZEFIVariableStore::alloc(), &u)
                    } else {
                        VZEFIVariableStore::initCreatingVariableStoreAtURL_options_error(
                            VZEFIVariableStore::alloc(),
                            &u,
                            VZEFIVariableStoreInitializationOptions::empty(),
                        )
                        .map_err(|e| failure("The machine's firmware could not be created.", &e))?
                    };
                    let b = VZEFIBootLoader::new();
                    b.setVariableStore(Some(&store));
                    v.setBootLoader(Some(&b));
                }
            }
        }
        Ok(())
    }

    unsafe fn storage(&self, v: &VZVirtualMachineConfiguration) -> Result<()> {
        let mut all: Vec<Retained<VZStorageDeviceConfiguration>> = Vec::new();
        // Linux guests have lost data with the automatic mode, so UTM and other
        // projects ask for the cached one explicitly. We follow them.
        let caching = if self.config.guest == GuestOs::MacOs {
            VZDiskImageCachingMode::Automatic
        } else {
            VZDiskImageCachingMode::Cached
        };
        for d in &self.config.drives {
            let Some(p) = &d.path else { continue };
            let p = self.dir.resolve(p)?;
            let sync = match d.durability {
                Durability::Full => VZDiskImageSynchronizationMode::Full,
                Durability::Fsync => VZDiskImageSynchronizationMode::Fsync,
                Durability::None => VZDiskImageSynchronizationMode::None,
            };
            unsafe {
                let a = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
                    VZDiskImageStorageDeviceAttachment::alloc(),
                    &*url(&p)?,
                    d.read_only || d.kind == DriveKind::Dvd,
                    caching,
                    sync,
                )
                .map_err(|e| failure(&format!("{} cannot be used.", p.display()), &e))?;
                all.push(match (d.kind, d.bus) {
                    (DriveKind::Dvd, _) | (_, Bus::Usb) => VZUSBMassStorageDeviceConfiguration::initWithAttachment(
                        VZUSBMassStorageDeviceConfiguration::alloc(),
                        &a,
                    )
                    .into_super(),
                    (_, Bus::Nvme) => {
                        if !available!(macos = 14.0) {
                            return Err(Error::unsupported("NVMe disks need macOS 14 or newer. Use virtio instead."));
                        }
                        VZNVMExpressControllerDeviceConfiguration::initWithAttachment(
                            VZNVMExpressControllerDeviceConfiguration::alloc(),
                            &a,
                        )
                        .into_super()
                    }
                    // Refused before the start, so this is never reached.
                    (DriveKind::Floppy, _) | (_, Bus::Ide) => {
                        return Err(Error::unsupported("Apple's engine has no IDE or floppy drives."));
                    }
                    (_, Bus::Virtio) => VZVirtioBlockDeviceConfiguration::initWithAttachment(
                        VZVirtioBlockDeviceConfiguration::alloc(),
                        &a,
                    )
                    .into_super(),
                });
            }
        }
        unsafe { v.setStorageDevices(&NSArray::from_retained_slice(&all)) };
        Ok(())
    }

    unsafe fn network(&self, v: &VZVirtualMachineConfiguration, switches: &[Option<Switch>]) -> Result<()> {
        let mut all: Vec<Retained<VZNetworkDeviceConfiguration>> = Vec::new();
        let ports = self.ports.lock().unwrap();
        for (n, s) in self.config.nics.iter().zip(switches) {
            unsafe {
                let d = VZVirtioNetworkDeviceConfiguration::new();
                let mac = VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(&n.mac.replace('-', ":")))
                    .ok_or_else(|| Error::invalid(format!("macOS does not accept the MAC address {}.", n.mac)))?;
                d.setMACAddress(&mac);
                match s {
                    None => {}
                    Some(s) if s.kind == SwitchKind::Nat => d.setAttachment(Some(&VZNATNetworkDeviceAttachment::new())),
                    Some(s) => {
                        let Some(port) = ports.get(&n.id) else {
                            let i = native_bridge(n, s).ok_or_else(|| Error::new("switch", "The switch is gone."))?;
                            d.setAttachment(Some(&VZBridgedNetworkDeviceAttachment::initWithInterface(
                                VZBridgedNetworkDeviceAttachment::alloc(),
                                &i,
                            )));
                            all.push(d.into_super());
                            continue;
                        };
                        let h = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                            NSFileHandle::alloc(),
                            port.socket.as_raw_fd(),
                            false,
                        );
                        d.setAttachment(Some(&VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
                            VZFileHandleNetworkDeviceAttachment::alloc(),
                            &h,
                        )));
                    }
                }
                all.push(d.into_super());
            }
        }
        unsafe { v.setNetworkDevices(&NSArray::from_retained_slice(&all)) };
        Ok(())
    }

    unsafe fn shares(&self, v: &VZVirtualMachineConfiguration) -> Result<()> {
        let mut all: Vec<Retained<VZDirectorySharingDeviceConfiguration>> = Vec::new();
        unsafe {
            for s in &self.config.shares {
                if !s.path.is_dir() {
                    return Err(Error::not_found(format!("The shared folder {} does not exist.", s.path.display())));
                }
                let f = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                    VZVirtioFileSystemDeviceConfiguration::alloc(),
                    &NSString::from_str(&s.tag),
                );
                let d = VZSharedDirectory::initWithURL_readOnly(VZSharedDirectory::alloc(), &*url(&s.path)?, s.read_only);
                f.setShare(Some(&VZSingleDirectoryShare::initWithDirectory(VZSingleDirectoryShare::alloc(), &d)));
                all.push(f.into_super());
            }
            if self.config.rosetta {
                #[cfg(target_arch = "aarch64")]
                {
                    let r = VZLinuxRosettaDirectoryShare::initWithError(VZLinuxRosettaDirectoryShare::alloc()).map_err(|_| {
                        Error::state(
                            "Rosetta is not installed on this Mac. Run \"softwareupdate --install-rosetta\" in Terminal first.",
                        )
                    })?;
                    let f = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                        VZVirtioFileSystemDeviceConfiguration::alloc(),
                        &NSString::from_str("rosetta"),
                    );
                    f.setShare(Some(&r));
                    all.push(f.into_super());
                }
                #[cfg(not(target_arch = "aarch64"))]
                return Err(Error::unsupported("Rosetta needs a Mac with Apple silicon."));
            }
            v.setDirectorySharingDevices(&NSArray::from_retained_slice(&all));
        }
        Ok(())
    }

    /// Saved memory needs the same devices again, so the settings say which ones
    /// the machine has.
    fn remember_devices(&self) -> Result<()> {
        let mut c = self.dir.load()?;
        let has = (self.clipboard_devices.load(Ordering::Relaxed), self.usb_port.load(Ordering::Relaxed));
        if (c.clipboard_devices, c.usb_port) != has {
            (c.clipboard_devices, c.usb_port) = has;
            self.dir.save(&c)?;
        }
        Ok(())
    }

    /// Starts an operation on the main thread and waits here until it is done.
    fn wait(
        &self,
        what: &str,
        begin: impl FnOnce(&VZVirtualMachine, &DynBlock<dyn Fn(*mut NSError)>) + Send,
    ) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        on_main(move |_| {
            with_vm(|vm| {
                let b = RcBlock::new(move |e: *mut NSError| {
                    // SAFETY: null or a valid error for the length of the call.
                    let _ = tx.send(unsafe { e.as_ref() }.map(|e| failure("", e).message));
                });
                begin(vm, &b);
            })
        })?;
        match rx.recv() {
            Ok(None) => Ok(()),
            Ok(Some(e)) => Err(Error::new("apple", format!("{what}{e}"))),
            Err(_) => Err(Error::new("apple", format!("{what} macOS gave no answer."))),
        }
    }

    fn vm_state(&self) -> Option<VZVirtualMachineState> {
        // SAFETY: on the main thread.
        on_main(|_| with_vm(|vm| unsafe { vm.state() }).ok().map(|s| s.0)).map(VZVirtualMachineState)
    }

    #[cfg(target_arch = "aarch64")]
    fn prepare_macos(&self, image: &Path) -> Result<()> {
        let fw = self.dir.firmware();
        let (tx, rx) = mpsc::channel();
        let file = image.to_path_buf();
        let aux = fw.join("aux-storage");
        let _ = std::fs::remove_file(&aux);
        let cpu = self.config.processor.count as usize;
        let memory = self.config.memory.ceiling_mib() * MIB;
        // SAFETY: called on the main thread; the pointers are null or valid.
        on_main(move |_| unsafe {
            let done = RcBlock::new(move |i: *mut VZMacOSRestoreImage, e: *mut NSError| {
                let r = (|| {
                    let i = i.as_ref().ok_or_else(|| {
                        e.as_ref().map_or_else(
                            || Error::invalid("The restore image cannot be read."),
                            |e| failure("The restore image cannot be read.", e),
                        )
                    })?;
                    let need = i.mostFeaturefulSupportedConfiguration().ok_or_else(|| {
                        Error::unsupported("This Mac cannot run that version of macOS. Update this Mac first.")
                    })?;
                    if cpu < need.minimumSupportedCPUCount() || memory < need.minimumSupportedMemorySize() {
                        return Err(Error::invalid(format!(
                            "This version of macOS needs at least {} processors and {} GB of memory.",
                            need.minimumSupportedCPUCount(),
                            need.minimumSupportedMemorySize().div_ceil(1 << 30)
                        )));
                    }
                    let model = need.hardwareModel();
                    VZMacAuxiliaryStorage::initCreatingStorageAtURL_hardwareModel_options_error(
                        VZMacAuxiliaryStorage::alloc(),
                        &*url(&aux)?,
                        &model,
                        VZMacAuxiliaryStorageInitializationOptions::empty(),
                    )
                    .map_err(|e| failure("The machine's firmware could not be created.", &e))?;
                    Ok(model.dataRepresentation().to_vec())
                })();
                let _ = tx.send(r);
            });
            VZMacOSRestoreImage::loadFileURL_completionHandler(&*url(&file)?, &done);
            Ok::<_, Error>(())
        })?;
        let model = rx.recv().map_err(|_| Error::new("apple", "macOS gave no answer."))??;
        std::fs::write(fw.join("hardware-model"), model)?;
        Ok(())
    }

    #[cfg(target_arch = "aarch64")]
    fn latest_image(&self, progress: &dyn Fn(f64)) -> Result<PathBuf> {
        let (tx, rx) = mpsc::channel();
        // SAFETY: called on the main thread; the pointers are null or valid.
        on_main(move |_| unsafe {
            let done = RcBlock::new(move |i: *mut VZMacOSRestoreImage, e: *mut NSError| {
                let _ = tx.send(match (i.as_ref(), e.as_ref()) {
                    (Some(i), _) => Ok(i.URL().absoluteString().map(|s| s.to_string()).unwrap_or_default()),
                    (_, Some(e)) => Err(failure("Apple's list of macOS versions is not available.", e)),
                    _ => Err(Error::new("apple", "Apple's list of macOS versions is not available.")),
                });
            });
            VZMacOSRestoreImage::fetchLatestSupportedWithCompletionHandler(&done);
        });
        let from = rx.recv().map_err(|_| Error::new("apple", "macOS gave no answer."))??;
        if !from.starts_with("https://") {
            return Err(Error::new("apple", "Apple's download address is not secure."));
        }
        let name = from.rsplit('/').next().filter(|n| n.ends_with(".ipsw")).unwrap_or("latest.ipsw");
        let folder = self.paths.downloads();
        std::fs::create_dir_all(&folder)?;
        let to = folder.join(name);
        if !to.is_file() {
            let mut report = |done: u64, total: u64| progress(done as f64 / total.max(1) as f64);
            let mut p = Progress { cancel: &AtomicBool::new(false), report: &mut report };
            boxolotl_core::web::download(&from, &to.with_extension("part"), &to, &mut p).map_err(|e| {
                Error::new("download", format!("macOS could not be downloaded. {} Start the machine again to continue.", e.message))
            })?;
        }
        Ok(to)
    }
}

impl Engine for Apple {
    fn start(&self, saved: Option<&Path>) -> Result<()> {
        // Left behind when the machine ended with the disc in.
        let _ = std::fs::remove_file(clipboard::disc_file(&self.dir));
        if saved.is_none() {
            self.clipboard_devices.store(clipboard::possible(&self.config), Ordering::Relaxed);
            self.usb_port.store(self.config.usb_drives && drives::possible(), Ordering::Relaxed);
        }
        self.build(saved.is_none())?;
        if saved.is_none() {
            self.remember_devices()?;
        }
        let Some(file) = saved else {
            // SAFETY: on the main thread.
            self.wait("The machine could not start.", |vm, done| unsafe { vm.startWithCompletionHandler(done) })?;
            fit_now();
            return Ok(());
        };
        self.can_save()?;
        let u = Restore(file.to_path_buf());
        // SAFETY: on the main thread.
        self.wait("The saved state could not be restored.", move |vm, done| unsafe {
            if let Ok(u) = url(&u.0) {
                vm.restoreMachineStateFromURL_completionHandler(&u, done);
            }
        })?;
        self.resume()
    }

    fn pause(&self) -> Result<()> {
        // SAFETY: on the main thread, here and below.
        self.wait("The machine could not be paused.", |vm, done| unsafe { vm.pauseWithCompletionHandler(done) })
    }
    fn resume(&self) -> Result<()> {
        self.wait("The machine could not continue.", |vm, done| unsafe { vm.resumeWithCompletionHandler(done) })
    }
    fn power_button(&self) -> Result<()> {
        on_main(|_| {
            with_vm(|vm| unsafe { vm.requestStopWithError() }.map_err(|e| failure("The guest cannot be asked to stop.", &e)))
        })?
    }
    fn turn_off(&self) -> Result<()> {
        if self.vm_state().is_none_or(|s| matches!(s, VZVirtualMachineState::Stopped | VZVirtualMachineState::Error)) {
            return Ok(());
        }
        self.wait("The machine could not be turned off.", |vm, done| unsafe { vm.stopWithCompletionHandler(done) })
    }
    fn reset(&self) -> Result<()> {
        self.turn_off()?;
        self.wait("The machine could not start again.", |vm, done| unsafe { vm.startWithCompletionHandler(done) })?;
        drives::after_reset();
        fit_now();
        Ok(())
    }
    fn can_save(&self) -> Result<()> {
        self.no_save.lock().unwrap().clone().map_or(Ok(()), |e| Err(Error::unsupported(e)))
    }
    fn save(&self, to: &Path) -> Result<()> {
        self.remember_devices()?;
        let _ = std::fs::remove_file(to);
        let to = to.to_path_buf();
        self.wait("The machine's memory could not be saved.", move |vm, done| unsafe {
            if let Ok(u) = url(&to) {
                vm.saveMachineStateToURL_completionHandler(&u, done);
            }
        })
    }
    fn connect(&self) -> Result<()> {
        let keys = self.paths.settings().unwrap_or_default().capture_system_keys;
        let c = self.dir.load().unwrap_or_else(|_| self.config.clone());
        on_main(|mtm| show(mtm, &c, keys))
    }

    fn type_text(&self, text: &str) -> Result<()> {
        let strokes = on_main(layout).strokes(text, self.config.guest == GuestOs::MacOs)?;
        let _typing = begin_typing(|| self.connect())?;
        for s in strokes {
            hands_off()?;
            for k in s.keys() {
                on_main(|_| press(k, s.text))?;
                std::thread::sleep(KEY_PACE);
            }
        }
        Ok(())
    }

    fn set_memory(&self, mib: u64) -> Result<()> {
        on_main(|_| {
            with_vm(|vm| unsafe {
                for d in vm.memoryBalloonDevices().iter() {
                    if let Ok(d) = d.downcast::<VZVirtioTraditionalMemoryBalloonDevice>() {
                        d.setTargetVirtualMachineMemorySize(mib * MIB);
                    }
                }
            })
        })
    }

    fn apply(&self, old: &VmConfig, new: &VmConfig) -> Result<()> {
        crate::qemu::apply_policies(&self.ports.lock().unwrap(), old, new)?;
        if old.display.zoom != new.display.zoom {
            zoom_chosen(new.display.zoom);
        }
        match self.helper.load(Ordering::Relaxed) {
            pid if pid != 0 && old.processor.weight != new.processor.weight => {
                crate::qemu::set_weight(pid, &new.processor)
            }
            _ => Ok(()),
        }
    }

    fn addresses(&self, mac: &str) -> Vec<Ipv4Addr> {
        use boxolotl_core::net::address;
        let mut all = address::from_leases(&std::fs::read_to_string(address::LEASES).unwrap_or_default(), mac);
        // A guest that gives the DHCP server a name instead of its MAC address
        // is only known to whoever talked to it.
        if all.is_empty()
            && let Ok(o) = std::process::Command::new("/usr/sbin/arp").arg("-an").output()
        {
            all = address::from_neighbours(&String::from_utf8_lossy(&o.stdout), mac);
        }
        all
    }

    /// Only an open window has a picture: nothing is drawn without one.
    fn picture(&self) -> Result<crate::picture::Picture> {
        let file = self.paths.run_dir().join(format!("p-{}.png", self.config.id.simple()));
        let to = file.clone();
        on_main(move |_| {
            UI.with_borrow(|ui| {
                let window = ui.as_ref().and_then(|u| u.window.as_ref()).filter(|w| w.isVisible())?;
                let view = window.contentView()?;
                let area = view.bounds();
                let image = view.bitmapImageRepForCachingDisplayInRect(area)?;
                view.cacheDisplayInRect_toBitmapImageRep(area, &image);
                // SAFETY: an empty dictionary is a valid set of properties.
                let png = unsafe {
                    image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
                }?;
                std::fs::write(&to, png.to_vec()).ok()
            })
        })
        .ok_or_else(crate::picture::none)?;
        crate::picture::thumbnail(&file)
    }

    fn clipboard(&self) -> Option<boxolotl_core::ipc::Clipboard> {
        let connected = self.clipboard_devices.load(Ordering::Relaxed);
        clipboard::possible(&self.config).then(|| match connected {
            true => clipboard::state(boxolotl_clipboard::VERSION),
            false => boxolotl_core::ipc::Clipboard::NextStart,
        })
    }

    fn drive_port(&self, c: &VmConfig) -> DrivePort {
        if self.clipboard_devices.load(Ordering::Relaxed) || self.usb_port.load(Ordering::Relaxed) {
            DrivePort::Ready
        } else if !drives::possible() {
            DrivePort::TooOld
        } else if c.usb_drives {
            DrivePort::NextStart
        } else {
            DrivePort::Off
        }
    }
    fn plug_drive(&self, d: &UsbDrive, file: File, read_only: bool) -> Result<()> {
        drives::plug(&d.id, file, read_only)
    }
    fn unplug_drive(&self, id: &str) -> Result<()> {
        drives::unplug(id)
    }
    fn has_drive(&self, id: &str) -> bool {
        drives::has(id)
    }

    fn insert_clipboard_disc(&self) -> Result<()> {
        if !self.config.clipboard {
            return Err(crate::engine::clipboard_is_off());
        }
        if !clipboard::possible(&self.config) {
            return Err(Error::unsupported("The shared clipboard needs macOS 15 or newer on this Mac."));
        }
        if !self.clipboard_devices.load(Ordering::Relaxed) {
            return Err(Error::state(
                "This machine was started without the connection for it. Shut it down, not just save it, and start it again.",
            ));
        }
        clipboard::insert(&clipboard::disc_file(&self.dir))
    }

    fn usage(&self) -> Usage {
        let mut pid = self.helper.load(Ordering::Relaxed);
        if pid == 0 {
            pid = find_helper().unwrap_or(0);
            self.helper.store(pid, Ordering::Relaxed);
            if pid != 0 && self.config.processor.niceness() > 0 {
                let _ = crate::qemu::set_weight(pid, &self.config.processor);
            }
        }
        if pid == 0 { Usage::default() } else { self.meter.lock().unwrap().read(pid, self.config.processor.count) }
    }

    fn agent(&self) -> Option<Box<dyn Link>> {
        Some(Box::new(AgentLink {
            from: self.agent.from_guest.try_clone().ok()?,
            to: self.agent.to_guest.try_clone().ok()?,
            patience: Patience::default(),
        }))
    }

    #[cfg(target_arch = "aarch64")]
    fn install(&self, image: &Path, progress: &dyn Fn(f64)) -> Result<()> {
        // Downloading is about half of the wait when it is needed.
        let (image, base) = if image == Path::new("latest") {
            (self.latest_image(&|p| progress(p * 0.5))?, 0.5)
        } else {
            (image.to_path_buf(), 0.0)
        };
        self.prepare_macos(&image)?;
        self.build(true)?;
        let (tx, rx) = mpsc::channel();
        thread_local!(static INSTALLER: RefCell<Option<Retained<VZMacOSInstaller>>> = const { RefCell::new(None) });
        let file = image.clone();
        on_main(move |_| {
            with_vm(|vm| unsafe {
                let i = VZMacOSInstaller::initWithVirtualMachine_restoreImageURL(VZMacOSInstaller::alloc(), vm, &*url(&file)?);
                let done = RcBlock::new(move |e: *mut NSError| {
                    let _ = tx.send(e.as_ref().map(|e| failure("", e).message));
                });
                i.installWithCompletionHandler(&done);
                INSTALLER.set(Some(i));
                Ok::<_, Error>(())
            })
        })??;
        let r = loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(None) => break Ok(()),
                Ok(Some(e)) => break Err(Error::new("apple", e)),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Error::new("apple", "The installer stopped.")),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let p = on_main(|_| {
                        INSTALLER.with_borrow(|i| i.as_ref().map_or(0.0, |i| unsafe { i.progress() }.fractionCompleted()))
                    });
                    progress(base + p * (1.0 - base));
                }
            }
        };
        on_main(|_| INSTALLER.set(None));
        r?;
        self.turn_off()
    }
}

/// The framework's helper process that belongs to this worker.
fn find_helper() -> Option<u32> {
    // SAFETY: the symbol has had this signature since macOS 10.14; it is looked
    // up at run time, so a system without it only loses the load display.
    let owner: unsafe extern "C" fn(libc::pid_t) -> libc::pid_t = unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr());
        if f.is_null() {
            return None;
        }
        std::mem::transmute::<*mut libc::c_void, _>(f)
    };
    let me = std::process::id() as libc::pid_t;
    // SAFETY: takes any number.
    let mine = unsafe { owner(me) };
    crate::qemu::Meter::named("com.apple.Virtualization.VirtualMachine")
        .into_iter()
        // SAFETY: as above.
        .filter(|p| [me, mine].contains(&unsafe { owner(*p as libc::pid_t) }))
        // A worker's helper starts right after the worker itself.
        .filter(|p| *p > me as u32)
        .min()
}

// ---- The window --------------------------------------------------------------

/// Shows the screen of a QEMU machine. An error means that there is no window.
pub fn show_qemu(c: &VmConfig, dial: viewer::Dial) -> Result<()> {
    // Not on the main thread, because QEMU may take its time.
    let link = if on_main(|_| viewer::is_connected()) { None } else { Some(dial()?) };
    on_main(|mtm| {
        let screen = viewer::screen(mtm, dial, &c.display);
        UI.with_borrow_mut(|u| {
            u.get_or_insert_with(|| {
                // Only Apple's machines have something to tell.
                let delegate = Delegate::new(mtm, Arc::new(|_| {}));
                let follows = c.resizes() && c.display.auto_resize;
                Ui::new(Screen::Qemu(screen.clone()), delegate, c.display.clone(), follows)
            });
        });
        show(mtm, c, false)?;
        link.map_or(Ok(()), |l| screen.attach(l))
    })
}

/// How large a window can be for a guest's screen of this size.
fn window_size(mtm: MainThreadMarker, mut w: f64, mut h: f64, retina: bool) -> NSSize {
    if let Some(s) = NSScreen::mainScreen(mtm) {
        let room = s.visibleFrame().size;
        if retina {
            w /= s.backingScaleFactor();
            h /= s.backingScaleFactor();
        }
        let fit = (room.width * 0.85 / w).min(room.height * 0.85 / h).min(1.0);
        w *= fit;
        h *= fit;
    }
    NSSize::new(w, h)
}

/// The guest was just asked for another size of its screen, in Boxolotl itself.
/// The window follows, so that it does not ask for its own size again.
pub fn size_chosen(d: &Display) {
    // In a test there is no window, and nobody serves the main thread.
    if cfg!(test) {
        return;
    }
    let size = (d.width, d.height);
    on_main(|mtm| {
        let window = UI.with_borrow_mut(|u| {
            let ui = u.as_mut()?;
            (ui.display.width, ui.display.height) = size;
            ui.chosen = Some(size);
            if let Screen::Qemu(s) = &ui.screen {
                s.was_asked(size);
            }
            ui.window.clone()
        });
        let Some(w) = window.filter(|w| !w.styleMask().contains(NSWindowStyleMask::FullScreen)) else { return };
        let zoom = f64::from(d.percent()) / 100.0;
        w.setContentSize(window_size(mtm, f64::from(d.width) * zoom, f64::from(d.height) * zoom, false));
        let Some(view) = w.contentView() else { return };
        UI.with_borrow_mut(|u| {
            if let Some(ui) = u {
                ui.opened = view.bounds().size;
            }
        });
    });
}

fn show(mtm: MainThreadMarker, c: &VmConfig, capture_keys: bool) -> Result<()> {
    UI.with_borrow_mut(|ui| {
        let ui = ui.as_mut().ok_or_else(|| Error::state("The machine is not running."))?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        if ui.window.is_none() {
            let retina = c.guest == GuestOs::MacOs;
            let size = window_size(mtm, c.display.width.into(), c.display.height.into(), retina);
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
            // SAFETY: a normal window that this process keeps, so it must not
            // release itself when closed.
            unsafe {
                let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    frame,
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Miniaturizable
                        | NSWindowStyleMask::Resizable,
                    NSBackingStoreType::Buffered,
                    false,
                );
                window.setReleasedWhenClosed(false);
                let view: Retained<NSView> = match &ui.screen {
                    Screen::Apple(vm) => {
                        let view = VZVirtualMachineView::initWithFrame(VZVirtualMachineView::alloc(mtm), frame);
                        view.setVirtualMachine(Some(vm));
                        view.setCapturesSystemKeys(capture_keys);
                        // It gives the guest every pixel of a Retina screen, which
                        // only macOS guests know how to use.
                        if c.display.auto_resize && !ui.follows && available!(macos = 14.0) {
                            view.setAutomaticallyReconfiguresDisplay(true);
                        }
                        view.into_super()
                    }
                    Screen::Qemu(view) => view.clone().into_super(),
                };
                // Shows around the guest's screen when its shape is different.
                window.setBackgroundColor(Some(&NSColor::blackColor()));
                window.setContentView(Some(&view));
                window.makeFirstResponder(Some(&view));
                ui.opened = view.bounds().size;
                window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
                window.setContentMinSize(NSSize::new(320.0, 200.0));
                window.setDelegate(Some(ProtocolObject::from_ref(&*ui.delegate)));
                window.center();
                ui.window = Some(window);
            }
        }
        if let Some(w) = &ui.window {
            w.setTitle(&NSString::from_str(&c.name));
            if w.isMiniaturized() {
                w.deminiaturize(None);
            }
            w.makeKeyAndOrderFront(None);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
        fit_screen(ui);
        Ok(())
    })
}

/// Gives the guest a screen that fills its window at the chosen zoom.
fn fit_screen(ui: &Ui) {
    if !ui.follows {
        return;
    }
    let d = &ui.display;
    // A text console keeps the size it started with, and a smaller screen cuts
    // it off. So opening the window must not change anything: until its user
    // resizes it, the configured size counts.
    let area = ui.window.as_ref().and_then(|w| w.contentView()).map(|v| v.bounds().size).filter(|a| *a != ui.opened);
    let (w, h) = match area {
        Some(a) => d.guest_size(a.width, a.height),
        None if let Some(chosen) = ui.chosen => chosen,
        None if d.percent() == 100 => (d.width, d.height),
        None => d.guest_size(d.width.into(), d.height.into()),
    };
    let vm = match &ui.screen {
        Screen::Apple(vm) => vm,
        Screen::Qemu(s) => return s.ask_size((w, h)),
    };
    let size = NSSize::new(w.into(), h.into());
    // SAFETY: on the main thread, which runs the machine's queue; macOS 14 was
    // checked for `follows`.
    unsafe {
        for screen in vm.graphicsDevices().iter().flat_map(|g| g.displays().to_vec()) {
            if screen.sizeInPixels() != size
                && let Err(e) = screen.reconfigureWithSizeInPixels_error(size)
            {
                eprintln!("{}", failure(&format!("The guest's screen cannot be {w} x {h}."), &e).message);
            }
        }
    }
}

/// Right after a start, so that the guest's system finds the size when it looks.
fn fit_now() {
    on_main(|_| {
        UI.with_borrow(|u| {
            if let Some(ui) = u {
                fit_screen(ui);
            }
        });
    });
}

/// Waits until the window has stopped moving: guests take a moment to change.
fn fit_soon() {
    let n = RESIZES.get() + 1;
    RESIZES.set(n);
    let Ok(when) = DispatchTime::try_from(Duration::from_millis(250)) else { return };
    let _ = DispatchQueue::main().after(when, move || {
        if RESIZES.get() == n {
            UI.with(|u| {
                if let Ok(u) = u.try_borrow()
                    && let Some(ui) = &*u
                {
                    fit_screen(ui);
                }
            });
        }
    });
}

fn can_choose(item: &NSMenuItem) -> bool {
    let display = UI.with(|u| Some(u.try_borrow().ok()?.as_ref().filter(|u| u.follows)?.display.clone()));
    let Some(d) = display else { return false };
    let now = d.percent();
    let action = item.action();
    if action == Some(sel!(boxolotlZoom:)) {
        let on = item.tag() == now as isize;
        item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        true
    } else if action == Some(sel!(boxolotlLarger:)) {
        d.next_zoom(true) != now
    } else if action == Some(sel!(boxolotlSmaller:)) {
        d.next_zoom(false) != now
    } else {
        now != 100
    }
}

/// Somebody chose another zoom in Boxolotl itself.
pub fn zoom_chosen(zoom: u32) {
    // As above.
    if !cfg!(test) {
        on_main(|_| set_zoom(|_| zoom));
    }
}

/// Returns the new zoom if it changed.
fn set_zoom(to: impl FnOnce(&Display) -> u32) -> Option<u32> {
    UI.with_borrow_mut(|ui| {
        let ui = ui.as_mut().filter(|u| u.follows)?;
        let zoom = to(&ui.display);
        if zoom == ui.display.zoom {
            return None;
        }
        ui.display.zoom = zoom;
        ui.chosen = None;
        fit_screen(ui);
        Some(zoom)
    })
}

// ---- Copy and paste ----------------------------------------------------------

/// Text is being typed into the guest, and someone wants that to end.
static TYPING: AtomicBool = AtomicBool::new(false);
static ENOUGH: AtomicBool = AtomicBool::new(false);
const STOPPED: &str = "stopped";

pub struct Typing;
impl Drop for Typing {
    fn drop(&mut self) {
        TYPING.store(false, Ordering::Release);
    }
}

/// Text will be typed until the answer is dropped. Whoever pastes from outside
/// the machine's window should see where it goes, so `open` shows it.
pub fn begin_typing(open: impl FnOnce() -> Result<()>) -> Result<Typing> {
    if TYPING.swap(true, Ordering::AcqRel) {
        return Err(Error::state("The last text is still being typed."));
    }
    let typing = Typing;
    ENOUGH.store(false, Ordering::Release);
    if !on_main(|_| window_is_open()) {
        open()?;
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(typing)
}

fn key_event(kind: NSEventType, flags: NSEventModifierFlags, window: isize, text: &str, code: u16) -> Option<Retained<NSEvent>> {
    let text = NSString::from_str(text);
    let now = NSProcessInfo::processInfo().systemUptime();
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        kind, NSPoint::new(0.0, 0.0), flags, now, window, None, &text, &text, false, code,
    )
}

/// What the keys of this Mac write at the moment.
fn layout(_: MainThreadMarker) -> Layout {
    Layout::read(|code, shift, option| {
        let mut held = NSEventModifierFlags::empty();
        held.set(NSEventModifierFlags::Shift, shift);
        held.set(NSEventModifierFlags::Option, option);
        let event = key_event(NSEventType::KeyDown, NSEventModifierFlags::empty(), 0, " ", code)?;
        let text = event.charactersByApplyingModifiers(held)?.to_string();
        let mut all = text.chars();
        match (all.next(), all.next()) {
            (Some(c), None) => Some(c),
            // Accents that wait for a letter write nothing by themselves.
            _ => None,
        }
    })
}

/// Shift or Option going down or up. Apple's view only believes these when they
/// look like they come from a keyboard, down to the bits in `flags`.
fn held_event(code: u16, down: bool, flags: NSEventModifierFlags) -> Option<Retained<NSEvent>> {
    let event = CGEvent::new_keyboard_event(None, code, down)?;
    CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&event), CGEventFlags::from_bits_retain(flags.bits() as u64));
    NSEvent::eventWithCGEvent(&event)
}

/// Gives the machine's window one key press, as if it came from the keyboard.
fn press(k: Key, text: char) -> Result<()> {
    // Which of the two Shift or Option keys it is, as real keyboards tell, and
    // the bit that is always set.
    const LEFT_SHIFT: usize = 0x2;
    const LEFT_OPTION: usize = 0x20;
    let mut flags = NSEventModifierFlags::from_bits_retain(CGEventFlags::MaskNonCoalesced.bits() as usize);
    if k.shift {
        flags |= NSEventModifierFlags::Shift | NSEventModifierFlags::from_bits_retain(LEFT_SHIFT);
    }
    if k.option {
        flags |= NSEventModifierFlags::Option | NSEventModifierFlags::from_bits_retain(LEFT_OPTION);
    }
    let window = UI
        .with_borrow(|u| u.as_ref().and_then(|u| u.window.clone()))
        .ok_or_else(|| Error::state("The machine is not running."))?;
    let text = if text == '\n' { "\r".into() } else { text.to_string() };
    let event = match (k.is_held(), k.down) {
        (true, down) => held_event(k.code, down, flags),
        (_, true) => key_event(NSEventType::KeyDown, flags, window.windowNumber(), &text, k.code),
        _ => key_event(NSEventType::KeyUp, flags, window.windowNumber(), &text, k.code),
    };
    let (Some(view), Some(event)) = (window.contentView(), event) else {
        return Err(Error::new("apple", "macOS could not make a key press."));
    };
    match (k.is_held(), k.down) {
        (true, _) => view.flagsChanged(&event),
        (_, true) => view.keyDown(&event),
        _ => view.keyUp(&event),
    }
    Ok(())
}

/// Waits until nobody holds ⌘ or a key like it: with it, the guest would take
/// each letter for a shortcut.
pub fn hands_off() -> Result<()> {
    use NSEventModifierFlags as F;
    for i in 0..500 {
        if ENOUGH.load(Ordering::Acquire) {
            return Err(Error::new(STOPPED, "Pasting was stopped."));
        }
        let held = on_main(|_| NSEvent::modifierFlags_class());
        if held.contains(F::CapsLock) {
            return Err(Error::state("Caps Lock is on, so the text would arrive wrong. Turn it off and paste again."));
        }
        if !held.intersects(F::Shift | F::Control | F::Option | F::Command) {
            if i > 0 {
                // The window hears of it a moment later.
                std::thread::sleep(Duration::from_millis(60));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(Error::state("A key like ⌘ or Shift is held down. Let go of it and paste again."))
}

/// Shows a question or a message in the machine's window. `then` gets the
/// number of the chosen button, from 0.
fn sheet(a: &NSAlert, then: impl Fn(isize) + 'static) {
    let Some(window) = UI.with_borrow(|u| u.as_ref().and_then(|u| u.window.clone())) else { return };
    let done = RcBlock::new(move |r: NSModalResponse| then(r - NSAlertFirstButtonReturn));
    a.beginSheetModalForWindow_completionHandler(&window, Some(&done));
}

fn alert(mtm: MainThreadMarker, title: &str, text: &str) -> Retained<NSAlert> {
    let a = NSAlert::new(mtm);
    a.setMessageText(&NSString::from_str(title));
    a.setInformativeText(&NSString::from_str(text));
    a
}

fn paste(machine: Arc<Machine>, text: String) {
    std::thread::spawn(move || {
        if let Err(e) = machine.type_text(&text)
            && e.code != STOPPED
        {
            on_main(|mtm| sheet(&alert(mtm, "Pasting did not work", &e.message), |_| {}));
        }
    });
}

/// Whether the machine's window is open and asks nothing.
fn window_is_free() -> bool {
    UI.with(|u| {
        let u = u.try_borrow().ok();
        let window = u.as_ref().and_then(|u| u.as_ref()?.window.as_ref());
        window.is_some_and(|w| w.isVisible() && w.attachedSheet().is_none())
    })
}

/// The text of the guest's screen, to choose from.
fn offer(mtm: MainThreadMarker, text: &str) {
    let area = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 380.0));
    let far = NSSize::new(1e7, 1e7);
    let view = NSTextView::initWithFrame(NSTextView::alloc(mtm), area);
    view.setEditable(false);
    // SAFETY: a constant of AppKit.
    view.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular })));
    // Long lines stay lines.
    view.setMaxSize(far);
    view.setHorizontallyResizable(true);
    // SAFETY: on the main thread, as all of this.
    if let Some(c) = unsafe { view.textContainer() } {
        c.setWidthTracksTextView(false);
        c.setContainerSize(far);
    }
    view.setString(&NSString::from_str(text));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(true);
    scroll.setDocumentView(Some(&view));
    let a = alert(mtm, "Text on the screen", "Copy takes what you select, or everything if you select nothing.");
    a.addButtonWithTitle(&NSString::from_str("Copy"));
    a.addButtonWithTitle(&NSString::from_str("Cancel"));
    a.setAccessoryView(Some(&scroll));
    a.window().setInitialFirstResponder(Some(&view));
    // The newest lines are at the end.
    view.scrollRangeToVisible(NSRange::new(view.string().length(), 0));
    sheet(&a, move |button| {
        if button == 0 {
            let shown: &NSText = &view;
            let (all, part) = (shown.string(), shown.selectedRange());
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            let text = if part.length > 0 { all.substringWithRange(part) } else { all };
            // SAFETY: a constant of AppKit.
            board.setString_forType(&text, unsafe { NSPasteboardTypeString });
        }
    });
}

// ---- Quitting ----------------------------------------------------------------

thread_local! {
    /// When macOS last said that it is about to log out or shut down.
    static LEAVING: Cell<Option<Instant>> = const { Cell::new(None) };
    /// When the window was last closed.
    static HIDDEN: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Who wants this program to end.
enum Quits {
    /// macOS, to log out, restart or shut down.
    Mac,
    /// Someone who chose Quit in the Dock or in the Activity Monitor.
    Person,
    /// Another program. Some end every program whose last window was closed.
    Program(String),
}

fn who_quits() -> Quits {
    // From Apple's AERegistry.h and AEDataModel.h.
    const REASON: u32 = u32::from_be_bytes(*b"why?");
    const QUIT_ALL: u32 = u32::from_be_bytes(*b"quia");
    const SENDER: u32 = u32::from_be_bytes(*b"spid");
    if LEAVING.get().is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
        return Quits::Mac;
    }
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        // For worker.log: this should not happen.
        eprintln!("Something inside this program wants to quit it:");
        for line in NSThread::callStackSymbols().iter().take(20) {
            eprintln!("  {line}");
        }
        return Quits::Program("macOS".into());
    };
    // SAFETY: both take a four-character code and return a descriptor or nil,
    // and a descriptor's code is a number, 0 if it has none.
    let (reasons, sender): ([Option<Retained<NSAppleEventDescriptor>>; 2], Option<Retained<NSAppleEventDescriptor>>) = unsafe {
        (
            [msg_send![&event, attributeDescriptorForKeyword: REASON], msg_send![&event, paramDescriptorForKeyword: REASON]],
            msg_send![&event, attributeDescriptorForKeyword: SENDER],
        )
    };
    let stops = reasons.iter().flatten().any(|d| {
        // SAFETY: as above.
        let codes: [u32; 2] = unsafe { [msg_send![d, typeCodeValue], msg_send![d, enumCodeValue]] };
        codes.iter().any(|c| ![0, QUIT_ALL].contains(c))
    });
    if stops {
        return Quits::Mac;
    }
    let sender = sender.and_then(|d| NSRunningApplication::runningApplicationWithProcessIdentifier(d.int32Value()));
    let id = sender.as_ref().and_then(|s| s.bundleIdentifier()).map(|s| s.to_string()).unwrap_or_default();
    if ["com.apple.dock", "com.apple.ActivityMonitor"].contains(&id.as_str()) {
        return Quits::Person;
    }
    let name = sender.and_then(|s| s.localizedName()).map(|s| s.to_string());
    Quits::Program(name.unwrap_or_else(|| "Another program".into()))
}

/// The machine goes on without its window.
fn hide(window: &NSWindow) {
    HIDDEN.set(Some(Instant::now()));
    window.orderOut(None);
    viewer::window_is_seen(false);
}

fn window_is_open() -> bool {
    UI.with(|u| u.try_borrow().ok().and_then(|u| Some(u.as_ref()?.window.as_ref()?.isVisible()))).unwrap_or(false)
}

fn ask_to_quit(m: Arc<Machine>) {
    // The question needs the window. Without one, the machine is ending already.
    if m.handle(Request::Connect).is_err() {
        return;
    }
    let saves = m.can_save();
    on_main(|mtm| {
        if !window_is_free() {
            return;
        }
        let a = alert(
            mtm,
            "Keep this machine running?",
            if m.has_drives() {
                "It can run without its window. Click its icon in the Dock to see the screen again. It cannot be saved \
                 while it has a USB drive."
            } else {
                "It can run without its window. Click its icon in the Dock to see the screen again."
            },
        );
        a.addButtonWithTitle(&NSString::from_str("Keep Running"));
        a.addButtonWithTitle(&NSString::from_str(if saves { "Save and Quit" } else { "Shut Down and Quit" }));
        sheet(&a, move |button| {
            if button != 1 {
                // The question is still on the window at this point.
                DispatchQueue::main().exec_async(|| {
                    if let Some(w) = UI.with_borrow(|u| u.as_ref().and_then(|u| u.window.clone())) {
                        hide(&w);
                    }
                });
                return;
            }
            let m = m.clone();
            // The process ends by itself once the machine is saved or off.
            std::thread::spawn(move || {
                let (end, what) = if saves { (Request::Save, "saved") } else { (Request::ShutDown, "shut down") };
                if let Err(e) = m.handle(end) {
                    let title = format!("The machine was not {what} and keeps running");
                    on_main(|mtm| sheet(&alert(mtm, &title, &e.message), |_| {}));
                }
            });
        });
    });
}

// ---- Shortcuts ---------------------------------------------------------------

thread_local! {
    /// Whether the menus have shortcuts of their own, or the guest gets them all.
    static SHORTCUTS: Cell<bool> = const { Cell::new(false) };
    /// The key of a shortcut that is still held down.
    static TAKEN: Cell<Option<u16>> = const { Cell::new(None) };
}

define_class!(
    // SAFETY: NSApplication may be subclassed, and there is no Drop.
    #[unsafe(super(NSApplication))]
    #[thread_kind = MainThreadOnly]
    struct App;

    impl App {
        /// Apple's view of a machine takes every key press with ⌘ for the guest
        /// before the menus hear of it. This is the one place that comes first.
        /// Our own view gets its keys here too: AppKit tells no view when a key
        /// goes up while ⌘ is held.
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if let Some(key) = KeyPress::of(event) {
                if takes(self, event, key) {
                    viewer::used_command();
                    return;
                }
                if viewer::key(event, key) {
                    return;
                }
            }
            // SAFETY: the method that this one replaces.
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

/// What only the events of keys can tell.
#[derive(Clone, Copy)]
struct KeyPress {
    kind: NSEventType,
    code: u16,
    /// macOS repeats a key that is held down.
    again: bool,
}

impl KeyPress {
    /// macOS raises an exception when any other event is asked for its key, and
    /// that event then reaches nobody. In test 20, no click got to Windows that
    /// way. So this is the only place that asks: see clippy.toml.
    #[allow(clippy::disallowed_methods)]
    fn of(event: &NSEvent) -> Option<Self> {
        let kind = event.r#type();
        let again = match kind {
            NSEventType::KeyDown => event.isARepeat(),
            NSEventType::KeyUp | NSEventType::FlagsChanged => false,
            _ => return None,
        };
        Some(Self { kind, code: event.keyCode(), again })
    }
}

/// Whether a key press was a shortcut of ours, so that the guest gets none of it.
fn takes(app: &NSApplication, event: &NSEvent, key: KeyPress) -> bool {
    if !SHORTCUTS.get() || key.kind == NSEventType::FlagsChanged {
        return false;
    }
    let ours = TAKEN.get() == Some(key.code);
    if key.kind == NSEventType::KeyUp {
        if ours {
            TAKEN.set(None);
        }
        return ours;
    }
    // Holding the keys must not paste, and stop pasting, again and again.
    if key.again {
        return ours;
    }
    TAKEN.set(None);
    let front = UI.with(|u| u.try_borrow().ok().and_then(|u| Some(u.as_ref()?.window.as_ref()?.isKeyWindow())));
    let used = event.modifierFlags().contains(NSEventModifierFlags::Command)
        && front == Some(true)
        && app.mainMenu().is_some_and(|m| m.performKeyEquivalent(event));
    if used {
        TAKEN.set(Some(key.code));
    }
    used
}

struct AppIvars {
    machine: Arc<Machine>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppIvars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// When the Mac shuts down, it does not wait for programs without an icon
        /// in the Dock, not even while they save (seen in test 9). The icon also
        /// opens the window of a machine that nobody has looked at yet.
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            NSApplication::sharedApplication(self.mtm()).setActivationPolicy(NSApplicationActivationPolicy::Regular);
        }

        /// Logging out, shutting this Mac down, or Quit in the Dock.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            let m = self.ivars().machine.clone();
            let who = who_quits();
            if matches!(who, Quits::Mac) {
                // It ends the process itself once the machine is safe.
                std::thread::spawn(move || m.host_stopping());
                return NSApplicationTerminateReply::TerminateLater;
            }
            // Closing the window never ends the machine, whoever would like it to.
            let just_closed = HIDDEN.get().is_some_and(|t| t.elapsed() < Duration::from_secs(3));
            match who {
                Quits::Program(name) if just_closed || !window_is_open() => m.stays_on(&name),
                _ if just_closed => {}
                _ => drop(std::thread::spawn(move || ask_to_quit(m))),
            }
            NSApplicationTerminateReply::TerminateCancel
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn ends_with_window(&self, _app: &NSApplication) -> bool {
            false
        }

        /// A click on the icon in the Dock.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, visible: bool) -> bool {
            if !visible {
                let m = self.ivars().machine.clone();
                std::thread::spawn(move || m.handle(Request::Connect));
            }
            visible
        }
    }

    impl AppDelegate {
        #[unsafe(method(boxolotlMacStops:))]
        fn leaving(&self, _: &NSNotification) {
            LEAVING.set(Some(Instant::now()));
        }
        #[unsafe(method(boxolotlNormal:))]
        fn normal(&self, _: Option<&AnyObject>) {
            self.zoom(|_| 100);
        }
        #[unsafe(method(boxolotlLarger:))]
        fn larger(&self, _: Option<&AnyObject>) {
            self.zoom(|d| d.next_zoom(true));
        }
        #[unsafe(method(boxolotlSmaller:))]
        fn smaller(&self, _: Option<&AnyObject>) {
            self.zoom(|d| d.next_zoom(false));
        }
        #[unsafe(method(boxolotlZoom:))]
        fn percent(&self, item: &NSMenuItem) {
            let percent = item.tag() as u32;
            self.zoom(|_| percent);
        }
        /// Only when nothing in front has something to copy by itself.
        #[unsafe(method(copy:))]
        fn copy_screen(&self, _: Option<&AnyObject>) {
            let m = self.ivars().machine.clone();
            std::thread::spawn(move || {
                let r = m.screen_text();
                on_main(|mtm| match r {
                    Ok(t) => offer(mtm, &t),
                    Err(e) => sheet(&alert(mtm, "The screen's text cannot be copied", &e.message), |_| {}),
                });
            });
        }
        #[unsafe(method(boxolotlPaste:))]
        fn paste_text(&self, _: Option<&AnyObject>) {
            self.paste();
        }
        #[unsafe(method(boxolotlCut:))]
        fn cut_in_windows(&self, _: Option<&AnyObject>) {
            viewer::press_chord(&input::CONTROL_X);
        }
        #[unsafe(method(boxolotlCopy:))]
        fn copy_in_windows(&self, _: Option<&AnyObject>) {
            viewer::press_chord(&input::CONTROL_C);
        }
        #[unsafe(method(boxolotlKeys:))]
        fn keys(&self, item: &NSMenuItem) {
            if let Some((_, codes)) = usize::try_from(item.tag()).ok().and_then(|n| CHORDS.get(n)) {
                viewer::press_chord(codes);
            }
        }
        #[unsafe(method(boxolotlScreenSharing:))]
        fn screen_sharing(&self, _: Option<&AnyObject>) {
            let m = self.ivars().machine.clone();
            std::thread::spawn(move || {
                if let Err(e) = m.handle(Request::ScreenSharing) {
                    on_main(|mtm| sheet(&alert(mtm, "Screen Sharing did not open", &e.message), |_| {}));
                }
            });
        }
        #[unsafe(method(boxolotlShareClipboard:))]
        fn share_clipboard(&self, _: Option<&AnyObject>) {
            let m = self.ivars().machine.clone();
            std::thread::spawn(move || {
                let r = m.insert_clipboard_disc();
                on_main(|mtm| {
                    let a = match r {
                        Ok(()) if m.guest_is_windows() => alert(
                            mtm,
                            "Run \"Install clipboard\" in Windows",
                            "Open the disc \"Boxolotl\" in the Explorer of Windows and double-click \"Install clipboard\". \
                             Windows asks for permission, because it gets a driver. The driver comes from the disc \
                             virtio-win.iso, which has to be in a DVD drive of the machine.\n\nAfterwards, what you copy on \
                             this Mac can be pasted in Windows, and the other way round.",
                        ),
                        Ok(()) => alert(
                            mtm,
                            "The virtual Mac now has a disc named \"Boxolotl\"",
                            "Open the disc in there and double-click \"Install Clipboard\". If Terminal asks whether it may \
                             read the disc, allow it. You need no password.\n\nAfterwards, what you copy in one Mac can be \
                             pasted in the other. The disc goes away by itself.",
                        ),
                        Err(e) => alert(mtm, "The clipboard cannot be shared yet", &e.message),
                    };
                    sheet(&a, |_| {});
                });
            });
        }
        /// Called before a menu opens: marks the zoom in use, and greys out
        /// what would change nothing.
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            let action = item.action();
            let paste = action == Some(sel!(boxolotlPaste:));
            if paste {
                let busy = TYPING.load(Ordering::Acquire);
                item.setTitle(&NSString::from_str(if busy { "Stop Pasting" } else { "Paste" }));
            }
            if action == Some(sel!(boxolotlScreenSharing:)) {
                true
            } else if paste
                || [sel!(copy:), sel!(boxolotlCut:), sel!(boxolotlCopy:), sel!(boxolotlShareClipboard:), sel!(boxolotlKeys:)]
                    .map(Some)
                    .contains(&action)
            {
                window_is_free()
            } else {
                can_choose(item)
            }
        }
    }
);

impl AppDelegate {
    fn paste(&self) {
        if TYPING.load(Ordering::Acquire) {
            ENOUGH.store(true, Ordering::Release);
            return;
        }
        let m = self.ivars().machine.clone();
        // Windows pastes it itself then, with pictures and formats.
        if m.guest_is_windows() && clipboard::is_connected() {
            std::thread::spawn(|| {
                let there = clipboard::has_arrived();
                on_main(|mtm| {
                    if there {
                        return viewer::press_chord(&input::CONTROL_V);
                    }
                    let why = "Windows does not have what you copied yet. A large picture can take a moment. Try again.";
                    sheet(&alert(mtm, "Nothing was pasted", why), |_| {});
                });
            });
            return;
        }
        // SAFETY: a constant of AppKit.
        let board = NSPasteboard::generalPasteboard().stringForType(unsafe { NSPasteboardTypeString });
        let text = match tidy(&board.map(|s| s.to_string()).unwrap_or_default()) {
            Ok(t) => t,
            Err(e) => return sheet(&alert(self.mtm(), "Nothing was pasted", &e.message), |_| {}),
        };
        let lines = text.lines().count();
        if lines < 2 {
            return paste(m, text);
        }
        let a = alert(
            self.mtm(),
            &format!("Paste {lines} lines?"),
            "Each line break presses Return. In a terminal, every line then runs right away.",
        );
        a.addButtonWithTitle(&NSString::from_str("Paste"));
        a.addButtonWithTitle(&NSString::from_str("Cancel"));
        sheet(&a, move |button| {
            if button == 0 {
                paste(m.clone(), text.clone());
            }
        });
    }

    fn zoom(&self, to: impl FnOnce(&Display) -> u32) {
        if let Some(z) = set_zoom(to) {
            let m = self.ivars().machine.clone();
            std::thread::spawn(move || m.keep_zoom(z));
            if !ZOOM_EXPLAINED.replace(true) {
                self.explain_zoom(z);
            }
        }
    }

    /// Linux's text console keeps the rows and columns it started with, so
    /// without a word the zoom would seem broken there.
    fn explain_zoom(&self, percent: u32) {
        let text = if self.ivars().machine.guest_is_windows() {
            "Windows changes after a few seconds. If it does not, open the disc \"Boxolotl\" in its Explorer and run \
             \"Install screen driver\" once more."
        } else {
            "A Linux desktop changes after a few seconds. Text-only Linux changes after you shut it down and start it again. \
             Until then, a part of the picture can be cut off."
        };
        sheet(&alert(self.mtm(), &format!("The zoom is now {percent} %"), text), |_| {});
    }
}

/// Runs the event loop. Does not return while the machine is on.
pub fn run_app(machine: Arc<Machine>) {
    let mtm = MainThreadMarker::new().expect("called from main");
    // SAFETY: returns the one application object. The first call decides its class.
    let app: Retained<NSApplication> = unsafe { msg_send![App::class(), sharedApplication] };
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let mac = machine.guest_is_mac();
    let menus = Menus {
        mac,
        windows: machine.guest_is_windows(),
        qemu: machine.runs_in_qemu(),
        keys: !mac && !machine.captures_keys(),
        zoom: machine.has_zoom(),
    };
    SHORTCUTS.set(menus.keys);
    let d = AppDelegate::alloc(mtm).set_ivars(AppIvars { machine });
    // SAFETY: NSObject's plain initialiser.
    let d: Retained<AppDelegate> = unsafe { msg_send![super(d), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*d)));
    // SAFETY: the delegate has this method and lives as long as the process.
    unsafe {
        NSWorkspace::sharedWorkspace().notificationCenter().addObserver_selector_name_object(
            &d,
            sel!(boxolotlMacStops:),
            Some(NSWorkspaceWillPowerOffNotification),
            None,
        );
    }
    APP.with(|a| {
        let _ = a.set(d);
    });
    menu(mtm, &app, &menus);
    app.run();
}

struct Menus {
    /// macOS and Windows have no text console to copy from, but can share their
    /// clipboard.
    mac: bool,
    windows: bool,
    qemu: bool,
    /// ⌘C and ⌘V mean something to macOS guests, so those keep them. In Windows
    /// they are Ctrl+C and Ctrl+V.
    keys: bool,
    zoom: bool,
}

/// Keys that a Mac's keyboard does not have, or that macOS wants for itself.
const CHORDS: [(&str, &[u8]); 3] = [
    ("Ctrl+Alt+Delete", &input::CONTROL_ALT_DELETE),
    ("Print Screen", &input::PRINT_SCREEN),
    ("Windows Key", &input::WINDOWS_KEY),
];

fn menu(mtm: MainThreadMarker, app: &NSApplication, menus: &Menus) {
    let bar = NSMenu::new(mtm);
    let add = |title: &str, items: &[(&str, objc2::runtime::Sel, &str)]| {
        let m = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for (name, action, key) in items {
            // SAFETY: standard AppKit actions and those of our own delegate. They
            // go to the first object on the way from the view to the app's
            // delegate that knows them.
            unsafe {
                m.addItemWithTitle_action_keyEquivalent(&NSString::from_str(name), Some(*action), &NSString::from_str(key));
            }
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&m));
        bar.addItem(&holder);
        m
    };
    add("Boxolotl", &[("Hide Window", sel!(performClose:), "w"), ("Hide Others", sel!(hideOtherApplications:), "")]);
    let key = |k| if menus.keys { k } else { "" };
    let paste = ("Paste", sel!(boxolotlPaste:), key("v"));
    let share = ("Set Up Shared Clipboard…", sel!(boxolotlShareClipboard:), "");
    if menus.windows {
        add("Edit", &[("Cut", sel!(boxolotlCut:), key("x")), ("Copy", sel!(boxolotlCopy:), key("c")), paste, share]);
    } else if menus.mac {
        add("Edit", &[paste, share]);
    } else {
        add("Edit", &[("Copy", sel!(copy:), key("c")), paste]);
    }
    // With a number, so that one action does for all.
    let numbered = |menu: &NSMenu, title: &str, action, tag: isize| {
        // SAFETY: an action of our own delegate, as above.
        let item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::new())
        };
        item.setTag(tag);
    };
    if menus.qemu {
        let keys = add("Keys", &[]);
        for (n, (title, _)) in CHORDS.iter().enumerate() {
            numbered(&keys, title, sel!(boxolotlKeys:), n as isize);
        }
    }
    if menus.zoom {
        let view = add(
            "View",
            &[
                ("Normal Size", sel!(boxolotlNormal:), "0"),
                ("Larger", sel!(boxolotlLarger:), "+"),
                ("Smaller", sel!(boxolotlSmaller:), "-"),
            ],
        );
        view.addItem(&NSMenuItem::separatorItem(mtm));
        for z in Display::ZOOMS {
            numbered(&view, &format!("{z} %"), sel!(boxolotlZoom:), z as isize);
        }
    }
    let window = add("Window", &[("Minimize", sel!(performMiniaturize:), "m"), ("Full Screen", sel!(toggleFullScreen:), "f")]);
    if menus.qemu {
        window.addItem(&NSMenuItem::separatorItem(mtm));
        numbered(&window, "Open in Screen Sharing", sel!(boxolotlScreenSharing:), 0);
    }
    app.setMainMenu(Some(&bar));
}

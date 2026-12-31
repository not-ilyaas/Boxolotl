//! The shared clipboard of macOS and Windows machines: this Mac's end of
//! [`boxolotl_clipboard`], and the disc that brings the helper to a virtual Mac.

use super::*;
use boxolotl_clipboard::mac::{MacBoard, Raw, forbidden};
use boxolotl_clipboard::serial::{News, serve};
use boxolotl_clipboard::{Board, Clip, Gate, Kind, PORT, Role, Side, VERSION, run};
use boxolotl_core::ipc::Clipboard;
use objc2::Message;

/// Someone who copies in the machine often changes to another window at once.
const LINGER: Duration = Duration::from_secs(5);
/// What was copied may still be on its way when the user pastes.
const PATIENCE: Duration = Duration::from_secs(10);
/// The installer ends on the disc's own copy first.
const EJECT_AFTER: Duration = Duration::from_secs(20);

struct Window {
    in_use: bool,
    left: Option<Instant>,
}
static WINDOW: Mutex<Window> = Mutex::new(Window { in_use: false, left: None });
/// How often the guest has called. Only the last call counts.
static CALLS: AtomicU32 = AtomicU32::new(0);
/// The version of the helper that is connected, or 0.
static HELPER_VERSION: AtomicU32 = AtomicU32::new(0);
static FORBIDDEN: AtomicBool = AtomicBool::new(false);
/// The machine has everything up to this number of the Mac's clipboard.
static SETTLED: AtomicI64 = AtomicI64::new(-1);
/// Since when a picture has been on its way.
static PICTURE: Mutex<Option<Instant>> = Mutex::new(None);
/// The disc will be taken out in a moment.
static LEAVES: AtomicBool = AtomicBool::new(false);

/// The machine's window got the keyboard, or lost it.
pub fn window_in_use(yes: bool) {
    let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if w.in_use && !yes {
        w.left = Some(Instant::now());
    }
    w.in_use = yes;
}

/// This Mac's clipboard is nobody's business while the machine is only in the
/// background, and nothing in there may change it then.
fn gate() -> Gate {
    let w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    Gate { give: w.in_use, take: w.in_use || w.left.is_some_and(|t| t.elapsed() < LINGER) }
}

/// `newest` is the version of the helper that this Boxolotl brings.
pub fn state(newest: u32) -> Clipboard {
    match HELPER_VERSION.load(Ordering::Relaxed) {
        0 => Clipboard::Waiting,
        _ if FORBIDDEN.load(Ordering::Relaxed) => Clipboard::Forbidden,
        v if v < newest => Clipboard::Old,
        _ => Clipboard::Shared,
    }
}

/// Whether a helper in the machine is there to share it with.
pub fn is_connected() -> bool {
    HELPER_VERSION.load(Ordering::Relaxed) != 0
}

/// Waits until the machine has what was copied last. `false` if that takes too
/// long. Not for the main thread.
pub fn has_arrived() -> bool {
    let newest = ThisMac.count();
    let end = Instant::now() + PATIENCE;
    while SETTLED.load(Ordering::Acquire) < newest {
        if Instant::now() > end || !is_connected() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Shares it with a Windows machine, through its serial port at `socket`. Ends
/// with the machine.
pub fn serve_windows(socket: &Path) -> io::Result<()> {
    let line = UnixStream::connect(socket)?;
    line.set_nonblocking(true)?;
    std::thread::spawn(move || {
        let mut side = Side::new(ThisMac, Role::Mac);
        let r = serve(line, &mut side, &gate, &mut |n| match n {
            News::Connected(v) => HELPER_VERSION.store(v, Ordering::Relaxed),
            News::Gone(why) => {
                HELPER_VERSION.store(0, Ordering::Relaxed);
                if let Some(e) = why {
                    // For worker.log. The helper starts a new talk.
                    eprintln!("The shared clipboard was interrupted: {e}");
                }
            }
        });
        if let Err(e) = r {
            eprintln!("The shared clipboard has ended: {e}");
        }
    });
    Ok(())
}

/// AppKit's clipboard is used on the main thread only. The slow part is not.
struct ThisMac;
impl Board for ThisMac {
    fn count(&self) -> i64 {
        on_main(|_| MacBoard.count())
    }
    fn read(&self) -> Option<Clip> {
        let raw = on_main(|_| {
            FORBIDDEN.store(forbidden(), Ordering::Relaxed);
            Raw::take()
        })?;
        let (types, clip) = (raw.types.join(", "), raw.clip());
        // For worker.log: what it was, never what it said.
        match &clip {
            None if types.is_empty() => {}
            None => eprintln!("The Mac's clipboard has nothing that can be shared, only {types}."),
            Some(c) => {
                for (_, d) in c.parts().filter(|(k, _)| *k == Kind::Png) {
                    *PICTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    eprintln!("A picture of {} bytes goes to the machine. The Mac had it as {types}.", d.len());
                }
            }
        }
        clip
    }
    fn write(&self, clip: &Clip) -> i64 {
        for (_, d) in clip.parts().filter(|(k, _)| *k == Kind::Png) {
            eprintln!("A picture of {} bytes came from the machine.", d.len());
        }
        on_main(|_| MacBoard.write(clip))
    }
    fn settled(&self, count: i64) {
        SETTLED.store(count, Ordering::Release);
        if let Some(t) = PICTURE.lock().unwrap_or_else(|e| e.into_inner()).take() {
            eprintln!("The machine has the picture, after {} ms.", t.elapsed().as_millis());
        }
    }
}

struct CallIvars {
    lines: mpsc::Sender<(u32, File)>,
    /// The framework closes a connection that nobody holds.
    last: RefCell<Option<Retained<VZVirtioSocketConnection>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CallIvars]
    struct Calls;

    unsafe impl NSObjectProtocol for Calls {}

    unsafe impl VZVirtioSocketListenerDelegate for Calls {
        #[unsafe(method(listener:shouldAcceptNewConnection:fromSocketDevice:))]
        fn accept(&self, _: &VZVirtioSocketListener, c: &VZVirtioSocketConnection, _: &VZVirtioSocketDevice) -> bool {
            self.take(c)
        }
    }
);

impl Calls {
    fn take(&self, c: &VZVirtioSocketConnection) -> bool {
        let Ok(line) = own_copy(c) else { return false };
        self.ivars().last.replace(Some(c.retain()));
        let number = CALLS.fetch_add(1, Ordering::AcqRel) + 1;
        self.ivars().lines.send((number, line)).is_ok()
    }
}

fn own_copy(c: &VZVirtioSocketConnection) -> io::Result<File> {
    // SAFETY: the descriptor is open for as long as the connection, and the copy
    // is ours alone.
    unsafe {
        let fd = libc::fcntl(c.fileDescriptor(), libc::F_DUPFD_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let f = File::from_raw_fd(fd);
        if libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(f)
    }
}

/// Lives as long as the machine, on the main thread.
struct Exchange {
    _listener: Retained<VZVirtioSocketListener>,
    _calls: Retained<Calls>,
    disc: Option<Retained<VZUSBMassStorageDevice>>,
}

thread_local! {
    static EXCHANGE: RefCell<Option<Exchange>> = const { RefCell::new(None) };
}

/// Whether this Mac can connect the machine to its clipboard. The disc needs a
/// controller for USB that takes new devices, which came with macOS 15.
pub fn possible(c: &VmConfig) -> bool {
    c.guest == GuestOs::MacOs && c.clipboard && available!(macos = 15.0)
}

/// The devices for it. Saved memory only fits a machine with the same ones.
pub unsafe fn add_devices(v: &VZVirtualMachineConfiguration) {
    // SAFETY: on the main thread.
    unsafe {
        v.setSocketDevices(&NSArray::from_retained_slice(&[VZVirtioSocketDeviceConfiguration::new().into_super()]));
    }
}

/// Waits for the helper to call.
pub fn listen(mtm: MainThreadMarker, vm: &VZVirtualMachine, disc: PathBuf) -> Result<()> {
    let (lines, calls) = mpsc::channel::<(u32, File)>();
    let this = Calls::alloc(mtm).set_ivars(CallIvars { lines, last: RefCell::new(None) });
    // SAFETY: NSObject's plain initialiser.
    let this: Retained<Calls> = unsafe { msg_send![super(this), init] };
    // SAFETY: on the main thread, with a machine that has the device. The
    // listener and its delegate are kept below.
    let listener = unsafe {
        let device = vm.socketDevices().firstObject().and_then(|d| d.downcast::<VZVirtioSocketDevice>().ok());
        let device = device.ok_or_else(|| Error::new("apple", "The machine has no connection for the clipboard."))?;
        let l = VZVirtioSocketListener::new();
        l.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        device.setSocketListener_forPort(&l, PORT);
        l
    };
    EXCHANGE.set(Some(Exchange { _listener: listener, _calls: this, disc: None }));
    std::thread::spawn(move || {
        let mut side = Side::new(ThisMac, Role::Mac);
        while let Ok((number, line)) = calls.recv() {
            let r = run(line, &mut side, &|| (CALLS.load(Ordering::Acquire) == number).then(gate), &mut |v| {
                HELPER_VERSION.store(v, Ordering::Relaxed);
                if v >= VERSION && !LEAVES.swap(true, Ordering::AcqRel) {
                    let disc = disc.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(EJECT_AFTER);
                        LEAVES.store(false, Ordering::Release);
                        let _ = eject(&disc);
                    });
                }
            });
            HELPER_VERSION.store(0, Ordering::Relaxed);
            if let Err(e) = r {
                // For worker.log. The helper calls again.
                eprintln!("The shared clipboard was interrupted: {e}");
            }
        }
    });
    Ok(())
}

/// Does something with the machine's USB controller, and waits until it is done.
/// `what` tells the user what did not work.
pub fn usb(
    what: &'static str,
    begin: impl FnOnce(&VZUSBController, &DynBlock<dyn Fn(*mut NSError)>) -> Result<()> + Send,
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    on_main(move |_| {
        with_vm(|vm| {
            // SAFETY: on the main thread. Only called for machines with the
            // controller, so on macOS 15 or newer.
            let c = unsafe { vm.usbControllers() }.firstObject();
            let c = c.ok_or_else(|| Error::new("apple", "The machine has no USB controller."))?;
            let done = RcBlock::new(move |e: *mut NSError| {
                // SAFETY: null or a valid error for the length of the call.
                let _ = tx.send(unsafe { e.as_ref() }.map(|e| failure(what, e)));
            });
            begin(&c, &done)
        })?
    })?;
    match rx.recv() {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err(Error::new("apple", "macOS gave no answer.")),
    }
}

/// Takes the disc out, if it is in.
fn eject(file: &Path) -> Result<()> {
    let disc = || EXCHANGE.with_borrow_mut(|x| x.as_mut().and_then(|x| x.disc.take()));
    if on_main(|_| EXCHANGE.with_borrow(|x| x.as_ref().is_none_or(|x| x.disc.is_none()))) {
        return Ok(());
    }
    let r = usb("The disc could not be changed.", move |c, done| {
        match disc() {
            // SAFETY: on the main thread, with a device of this controller.
            Some(d) => unsafe { c.detachDevice_completionHandler(ProtocolObject::from_ref(&*d), done) },
            None => done.call((std::ptr::null_mut(),)),
        }
        Ok(())
    });
    let _ = std::fs::remove_file(file);
    r
}

/// Where the disc is while it is in the machine.
pub fn disc_file(dir: &VmDir) -> PathBuf {
    dir.0.join("clipboard-helper.iso")
}

/// Puts the disc with the helper into the running machine.
pub fn insert(file: &Path) -> Result<()> {
    let content = crate::engine::clipboard_disc()?;
    // A disc that the guest has ejected only comes back as a new one.
    eject(file)?;
    std::fs::write(file, content)?;
    let from = file.to_path_buf();
    let r = usb("The disc could not be changed.", move |c, done| {
        // SAFETY: on the main thread, with objects made for this only.
        unsafe {
            let a = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &*url(&from)?,
                true,
            )
            .map_err(|e| failure("The disc cannot be used.", &e))?;
            let d = VZUSBMassStorageDevice::initWithConfiguration(
                VZUSBMassStorageDevice::alloc(),
                &VZUSBMassStorageDeviceConfiguration::initWithAttachment(VZUSBMassStorageDeviceConfiguration::alloc(), &a),
            );
            c.attachDevice_completionHandler(ProtocolObject::from_ref(&*d), done);
            EXCHANGE.with_borrow_mut(|x| {
                if let Some(x) = x {
                    x.disc = Some(d);
                }
            });
        }
        Ok(())
    });
    if r.is_err() {
        on_main(|_| EXCHANGE.with_borrow_mut(|x| x.as_mut().map(|x| x.disc.take()).is_some()));
        let _ = std::fs::remove_file(file);
    }
    r
}

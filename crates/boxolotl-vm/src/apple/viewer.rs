//! The screen of a QEMU machine in our own window. QEMU only shows it to VNC
//! viewers, so this is one, with the menus and manners of all other machines.

use super::*;
use crate::input::{Flags, Keyboard, Place, Wheel, chord};
use crate::rfb::{Picture, Pointer, Say, Viewer};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGEventField, CGEventSource, CGEventSourceStateID,
    CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_quartz_core::{CALayer, CATransaction, kCAFilterLinear, kCAFilterNearest};
use std::ffi::c_void;
use std::ptr::NonNull;

/// Asks QEMU for a connection to the screen. It can take a moment, so this never
/// runs on the main thread.
pub type Dial = Arc<dyn Fn() -> Result<UnixStream> + Send + Sync>;

/// How often a lost connection is made again before this gives up.
const MOST_LOSSES: u32 = 8;

const LEFT: u8 = 1;
const MIDDLE: u8 = 2;
const RIGHT: u8 = 4;
const WHEEL_UP: u8 = 8;
const WHEEL_DOWN: u8 = 16;

pub struct ScreenIvars {
    dial: Dial,
    link: RefCell<Option<Viewer>>,
    /// Counts the connections. What still comes from an older one is ignored.
    number: Cell<u32>,
    dialing: Cell<bool>,
    /// Somebody can see the window.
    seen: Cell<bool>,
    losses: Cell<u32>,
    /// The size that the guest was last asked for.
    asked: Cell<(u32, u32)>,

    layer: Retained<CALayer>,
    size: Cell<(usize, usize)>,
    place: Cell<Place>,
    pointer: RefCell<Pointer>,
    /// Points on this Mac for each pixel of `pointer`, if the guest did not choose it.
    own_scale: Cell<Option<f64>>,
    cursor: RefCell<Retained<NSCursor>>,

    keyboard: RefCell<Keyboard>,
    /// When ⌘ went down.
    command: Cell<Option<Instant>>,
    /// Where the mouse was last, and its buttons.
    mouse: Cell<(u16, u16)>,
    buttons: Cell<u8>,
    wheel: RefCell<Wheel>,
}

define_class!(
    // SAFETY: NSView may be subclassed, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ScreenIvars]
    pub struct Screen;

    impl Screen {
        #[unsafe(method(acceptsFirstResponder))]
        fn takes_keys(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the method that this one replaces.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.arrange();
        }

        /// The window moved to a screen with other pixels.
        #[unsafe(method(viewDidChangeBackingProperties))]
        fn other_pixels(&self) {
            // SAFETY: the method that this one replaces.
            let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
            self.arrange();
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.visibleRect(), &self.ivars().cursor.borrow());
        }

        #[unsafe(method(mouseMoved:))]
        fn moved(&self, e: &NSEvent) {
            self.point(e, 0, 0);
        }
        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, e: &NSEvent) {
            self.point(e, 0, 0);
        }
        #[unsafe(method(rightMouseDragged:))]
        fn right_dragged(&self, e: &NSEvent) {
            self.point(e, 0, 0);
        }
        #[unsafe(method(otherMouseDragged:))]
        fn other_dragged(&self, e: &NSEvent) {
            self.point(e, 0, 0);
        }
        #[unsafe(method(mouseDown:))]
        fn left_down(&self, e: &NSEvent) {
            self.point(e, LEFT, 0);
        }
        #[unsafe(method(mouseUp:))]
        fn left_up(&self, e: &NSEvent) {
            self.point(e, 0, LEFT);
        }
        #[unsafe(method(rightMouseDown:))]
        fn right_down(&self, e: &NSEvent) {
            self.point(e, RIGHT, 0);
        }
        #[unsafe(method(rightMouseUp:))]
        fn right_up(&self, e: &NSEvent) {
            self.point(e, 0, RIGHT);
        }
        // QEMU's protocol only has a word for the third button, not for more.
        #[unsafe(method(otherMouseDown:))]
        fn other_down(&self, e: &NSEvent) {
            self.point(e, if e.buttonNumber() == 2 { MIDDLE } else { 0 }, 0);
        }
        #[unsafe(method(otherMouseUp:))]
        fn other_up(&self, e: &NSEvent) {
            self.point(e, 0, if e.buttonNumber() == 2 { MIDDLE } else { 0 });
        }
        #[unsafe(method(scrollWheel:))]
        fn scrolled(&self, e: &NSEvent) {
            let steps = self.ivars().wheel.borrow_mut().turn(e.scrollingDeltaY(), e.hasPreciseScrollingDeltas());
            let step = if steps > 0 { WHEEL_UP } else { WHEEL_DOWN };
            for _ in 0..steps.unsigned_abs() {
                self.point(e, step, 0);
                self.point(e, 0, step);
            }
        }
    }
);

impl Screen {
    fn new(mtm: MainThreadMarker, dial: Dial, configured: (u32, u32)) -> Retained<Self> {
        let layer = CALayer::new();
        layer.setOpaque(true);
        let (dot, scale) = dot();
        let this = Self::alloc(mtm).set_ivars(ScreenIvars {
            dial,
            link: RefCell::default(),
            number: Cell::default(),
            dialing: Cell::default(),
            seen: Cell::default(),
            losses: Cell::default(),
            asked: Cell::new(configured),
            layer,
            size: Cell::default(),
            place: Cell::default(),
            cursor: RefCell::new(cursor(&dot, scale).unwrap_or_else(NSCursor::arrowCursor)),
            pointer: RefCell::new(dot),
            own_scale: Cell::new(Some(scale)),
            keyboard: RefCell::default(),
            command: Cell::default(),
            mouse: Cell::default(),
            buttons: Cell::default(),
            wheel: RefCell::default(),
        });
        // SAFETY: NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        // In this order, the layers are ours, and AppKit draws nothing into them.
        let root = CALayer::new();
        root.addSublayer(&this.ivars().layer);
        this.setLayer(Some(&root));
        this.setWantsLayer(true);
        let options = NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::ActiveInKeyWindow | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: the owner is this view, which lives as long as the process.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), NSRect::ZERO, options, Some(&this), None)
        };
        this.addTrackingArea(&area);
        this
    }

    // ---- The connection --------------------------------------------------------

    fn say(&self, what: Say) -> bool {
        self.ivars().link.borrow().as_ref().map(|v| v.say(what)).is_some()
    }

    /// Uses this connection from now on.
    pub fn attach(&self, link: UnixStream) -> Result<()> {
        let i = self.ivars();
        let number = i.number.get().wrapping_add(1);
        i.number.set(number);
        i.dialing.set(false);
        i.seen.set(true);
        let viewer = Viewer::new(link, move || {
            DispatchQueue::main().exec_async(move || {
                with(|s| s.look(number));
            });
        })?;
        let before = i.link.replace(Some(viewer));
        self.forget_input();
        drop(before);
        // The window may have another size than when the guest was last asked.
        fit_soon();
        Ok(())
    }

    fn dial(&self, tries: u32) {
        let i = self.ivars();
        let number = i.number.get().wrapping_add(1);
        i.number.set(number);
        i.dialing.set(true);
        let dial = i.dial.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250) * tries);
            let answer = dial();
            DispatchQueue::main().exec_async(move || {
                with(|s| s.answered(number, answer));
            });
        });
    }

    fn answered(&self, number: u32, answer: Result<UnixStream>) {
        let i = self.ivars();
        // Somebody closed the window in the meantime, or was quicker.
        if number != i.number.get() || !i.seen.get() {
            return;
        }
        i.dialing.set(false);
        if let Err(e) = answer.and_then(|link| self.attach(link)) {
            self.lost(&e.message);
        }
    }

    fn lost(&self, why: &str) {
        let i = self.ivars();
        drop(i.link.replace(None));
        self.forget_input();
        let n = i.losses.get() + 1;
        i.losses.set(n);
        // For worker.log. The end of the machine looks the same from here.
        if n == 1 || n > MOST_LOSSES {
            eprintln!("The window lost the machine's screen. {why}");
        }
        if i.seen.get() && n <= MOST_LOSSES {
            self.dial(n);
        }
    }

    /// QEMU lets go of all keys and buttons itself when a connection ends.
    fn forget_input(&self) {
        let i = self.ivars();
        i.keyboard.borrow_mut().release();
        i.buttons.set(0);
        i.command.set(None);
    }

    /// Whether somebody can see the window. QEMU has less to do if not.
    fn is_seen(&self, yes: bool) {
        let i = self.ivars();
        if i.seen.replace(yes) == yes {
            return;
        }
        if yes {
            i.losses.set(0);
            if i.link.borrow().is_none() && !i.dialing.get() {
                self.dial(0);
            }
        } else {
            i.number.set(i.number.get().wrapping_add(1));
            i.dialing.set(false);
            drop(i.link.replace(None));
            self.forget_input();
        }
    }

    /// Takes what came from QEMU since the last time.
    fn look(&self, number: u32) {
        let i = self.ivars();
        if number != i.number.get() {
            return;
        }
        let Some(news) = i.link.borrow().as_ref().map(Viewer::news) else { return };
        if let Some(p) = news.pointer {
            i.pointer.replace(p);
            i.own_scale.set(None);
            self.choose_cursor();
        }
        if let Some(p) = news.picture {
            i.losses.set(0);
            self.draw(&p);
        }
        if let Some(why) = news.ended {
            self.lost(&why);
        }
    }

    /// Asks the guest for a screen of this size, unless it was the last wish.
    pub fn ask_size(&self, size: (u32, u32)) {
        let asked = &self.ivars().asked;
        if asked.get() != size
            && let (Ok(width), Ok(height)) = (u16::try_from(size.0), u16::try_from(size.1))
            && self.say(Say::Size { width, height })
        {
            asked.set(size);
        }
    }

    /// The guest was asked for this size in another way.
    pub fn was_asked(&self, size: (u32, u32)) {
        self.ivars().asked.set(size);
    }

    // ---- The picture -----------------------------------------------------------

    fn draw(&self, p: &Picture) {
        let i = self.ivars();
        let Some(image) = image(p, CGImageAlphaInfo::NoneSkipFirst) else { return };
        let image: &CFType = &image;
        at_once(|| {
            // SAFETY: Apple's documentation allows a CGImage here.
            unsafe { i.layer.setContents(Some(image.as_ref())) };
            if i.size.replace((p.width, p.height)) != (p.width, p.height) {
                self.arrange();
                // Another number of pixels in the same place is another scale.
                self.choose_cursor();
            }
        });
    }

    /// Puts the picture where it belongs in the window.
    fn arrange(&self) {
        let i = self.ivars();
        let room = self.bounds().size;
        let density = self.window().map_or(1.0, |w| w.backingScaleFactor());
        let place = Place::new((room.width, room.height), i.size.get(), density);
        if place == i.place.replace(place) {
            return;
        }
        at_once(|| {
            // Layers count from the bottom.
            let y = room.height - place.y - place.height;
            i.layer.setFrame(NSRect::new(NSPoint::new(place.x, y), NSSize::new(place.width, place.height)));
            // SAFETY: constants of QuartzCore.
            i.layer.setMagnificationFilter(unsafe { if place.sharp { kCAFilterNearest } else { kCAFilterLinear } });
        });
        self.choose_cursor();
    }

    /// The guest's pointer, as large as the picture around it.
    fn choose_cursor(&self) {
        let i = self.ivars();
        let (place, size) = (i.place.get(), i.size.get());
        let scale = i.own_scale.get().unwrap_or(if size.0 == 0 { 1.0 } else { place.width / size.0 as f64 });
        let Some(cursor) = cursor(&i.pointer.borrow(), scale) else { return };
        i.cursor.replace(cursor);
        if let Some(w) = self.window() {
            w.invalidateCursorRectsForView(self);
        }
    }

    // ---- Mouse and keyboard ----------------------------------------------------

    /// The mouse is at the place of this event, and these buttons change.
    fn point(&self, e: &NSEvent, down: u8, up: u8) {
        let i = self.ivars();
        let size = i.size.get();
        if size.0 == 0 {
            return;
        }
        if down != 0 {
            self.used_command();
        }
        let buttons = (i.buttons.get() | down) & !up;
        i.buttons.set(buttons);
        let at = self.convertPoint_fromView(e.locationInWindow(), None);
        let (x, y) = i.place.get().pixel(at.x, self.bounds().size.height - at.y, size);
        i.mouse.set((x, y));
        self.say(Say::Pointer { x, y, buttons });
    }

    /// Returns whether this was a key for the guest, and nobody else needs it.
    fn key(&self, e: &NSEvent, key: KeyPress) -> bool {
        if !self.window().is_some_and(|w| w.isKeyWindow() && w.attachedSheet().is_none()) {
            return false;
        }
        let i = self.ivars();
        let (code, bits) = (key.code, e.modifierFlags());
        let flags = flags(bits);
        // Shift and its kind, or Caps Lock.
        let held = key.kind == NSEventType::FlagsChanged;
        let out = if held {
            let mut k = i.keyboard.borrow_mut();
            let down = k.goes_down(code, flags, bits.bits());
            let command = [54, 55].contains(&code);
            if command && down {
                i.command.set(Some(Instant::now()));
            }
            let alone = command && i.command.get().is_some_and(|t| t.elapsed() < last_key());
            k.held_key(code, down, flags, alone)
        } else {
            i.keyboard.borrow_mut().key(code, key.kind == NSEventType::KeyDown, flags, has_extra_key(e, code))
        };
        for k in out {
            self.say(k);
        }
        // AppKit wants to know about these, too.
        !held
    }

    fn used_command(&self) {
        self.ivars().keyboard.borrow_mut().used_command();
    }

    fn release(&self) {
        let i = self.ivars();
        let out = i.keyboard.borrow_mut().release();
        for k in out {
            self.say(k);
        }
        if i.buttons.replace(0) != 0 {
            let (x, y) = i.mouse.get();
            self.say(Say::Pointer { x, y, buttons: 0 });
        }
    }
}

fn flags(bits: NSEventModifierFlags) -> Flags {
    use NSEventModifierFlags as F;
    Flags { held: [F::Shift, F::Control, F::Option, F::Command].map(|f| bits.contains(f)), caps_lock: bits.contains(F::CapsLock) }
}

/// How long ago any key but Shift and its kind went down on this Mac. macOS keeps
/// some shortcuts with ⌘ to itself, and this is how they show.
fn last_key() -> Duration {
    let t = CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, CGEventType::KeyDown);
    Duration::try_from_secs_f64(t).unwrap_or(Duration::MAX)
}

/// Whether a key press comes from a keyboard with a key between the left Shift
/// and Z, as most have outside of America.
fn has_extra_key(e: &NSEvent, code: u16) -> bool {
    // From Apple's Keyboards.h.
    const ISO: u32 = u32::from_be_bytes(*b"ISO ");
    // Only these two keys differ.
    if ![10, 50].contains(&code) {
        return false;
    }
    let keyboard = e.CGEvent().map_or(0, |e| CGEvent::integer_value_field(Some(&e), CGEventField::KeyboardEventKeyboardType));
    // SAFETY: the function has had this signature since Mac OS X 10.0; it is
    // looked up at run time, so a system without it only takes the keyboard for
    // an American one. It accepts any number.
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"KBGetLayoutType".as_ptr());
        if f.is_null() {
            return false;
        }
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i16) -> u32>(f)(keyboard as i16) == ISO
    }
}

/// Changes layers without fading over.
fn at_once(change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    change();
    CATransaction::commit();
}

/// Lets go of the memory that `image` lent to macOS.
unsafe extern "C-unwind" fn give_back(info: *mut c_void, _: NonNull<c_void>, _: usize) {
    // SAFETY: `image` made this pointer from an Arc, and macOS calls this once.
    drop(unsafe { Arc::from_raw(info.cast_const().cast::<Vec<u8>>()) });
}

/// The same memory as a picture of macOS.
fn image(p: &Picture, alpha: CGImageAlphaInfo) -> Option<CFRetained<CGImage>> {
    let row = p.width * 4;
    if row == 0 || p.height == 0 || p.bytes.len() != row * p.height {
        return None;
    }
    // SAFETY: a constant of CoreGraphics.
    let colours = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let data = p.bytes.as_ptr();
    let lent = Arc::into_raw(p.bytes.clone());
    // SAFETY: the Arc keeps the memory until `give_back`. Nobody writes to it: a
    // change to a shared Arc goes to a copy.
    let from = unsafe { CGDataProvider::with_data(lent.cast_mut().cast(), data.cast(), p.bytes.len(), Some(give_back)) };
    let Some(from) = from else {
        // SAFETY: nobody took it.
        drop(unsafe { Arc::from_raw(lent) });
        return None;
    };
    let layout = CGBitmapInfo(CGImageByteOrderInfo::Order32Little.0 | alpha.0);
    // SAFETY: the sizes fit the data, as checked above.
    unsafe {
        CGImage::new(
            p.width,
            p.height,
            8,
            32,
            row,
            Some(&colours),
            layout,
            Some(&from),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

fn cursor(p: &Pointer, scale: f64) -> Option<Retained<NSCursor>> {
    let image = image(&p.picture, if p.straight { CGImageAlphaInfo::First } else { CGImageAlphaInfo::PremultipliedFirst })?;
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let size = NSSize::new(p.picture.width as f64 * scale, p.picture.height as f64 * scale);
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &image, size);
    let [x, y] = p.hot.map(|n| f64::from(n) * scale);
    Some(NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, NSPoint::new(x, y)))
}

/// Many guests draw the pointer into their picture themselves, a moment late. A
/// small dot shows where it will be. Returns its size in points for each pixel.
fn dot() -> (Pointer, f64) {
    const SIDE: usize = 28;
    let mut bytes = Vec::with_capacity(SIDE * SIDE * 4);
    let middle = SIDE as f64 / 2.0;
    for n in 0..SIDE * SIDE {
        let (x, y) = ((n % SIDE) as f64 + 0.5 - middle, (n / SIDE) as f64 + 0.5 - middle);
        let far = x.hypot(y);
        let within = |r: f64| ((r - far + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
        let white = within(7.0);
        bytes.extend([white, white, white, within(13.0)]);
    }
    let picture = Picture { width: SIDE, height: SIDE, bytes: Arc::new(bytes) };
    (Pointer { picture, hot: [SIDE as u16 / 2; 2], straight: false }, 0.25)
}

// ---- For the rest of the program ---------------------------------------------

thread_local! {
    /// A process has one machine, so there is one at most.
    static SCREEN: OnceCell<Retained<Screen>> = const { OnceCell::new() };
}

fn with<T>(f: impl FnOnce(&Screen) -> T) -> Option<T> {
    SCREEN.with(|s| s.get().map(|s| f(s)))
}

pub fn screen(mtm: MainThreadMarker, dial: Dial, d: &Display) -> Retained<Screen> {
    SCREEN.with(|s| s.get_or_init(|| Screen::new(mtm, dial, (d.width, d.height))).clone())
}

pub fn is_connected() -> bool {
    with(|s| s.ivars().link.borrow().is_some()).unwrap_or(false)
}

/// The window can be seen now, or not any more.
pub fn window_is_seen(yes: bool) {
    with(|s| s.is_seen(yes));
}

/// Another window gets the keys now.
pub fn release() {
    with(Screen::release);
}

/// A key press was a shortcut of ours.
pub fn used_command() {
    with(Screen::used_command);
}

pub fn key(e: &NSEvent, key: KeyPress) -> bool {
    with(|s| s.key(e, key)).unwrap_or(false)
}

/// Presses keys that a Mac's keyboard does not have.
pub fn press_chord(codes: &[u8]) {
    with(|s| {
        s.release();
        for k in chord(codes) {
            s.say(k);
        }
    });
}

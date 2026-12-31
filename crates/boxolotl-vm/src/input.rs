//! What people do in the window of a QEMU machine, as QEMU wants to hear it.

use crate::rfb::Say;

/// macOS's numbers for keys, and what a PC's keyboard sends for the key in the
/// same place. QEMU takes the keys that came later, with two numbers on a PC, as
/// one number above 0x80. The letters come first, from A to Z.
const KEYS: [(u16, u8); 90] = [
    (0, 0x1e),
    (11, 0x30),
    (8, 0x2e),
    (2, 0x20),
    (14, 0x12),
    (3, 0x21),
    (5, 0x22),
    (4, 0x23),
    (34, 0x17),
    (38, 0x24),
    (40, 0x25),
    (37, 0x26),
    (46, 0x32),
    (45, 0x31),
    (31, 0x18),
    (35, 0x19),
    (12, 0x10),
    (15, 0x13),
    (1, 0x1f),
    (17, 0x14),
    (32, 0x16),
    (9, 0x2f),
    (13, 0x11),
    (7, 0x2d),
    (16, 0x15),
    (6, 0x2c),
    // Digits and signs.
    (18, 0x02),
    (19, 0x03),
    (20, 0x04),
    (21, 0x05),
    (23, 0x06),
    (22, 0x07),
    (26, 0x08),
    (28, 0x09),
    (25, 0x0a),
    (29, 0x0b),
    (27, 0x0c),
    (24, 0x0d),
    (33, 0x1a),
    (30, 0x1b),
    (42, 0x2b),
    (41, 0x27),
    (39, 0x28),
    (43, 0x33),
    (47, 0x34),
    (44, 0x35),
    (93, 0x7d),
    (94, 0x73),
    // Return, Tab, Space, Delete, Esc.
    (36, 0x1c),
    (48, 0x0f),
    (49, 0x39),
    (51, 0x0e),
    (53, 0x01),
    // F1 to F12.
    (122, 0x3b),
    (120, 0x3c),
    (99, 0x3d),
    (118, 0x3e),
    (96, 0x3f),
    (97, 0x40),
    (98, 0x41),
    (100, 0x42),
    (101, 0x43),
    (109, 0x44),
    (103, 0x57),
    (111, 0x58),
    // Help is where PCs have Insert. Then Home, Page Up, forward delete, End,
    // Page Down and the arrows.
    (114, 0xd2),
    (115, 0xc7),
    (116, 0xc9),
    (117, 0xd3),
    (119, 0xcf),
    (121, 0xd1),
    (123, 0xcb),
    (124, 0xcd),
    (125, 0xd0),
    (126, 0xc8),
    // The number pad. Clear is where PCs have Num Lock.
    (71, 0x45),
    (75, 0xb5),
    (67, 0x37),
    (78, 0x4a),
    (69, 0x4e),
    (76, 0x9c),
    (65, 0x53),
    (82, 0x52),
    (83, 0x4f),
    (84, 0x50),
    (85, 0x51),
    (86, 0x4b),
    (87, 0x4c),
    (88, 0x4d),
    (89, 0x47),
];
/// Two more of the number pad, which has seventeen keys.
const PAD: [(u16, u8); 2] = [(91, 0x48), (92, 0x49)];

const CAPS_LOCK: u16 = 57;
const CAPS: u8 = 0x3a;
/// The keys that are held for others: macOS's number, the PC's, their kind, and
/// the bit that tells the left one from the right one, from Apple's IOLLEvent.h.
const HELD: [(u16, u8, usize, usize); 8] = [
    (56, 0x2a, SHIFT, 0x2),
    (60, 0x36, SHIFT, 0x4),
    (59, 0x1d, CONTROL, 0x1),
    (62, 0x9d, CONTROL, 0x2000),
    (58, 0x38, OPTION, 0x20),
    (61, 0xb8, OPTION, 0x40),
    // The Windows keys.
    (55, 0xdb, COMMAND, 0x8),
    (54, 0xdc, COMMAND, 0x10),
];
const SHIFT: usize = 0;
const CONTROL: usize = 1;
const OPTION: usize = 2;
const COMMAND: usize = 3;

/// What macOS says about the keys that are held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    /// Shift, Control, Option and Command.
    pub held: [bool; 4],
    pub caps_lock: bool,
}

/// The number for a PC. `iso`: this keyboard has a key between the left Shift
/// and Z. macOS then swaps its numbers with those of the key below Esc.
fn number(mac: u16, iso: bool) -> Option<u8> {
    match (mac, iso) {
        (50, false) | (10, true) => return Some(0x29),
        (10, false) | (50, true) => return Some(0x56),
        _ => {}
    }
    KEYS.iter().chain(&PAD).find(|k| k.0 == mac).map(|k| k.1)
}

/// QEMU presses Caps Lock or Num Lock itself if they do not match this.
fn sym(code: u8, flags: Flags) -> u32 {
    let letter = KEYS[..26].iter().position(|k| k.1 == code);
    match letter {
        Some(n) => (if flags.held[SHIFT] != flags.caps_lock { 'A' } else { 'a' }) as u32 + n as u32,
        // A number pad on a Mac always writes numbers. This is its point.
        None if (0x47..=0x53).contains(&code) => 0xffae,
        None => 0,
    }
}

/// The keys that the guest believes to be held.
#[derive(Debug, Default)]
pub struct Keyboard {
    held: Vec<u8>,
    /// ⌘ is held, but the guest does not know it yet. Most of the time a shortcut
    /// of this Mac follows, and Windows would open its Start menu.
    waiting: Option<u8>,
    caps_lock: Option<bool>,
}

impl Keyboard {
    fn send(&mut self, code: u8, down: bool, sym: u32, out: &mut Vec<Say>) {
        let had = self.held.contains(&code);
        self.held.retain(|c| *c != code);
        if down {
            self.held.push(code);
        }
        // Letting go of a key that went down somewhere else means nothing here.
        if down || had {
            out.push(Say::Key { code, sym, down });
        }
    }

    /// Something was pressed or clicked while ⌘ was held.
    pub fn used_command(&mut self) {
        self.waiting = None;
    }

    /// A key that is not held for others. macOS repeats it while it is down, and
    /// so does this.
    pub fn key(&mut self, mac: u16, down: bool, flags: Flags, iso: bool) -> Vec<Say> {
        let mut out = Vec::new();
        let Some(code) = number(mac, iso) else { return out };
        if down {
            self.match_flags(flags, &mut out);
        }
        self.send(code, down, sym(code, flags), &mut out);
        out
    }

    /// Other windows can swallow a part of what happened to these keys.
    fn match_flags(&mut self, flags: Flags, out: &mut Vec<Say>) {
        for (kind, wanted) in flags.held.into_iter().enumerate() {
            let own = HELD.iter().filter(|k| k.2 == kind).map(|k| k.1);
            let held: Vec<u8> = own.clone().filter(|c| self.held.contains(c)).collect();
            if wanted && held.is_empty() {
                let known = if kind == COMMAND { self.waiting.take() } else { None };
                if let Some(code) = known.or(own.clone().next()) {
                    self.send(code, true, 0, out);
                }
            } else if !wanted {
                for code in held {
                    self.send(code, false, 0, out);
                }
            }
        }
    }

    /// Shift and its kind, and Caps Lock. `alone`: no other key was pressed since
    /// this one went down.
    pub fn held_key(&mut self, mac: u16, down: bool, flags: Flags, alone: bool) -> Vec<Say> {
        let mut out = Vec::new();
        if mac == CAPS_LOCK {
            // macOS tells of the change, not of the key.
            if self.caps_lock.replace(flags.caps_lock) != Some(flags.caps_lock) {
                self.send(CAPS, true, 0, &mut out);
                self.send(CAPS, false, 0, &mut out);
            }
            return out;
        }
        let Some((_, code, kind, _)) = HELD.into_iter().find(|k| k.0 == mac) else { return out };
        if kind != COMMAND {
            // With ⌘, this is the beginning of a shortcut.
            if down {
                self.waiting = None;
            }
            self.send(code, down, 0, &mut out);
        } else if down {
            self.waiting = Some(code);
        } else {
            if self.waiting.take() == Some(code) && alone {
                self.send(code, true, 0, &mut out);
            }
            self.send(code, false, 0, &mut out);
        }
        out
    }

    /// Whether such a key went down or up: macOS only says that something is
    /// different. `bits` are all that came with it.
    pub fn goes_down(&self, mac: u16, flags: Flags, bits: usize) -> bool {
        let Some((_, code, kind, side)) = HELD.into_iter().find(|k| k.0 == mac) else { return false };
        if HELD.iter().any(|k| bits & k.3 != 0) {
            return bits & side != 0;
        }
        // Programs that press keys often leave these bits out.
        flags.held[kind] && !self.held.contains(&code) && self.waiting != Some(code)
    }

    /// Lets go of everything, for a window that is no longer in front.
    pub fn release(&mut self) -> Vec<Say> {
        self.waiting = None;
        self.held.drain(..).rev().map(|code| Say::Key { code, sym: 0, down: false }).collect()
    }
}

/// These keys together, down and up again.
pub fn chord(codes: &[u8]) -> Vec<Say> {
    let down = codes.iter().map(|c| Say::Key { code: *c, sym: 0, down: true });
    down.chain(codes.iter().rev().map(|c| Say::Key { code: *c, sym: 0, down: false })).collect()
}
pub const CONTROL_ALT_DELETE: [u8; 3] = [0x1d, 0x38, 0xd3];
pub const PRINT_SCREEN: [u8; 1] = [0x54];
pub const WINDOWS_KEY: [u8; 1] = [0xdb];
pub const CONTROL_X: [u8; 2] = [0x1d, 0x2d];
pub const CONTROL_C: [u8; 2] = [0x1d, 0x2e];
pub const CONTROL_V: [u8; 2] = [0x1d, 0x2f];

/// Turns the smooth scrolling of a Mac into the steps of a mouse wheel.
#[derive(Debug, Default)]
pub struct Wheel(f64);

impl Wheel {
    /// About three lines of text, which is what a step means to most guests.
    const STEP: f64 = 36.0;

    /// Returns the steps to take now, upwards if positive.
    pub fn turn(&mut self, by: f64, smooth: bool) -> i32 {
        if !by.is_finite() || by == 0.0 {
            return 0;
        }
        if !smooth {
            // A wheel with steps. Turned fast, macOS makes more of each.
            self.0 = 0.0;
            return by.signum() as i32 * by.abs().round().clamp(1.0, 8.0) as i32;
        }
        if self.0 * by < 0.0 {
            self.0 = 0.0;
        }
        self.0 += by;
        let steps = (self.0 / Self::STEP).trunc().clamp(-8.0, 8.0);
        self.0 -= steps * Self::STEP;
        steps as i32
    }
}

/// Where the guest's picture is in its window, in points.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Place {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Each pixel of the guest is a square of whole pixels on this Mac, so it can
    /// be drawn with sharp edges.
    pub sharp: bool,
}

impl Place {
    /// As large as possible, in the middle. `density`: 2 on a Retina screen.
    pub fn new(window: (f64, f64), picture: (usize, usize), density: f64) -> Self {
        let (w, h) = (picture.0 as f64, picture.1 as f64);
        if w < 1.0 || h < 1.0 || window.0 < 1.0 || window.1 < 1.0 || density <= 0.0 {
            return Self::default();
        }
        let (across, down) = (window.0 * density / w, window.1 * density / h);
        let (mut scale, side) = if across < down { (across, w) } else { (down, h) };
        // Guests round their size down to a multiple of eight. A thin black edge
        // is better than text that is blurred everywhere.
        let whole = (scale + 1e-6).floor();
        let sharp = whole >= 1.0 && (scale / whole - 1.0) * side <= 8.0;
        if sharp {
            scale = whole;
        }
        let middle = |room: f64, size: f64| ((room * density - size) / 2.0).round() / density;
        let (width, height) = (w * scale, h * scale);
        Self {
            x: middle(window.0, width),
            y: middle(window.1, height),
            width: width / density,
            height: height / density,
            sharp,
        }
    }

    /// The guest's pixel at a point of the window, measured from the top left.
    /// Next to the picture, it is the nearest one.
    pub fn pixel(&self, x: f64, y: f64, picture: (usize, usize)) -> (u16, u16) {
        let find = |at: f64, start: f64, length: f64, pixels: usize| {
            let last = pixels.saturating_sub(1).min(u16::MAX.into()) as f64;
            let n = ((at - start) / length * pixels as f64).floor();
            // Without a picture, this is no number at all.
            if n.is_finite() && n > 0.0 { n.min(last) as u16 } else { 0 }
        };
        (find(x, self.x, self.width, picture.0), find(y, self.y, self.height, picture.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Flags = Flags { held: [false; 4], caps_lock: false };
    const S: u16 = 56;
    const CMD: u16 = 55;

    fn with(kinds: &[usize]) -> Flags {
        let mut f = NONE;
        for k in kinds {
            f.held[*k] = true;
        }
        f
    }
    /// Like "+1d -1d".
    fn text(all: &[Say]) -> String {
        let one = |s: &Say| match s {
            Say::Key { code, down, .. } => format!("{}{code:x}", if *down { '+' } else { '-' }),
            other => panic!("{other:?}"),
        };
        all.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn every_key_has_a_place_of_its_own() {
        let all: Vec<(u16, u8)> =
            KEYS.into_iter().chain(PAD).chain(HELD.map(|k| (k.0, k.1))).chain([(CAPS_LOCK, CAPS), (50, 0x29), (10, 0x56)]).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| a.0 != b.0 && a.1 != b.1), "{a:?}");
        }
        assert_eq!([number(50, false), number(10, false), number(50, true), number(10, true)], [0x29, 0x56, 0x56, 0x29].map(Some));
        assert_eq!(number(63, false), None, "the globe key");
    }

    #[test]
    fn locks_follow_this_mac() {
        // QEMU compares the case of letters with Shift.
        let caps = Flags { caps_lock: true, ..NONE };
        let both = Flags { caps_lock: true, ..with(&[SHIFT]) };
        for (flags, a, z) in [(NONE, 'a', 'z'), (with(&[SHIFT]), 'A', 'Z'), (caps, 'A', 'Z'), (both, 'a', 'z')] {
            assert_eq!((sym(0x1e, flags), sym(0x2c, flags)), (a as u32, z as u32));
        }
        // Every key of the number pad, or minus would turn Num Lock off.
        assert!((0x47..=0x53).all(|c| sym(c, NONE) == 0xffae));
        assert_eq!((sym(0x1c, NONE), sym(0xc8, NONE)), (0, 0));

        let mut k = Keyboard::default();
        assert_eq!(text(&k.held_key(CAPS_LOCK, true, caps, true)), "+3a -3a");
        assert_eq!(text(&k.held_key(CAPS_LOCK, false, caps, true)), "", "still on");
        assert_eq!(text(&k.held_key(CAPS_LOCK, false, NONE, true)), "+3a -3a");
    }

    #[test]
    fn command_waits_for_what_follows() {
        let mut k = Keyboard::default();
        // Alone, it is the Windows key.
        assert_eq!(text(&k.held_key(CMD, true, with(&[COMMAND]), false)), "");
        assert_eq!(text(&k.held_key(CMD, false, NONE, true)), "+db -db");
        // A shortcut of this Mac, seen here or not.
        k.held_key(CMD, true, with(&[COMMAND]), false);
        assert_eq!(text(&k.held_key(CMD, false, NONE, false)), "");
        k.held_key(CMD, true, with(&[COMMAND]), false);
        k.used_command();
        assert_eq!(text(&k.held_key(CMD, false, NONE, true)), "");
        // ⌘E opens Explorer, and so it does after ⌘V.
        for used in [false, true] {
            k.held_key(CMD, true, with(&[COMMAND]), false);
            if used {
                k.used_command();
            }
            assert_eq!(text(&k.key(14, true, with(&[COMMAND]), false)), "+db +12");
            assert_eq!(text(&k.key(14, false, with(&[COMMAND]), false)), "-12");
            assert_eq!(text(&k.held_key(CMD, false, NONE, false)), "-db");
        }
        // ⌘⇧4 takes a picture on this Mac. ⌘⇧S does in Windows.
        k.held_key(CMD, true, with(&[COMMAND]), false);
        assert_eq!(text(&k.held_key(S, true, with(&[COMMAND, SHIFT]), false)), "+2a");
        assert_eq!(text(&k.key(1, true, with(&[COMMAND, SHIFT]), false)), "+db +1f");
        assert_eq!(text(&k.release()), "-1f -db -2a");
        k.held_key(CMD, true, with(&[COMMAND]), false);
        k.held_key(S, true, with(&[COMMAND, SHIFT]), false);
        assert_eq!(text(&k.held_key(S, false, with(&[COMMAND]), true)), "-2a");
        assert_eq!(text(&k.held_key(CMD, false, NONE, true)), "");
    }

    #[test]
    fn no_key_stays_down() {
        let mut k = Keyboard::default();
        assert_eq!(text(&k.key(0, false, NONE, false)), "", "it went down somewhere else");
        k.held_key(59, true, with(&[CONTROL]), false);
        k.key(8, true, with(&[CONTROL]), false);
        assert_eq!(text(&k.key(8, true, with(&[CONTROL]), false)), "+2e", "held down, it repeats");
        assert_eq!(text(&k.release()), "-2e -1d");
        assert_eq!(text(&k.release()), "");
        // Shift was let go, or pressed, while another window was in front.
        k.held_key(S, true, with(&[SHIFT]), false);
        assert_eq!(text(&k.key(0, true, NONE, false)), "-2a +1e");
        assert_eq!(text(&k.key(1, true, with(&[OPTION]), false)), "+38 +1f");
        // The right one counts as well, and nothing is pressed twice.
        k.release();
        k.held_key(61, true, with(&[OPTION]), false);
        assert_eq!(text(&k.key(1, true, with(&[OPTION]), false)), "+1f");
        assert_eq!(text(&chord(&CONTROL_ALT_DELETE)), "+1d +38 +d3 -d3 -38 -1d");
        // macOS's numbers for X, C and V.
        for (keys, mac) in [(CONTROL_X, 7), (CONTROL_C, 8), (CONTROL_V, 9)] {
            assert_eq!(Some(keys[1]), number(mac, false));
            assert_eq!(keys[0], 0x1d);
        }
    }

    #[test]
    fn left_and_right_keys_are_told_apart() {
        let mut k = Keyboard::default();
        let shift = with(&[SHIFT]);
        // The right one goes down, then the left one, and the right one up.
        assert!(k.goes_down(60, shift, 0x4) && k.goes_down(S, shift, 0x6) && !k.goes_down(60, shift, 0x2));
        assert!(!k.goes_down(S, NONE, 0) && !k.goes_down(63, shift, 0x2));
        // Without a word on the side.
        assert!(k.goes_down(S, shift, 0) && k.goes_down(CMD, with(&[COMMAND]), 0));
        k.held_key(S, true, shift, false);
        k.held_key(CMD, true, with(&[COMMAND]), false);
        assert!(!k.goes_down(S, shift, 0) && !k.goes_down(CMD, with(&[COMMAND]), 0));
    }

    #[test]
    fn scrolling_becomes_steps() {
        let mut w = Wheel::default();
        // A finger that moves slowly still gets there.
        let steps: i32 = (0..72).map(|_| w.turn(1.0, true)).sum();
        assert_eq!(steps, 2);
        // Turning back starts anew.
        w.turn(35.0, true);
        assert_eq!((w.turn(-35.0, true), w.turn(-1.0, true)), (0, -1));
        assert_eq!(w.turn(0.0, true), 0);
        // A plain wheel: one step at least, and not too many.
        assert_eq!([0.1, 1.0, 3.2, 90.0, -0.1].map(|d| w.turn(d, false)), [1, 1, 3, 8, -1]);
        assert_eq!(w.turn(f64::NAN, true), 0);
    }

    #[test]
    fn the_picture_fits_its_window() {
        // As configured, on a Retina screen.
        let p = Place::new((1280.0, 800.0), (1280, 800), 2.0);
        assert_eq!(p, Place { x: 0.0, y: 0.0, width: 1280.0, height: 800.0, sharp: true });
        assert_eq!(p.pixel(0.0, 0.0, (1280, 800)), (0, 0));
        assert_eq!(p.pixel(1279.9, 799.9, (1280, 800)), (1279, 799));
        assert_eq!(p.pixel(-5.0, 5000.0, (1280, 800)), (0, 799));
        // The guest took 1400 x 872 for a window of 1403 x 873.
        let p = Place::new((1403.0, 873.0), (1400, 872), 2.0);
        assert_eq!((p.width, p.height, p.x, p.y, p.sharp), (1400.0, 872.0, 1.5, 0.5, true));
        assert_eq!(p.pixel(1.4, 0.4, (1400, 872)), (0, 0));
        assert_eq!(p.pixel(2.6, 1.6, (1400, 872)), (1, 1));
        // Another shape: black at the sides.
        let p = Place::new((1000.0, 500.0), (800, 600), 1.0);
        assert!(!p.sharp && (p.height - 500.0).abs() < 1e-9 && (p.width - 2000.0 / 3.0).abs() < 1e-9, "{p:?}");
        assert_eq!(p.pixel(501.0, 250.3, (800, 600)), (400, 300));
        // Larger than the window, and without anything to show.
        let p = Place::new((800.0, 500.0), (2560, 1600), 1.0);
        assert!(!p.sharp && p.width == 800.0, "{p:?}");
        for (window, picture) in [((0.0, 0.0), (10, 10)), ((10.0, 10.0), (0, 0))] {
            let p = Place::new(window, picture, 2.0);
            assert_eq!((p, p.pixel(3.0, 3.0, picture)), (Place::default(), (0, 0)));
        }
    }
}

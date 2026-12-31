//! Text as key presses, for guests that cannot share a clipboard: text
//! consoles, login prompts and installers.

use crate::{Error, Result};
use std::collections::HashMap;

/// Longer texts take minutes. A file is quicker, and nothing gets lost.
pub const MOST: usize = 10_000;

/// macOS's numbers for the keys that are held for others.
pub const SHIFT: u16 = 56;
pub const OPTION: u16 = 58;
/// The key next to the left Shift that American keyboards do not have.
const EXTRA: u16 = 10;

/// Every key that writes something: macOS's number, QEMU's name, and what it
/// writes on an American keyboard, alone and with Shift.
const KEYS: [(u16, &str, char, char); 50] = [
    (0, "a", 'a', 'A'),
    (1, "s", 's', 'S'),
    (2, "d", 'd', 'D'),
    (3, "f", 'f', 'F'),
    (4, "h", 'h', 'H'),
    (5, "g", 'g', 'G'),
    (6, "z", 'z', 'Z'),
    (7, "x", 'x', 'X'),
    (8, "c", 'c', 'C'),
    (9, "v", 'v', 'V'),
    (11, "b", 'b', 'B'),
    (12, "q", 'q', 'Q'),
    (13, "w", 'w', 'W'),
    (14, "e", 'e', 'E'),
    (15, "r", 'r', 'R'),
    (16, "y", 'y', 'Y'),
    (17, "t", 't', 'T'),
    (18, "1", '1', '!'),
    (19, "2", '2', '@'),
    (20, "3", '3', '#'),
    (21, "4", '4', '$'),
    (22, "6", '6', '^'),
    (23, "5", '5', '%'),
    (24, "equal", '=', '+'),
    (25, "9", '9', '('),
    (26, "7", '7', '&'),
    (27, "minus", '-', '_'),
    (28, "8", '8', '*'),
    (29, "0", '0', ')'),
    (30, "bracket_right", ']', '}'),
    (31, "o", 'o', 'O'),
    (32, "u", 'u', 'U'),
    (33, "bracket_left", '[', '{'),
    (34, "i", 'i', 'I'),
    (35, "p", 'p', 'P'),
    (36, "ret", '\n', '\n'),
    (37, "l", 'l', 'L'),
    (38, "j", 'j', 'J'),
    (39, "apostrophe", '\'', '"'),
    (40, "k", 'k', 'K'),
    (41, "semicolon", ';', ':'),
    (42, "backslash", '\\', '|'),
    (43, "comma", ',', '<'),
    (44, "slash", '/', '?'),
    (45, "n", 'n', 'N'),
    (46, "m", 'm', 'M'),
    (47, "dot", '.', '>'),
    (48, "tab", '\t', '\t'),
    (49, "spc", ' ', ' '),
    (50, "grave_accent", '`', '~'),
];

/// QEMU's name of a key.
pub fn qcode(code: u16) -> Option<&'static str> {
    match code {
        SHIFT => Some("shift"),
        OPTION => Some("alt"),
        EXTRA => Some("less"),
        _ => KEYS.iter().find(|k| k.0 == code).map(|k| k.1),
    }
}

/// One character: a key, and what is held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub text: char,
    pub code: u16,
    pub shift: bool,
    pub option: bool,
}

/// One key going down or up, and what is held afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: u16,
    pub down: bool,
    pub shift: bool,
    pub option: bool,
}
impl Key {
    pub fn is_held(&self) -> bool {
        matches!(self.code, SHIFT | OPTION)
    }
}

impl Stroke {
    /// Lets go of everything at the end, so that it does not matter what the
    /// user presses between two characters.
    pub fn keys(&self) -> Vec<Key> {
        let mut out = Vec::with_capacity(6);
        let (mut shift, mut option) = (false, false);
        if self.shift {
            shift = true;
            out.push(Key { code: SHIFT, down: true, shift, option });
        }
        if self.option {
            option = true;
            out.push(Key { code: OPTION, down: true, shift, option });
        }
        out.push(Key { code: self.code, down: true, shift, option });
        out.push(Key { code: self.code, down: false, shift, option });
        if self.option {
            option = false;
            out.push(Key { code: OPTION, down: false, shift, option });
        }
        if self.shift {
            shift = false;
            out.push(Key { code: SHIFT, down: false, shift, option });
        }
        out
    }
}

/// Which keys write which character.
pub struct Layout(HashMap<char, Stroke>);

impl Layout {
    pub fn us() -> Self {
        let mut all = HashMap::new();
        for (code, _, plain, shifted) in KEYS {
            for (text, shift) in [(plain, false), (shifted, true)] {
                all.entry(text).or_insert(Stroke { text, code, shift, option: false });
            }
        }
        Self(all)
    }

    /// Asks `writes(code, shift, option)` for every key. A layout without Latin
    /// letters is no use for commands: guests then have the American one.
    pub fn read(writes: impl Fn(u16, bool, bool) -> Option<char>) -> Self {
        let mut all = HashMap::new();
        for (shift, option) in [(false, false), (true, false), (false, true), (true, true)] {
            for code in KEYS.iter().map(|k| k.0).chain([EXTRA]) {
                if let Some(text) = writes(code, shift, option).filter(|c| !c.is_control() && *c != ' ') {
                    all.entry(text).or_insert(Stroke { text, code, shift, option });
                }
            }
        }
        let us = Self::us();
        if !('a'..='z').all(|c| all.contains_key(&c)) {
            return us;
        }
        // These are the same everywhere.
        for c in ['\n', '\t', ' '] {
            all.insert(c, us.0[&c]);
        }
        Self(all)
    }

    /// All of the text or nothing: half a command can do harm. With the Option
    /// key a Mac writes other characters than a PC, so only macOS gets it.
    pub fn strokes(&self, text: &str, option: bool) -> Result<Vec<Stroke>> {
        let mut unknown: Vec<char> = Vec::new();
        let mut out = Vec::with_capacity(text.len());
        for c in text.chars() {
            match self.0.get(&c).filter(|s| option || !s.option) {
                Some(s) => out.push(*s),
                None if unknown.contains(&c) => {}
                None => unknown.push(c),
            }
        }
        if unknown.is_empty() {
            return Ok(out);
        }
        let more = if unknown.len() > 12 { " and others" } else { "" };
        let list: Vec<String> = unknown.iter().take(12).map(|c| c.escape_debug().to_string()).collect();
        Err(Error::invalid(format!(
            "Nothing was typed, because this Mac's keyboard layout has no simple key for: {}{more}. Replace them, or \
             copy the text into the guest as a file.",
            list.join(" ")
        )))
    }
}

/// Text from a clipboard as it should be typed. Line breaks at the end go: they
/// would run a command before anyone has read it.
pub fn tidy(text: &str) -> Result<String> {
    let text = text.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}'], "\n").replace('\u{a0}', " ");
    let text = text.trim_end_matches('\n');
    if text.is_empty() {
        return Err(Error::invalid("There is no text to paste."));
    }
    let n = text.chars().count();
    if n > MOST {
        return Err(Error::invalid(format!(
            "This text has {n} characters. Up to {MOST} can be pasted. Copy it into the guest as a file instead."
        )));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(l: &Layout, text: &str) -> Vec<(u16, bool, bool)> {
        l.strokes(text, false).unwrap().iter().map(|s| (s.code, s.shift, s.option)).collect()
    }

    #[test]
    fn an_american_keyboard_writes_all_of_ascii() {
        let l = Layout::us();
        let all: String = (' '..='~').chain(['\n', '\t']).collect();
        assert_eq!(l.strokes(&all, false).unwrap().len(), 97);
        assert_eq!(typed(&l, "a A/?\n"), [(0, false, false), (49, false, false), (0, true, false), (44, false, false), (44, true, false), (36, false, false)]);
        let mut codes: Vec<u16> = KEYS.iter().map(|k| k.0).collect();
        codes.dedup();
        assert_eq!(codes.len(), KEYS.len());
        assert!(KEYS.iter().all(|k| qcode(k.0) == Some(k.1)));
    }

    #[test]
    fn other_layouts_move_keys() {
        // A German Mac: y and z change places, @ needs the Option key.
        let german = Layout::read(|code, shift, option| match (code, shift, option) {
            (6, false, false) => Some('y'),
            (16, false, false) => Some('z'),
            (37, false, true) => Some('@'),
            (EXTRA, false, false) => Some('<'),
            (_, _, true) => None,
            _ => KEYS.iter().find(|k| k.0 == code).map(|k| if shift { k.3 } else { k.2 }).filter(|c| !"@<".contains(*c)),
        });
        assert_eq!(typed(&german, "yz<"), [(6, false, false), (16, false, false), (EXTRA, false, false)]);
        assert!(german.strokes("a@b", true).unwrap()[1].option);
        let e = german.strokes("a@b@é", false).unwrap_err();
        assert!(e.message.contains("for: @ é."), "{}", e.message);
        // Greek has no Latin letters, and a broken answer has nothing at all.
        for l in [Layout::read(|c, _, _| (c == 0).then_some('α')), Layout::read(|_, _, _| Some(' '))] {
            assert_eq!(typed(&l, "a@"), [(0, false, false), (19, true, false)]);
        }
    }

    #[test]
    fn held_keys_are_let_go_after_each_character() {
        let s = Layout::us().strokes("A", false).unwrap()[0];
        let k: Vec<_> = s.keys().iter().map(|k| (k.code, k.down, k.shift)).collect();
        assert_eq!(k, [(SHIFT, true, true), (0, true, true), (0, false, true), (SHIFT, false, false)]);
        let both = Stroke { option: true, ..s }.keys();
        assert_eq!(both.len(), 6);
        assert!(!both[5].shift && !both[5].option && both[5].is_held());
    }

    #[test]
    fn clipboards_are_tidied() {
        assert_eq!(tidy("ls\r\ncd\u{a0}/\r\n\n").unwrap(), "ls\ncd /");
        assert!(tidy("\n\r\n").is_err());
        assert!(tidy(&"x".repeat(MOST)).is_ok());
        assert!(tidy(&"x".repeat(MOST + 1)).unwrap_err().message.contains("10001"));
    }
}

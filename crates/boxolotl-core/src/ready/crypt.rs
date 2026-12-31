//! The form in which Linux keeps passwords ("SHA-crypt", method 6), after the
//! public description by Ulrich Drepper. The password itself is stored nowhere.

use sha2::{Digest, Sha512};

const LETTERS: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ROUNDS: usize = 5000;

fn repeat(b: &[u8], len: usize) -> Vec<u8> {
    b.iter().copied().cycle().take(len).collect()
}

fn hash(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().to_vec()
}

/// 16 letters, 96 bits of chance.
pub fn salt() -> String {
    // The two fixed fields of a random UUID are in bytes 6 and 8.
    let (a, b) = (uuid::Uuid::new_v4().into_bytes(), uuid::Uuid::new_v4().into_bytes());
    let chance = a.iter().chain(&b).enumerate().filter(|(i, _)| ![6, 8].contains(&(i % 16)));
    chance.take(16).map(|(_, b)| char::from(LETTERS[usize::from(b & 63)])).collect()
}

pub fn sha512(password: &str, salt: &str) -> String {
    let (pw, s) = (password.as_bytes(), salt.as_bytes());
    let b = hash(&[pw, s, pw]);
    let mut parts = vec![pw, s];
    let fill = repeat(&b, pw.len());
    parts.push(&fill);
    let mut n = pw.len();
    while n > 0 {
        parts.push(if n & 1 == 1 { &b } else { pw });
        n >>= 1;
    }
    let mut a = hash(&parts);
    let p = repeat(&hash(&vec![pw; pw.len()]), pw.len());
    let s = repeat(&hash(&vec![s; 16 + usize::from(a[0])]), s.len());
    for i in 0..ROUNDS {
        let mut parts: Vec<&[u8]> = vec![if i % 2 == 1 { &p } else { &a }];
        if i % 3 != 0 {
            parts.push(&s);
        }
        if i % 7 != 0 {
            parts.push(&p);
        }
        parts.push(if i % 2 == 1 { &a } else { &p });
        a = hash(&parts);
    }
    let mut out = format!("$6${salt}$");
    let mut put = |mut w: usize, letters: usize| {
        for _ in 0..letters {
            out.push(char::from(LETTERS[w & 63]));
            w >>= 6;
        }
    };
    let (mut x, mut y, mut z) = (0, 21, 42);
    for _ in 0..21 {
        put(usize::from(a[x]) << 16 | usize::from(a[y]) << 8 | usize::from(a[z]), 4);
        (x, y, z) = (y + 1, z + 1, x + 1);
    }
    put(usize::from(a[63]), 2);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_look_as_linux_expects_them() {
        // From `openssl passwd -6`.
        assert_eq!(
            sha512("Hello world!", "saltstring"),
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
        let s = salt();
        assert!(s.len() == 16 && s != salt() && s.bytes().all(|b| LETTERS.contains(&b)), "{s}");
    }

    /// Against another program that can do it.
    #[cfg(target_os = "linux")]
    #[test]
    fn openssl_agrees() {
        for pw in ["a", "pass word", "gr\u{fc}\u{df}e \u{1f600}", &"x".repeat(63), &"y7".repeat(32), &"long ".repeat(30)] {
            let salt = salt();
            let out = std::process::Command::new("openssl").args(["passwd", "-6", "-salt", &salt, "--", pw]).output();
            let Ok(out) = out else { return };
            assert_eq!(sha512(pw, &salt), String::from_utf8(out.stdout).unwrap().trim(), "{pw}");
        }
    }
}

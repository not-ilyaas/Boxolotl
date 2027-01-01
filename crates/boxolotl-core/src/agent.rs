//! Client for the QEMU guest agent.
//!
//! Hyper-V's integration services need Microsoft drivers in the guest. The
//! QEMU guest agent does the same jobs, ships with every major Linux
//! distribution, and has a Windows installer. Both of our engines give it the
//! serial channel it looks for.

use crate::ipc::GuestInfo;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::Ipv4Addr;

/// The channel name the agent looks for inside the guest.
pub const PORT_NAME: &str = "org.qemu.guest_agent.0";
const MAX_REPLY: usize = 1 << 20;
/// Of a file in the guest at once. Linux only gives out its screen in steps of
/// four bytes, one for each character.
const READ: usize = 192 << 10;
/// More than any text screen has.
const SCREEN: usize = 4 << 20;

/// `S` must return an error or 0 when nothing arrives for a while.
pub struct Agent<S> {
    link: S,
    synced: bool,
    next: u64,
}

impl<S: Read + Write> Agent<S> {
    pub fn new(link: S) -> Self {
        Self { link, synced: false, next: u64::from(std::process::id()) << 20 }
    }

    fn read_reply(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut b = [0u8; 1];
        loop {
            match self.link.read(&mut b) {
                Ok(1) if b[0] == b'\n' => {
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
                Ok(1) if b[0] == 0xff => out.clear(),
                Ok(1) if out.len() < MAX_REPLY => out.push(b[0]),
                Ok(1) => return Err(Error::corrupt("The guest agent's answer is too long.")),
                _ => return Err(Error::new("no_agent", "The guest agent does not answer.")),
            }
        }
    }

    /// Throws away stale answers, so replies always match their question.
    fn sync(&mut self) -> Result<()> {
        if self.synced {
            return Ok(());
        }
        self.next += 1;
        let id = self.next;
        let mut msg = vec![0xff];
        msg.extend(serde_json::to_vec(&json!({"execute": "guest-sync-delimited", "arguments": {"id": id}}))?);
        msg.push(b'\n');
        self.link.write_all(&msg)?;
        for _ in 0..64 {
            let r = self.read_reply()?;
            if serde_json::from_slice::<Value>(&r).is_ok_and(|v| v["return"].as_u64() == Some(id)) {
                self.synced = true;
                return Ok(());
            }
        }
        Err(Error::new("no_agent", "The guest agent is out of step."))
    }

    pub fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        self.sync()?;
        let mut m = json!({"execute": command});
        if !arguments.is_null() {
            m["arguments"] = arguments;
        }
        let mut line = serde_json::to_vec(&m)?;
        line.push(b'\n');
        let r = self.link.write_all(&line).map_err(Into::into).and_then(|()| self.read_reply());
        let r = r.inspect_err(|_| self.synced = false)?;
        let v: Value = serde_json::from_slice(&r)?;
        if let Some(e) = v.get("error") {
            let d = e["desc"].as_str().unwrap_or("unknown error");
            return Err(Error::new("agent", format!("The guest agent reported: {d}")));
        }
        Ok(v["return"].clone())
    }

    pub fn ping(&mut self) -> bool {
        self.execute("guest-ping", Value::Null).is_ok()
    }

    /// The agent does not answer this one, because the guest is going down.
    pub fn shutdown(&mut self) -> Result<()> {
        self.sync()?;
        self.synced = false;
        self.link.write_all(b"{\"execute\":\"guest-shutdown\",\"arguments\":{\"mode\":\"powerdown\"}}\n")?;
        Ok(())
    }

    pub fn set_time(&mut self, unix_ns: i64) -> Result<()> {
        self.execute("guest-set-time", json!({"time": unix_ns})).map(drop)
    }

    /// Flushes and freezes all file systems. Returns how many.
    pub fn freeze(&mut self) -> Result<u64> {
        Ok(self.execute("guest-fsfreeze-freeze", Value::Null)?.as_u64().unwrap_or(0))
    }
    pub fn thaw(&mut self) -> Result<()> {
        self.execute("guest-fsfreeze-thaw", Value::Null).map(drop)
    }

    pub fn info(&mut self) -> Result<GuestInfo> {
        let os = self.execute("guest-get-osinfo", Value::Null).unwrap_or_default();
        let host = self.execute("guest-get-host-name", Value::Null).unwrap_or_default();
        let net = self.execute("guest-network-get-interfaces", Value::Null)?;
        let addresses = net
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["ip-addresses"].as_array())
            .flatten()
            .filter_map(|a| a["ip-address"].as_str())
            .filter(|a| *a != "::1" && !a.starts_with("127.") && !a.to_lowercase().starts_with("fe80"))
            .take(16)
            .map(str::to_owned)
            .collect();
        let adapters = net
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| Some((i["hardware-address"].as_str()?, i["ip-addresses"].as_array()?)))
            .flat_map(|(mac, all)| all.iter().map(move |a| (mac, a)))
            .filter_map(|(mac, a)| Some((mac.to_lowercase(), a["ip-address"].as_str()?.parse::<Ipv4Addr>().ok()?)))
            .filter(|(_, ip)| !ip.is_loopback() && !ip.is_link_local())
            .take(64)
            .collect();
        Ok(GuestInfo {
            hostname: host["host-name"].as_str().map(str::to_owned),
            system: os["pretty-name"].as_str().map(str::to_owned),
            addresses,
            adapters,
        })
    }

    fn read_file(&mut self, path: &str, most: usize) -> Result<Vec<u8>> {
        let h = self
            .execute("guest-file-open", json!({"path": path, "mode": "r"}))?
            .as_i64()
            .ok_or_else(|| Error::new("agent", "The guest agent could not open the file."))?;
        let r: Result<_> = (|| {
            let mut out = Vec::new();
            while out.len() < most {
                let r = self.execute("guest-file-read", json!({"handle": h, "count": READ.min(most - out.len())}))?;
                let b = from_base64(r["buf-b64"].as_str().unwrap_or(""))
                    .ok_or_else(|| Error::corrupt("The guest agent's answer makes no sense."))?;
                out.extend(&b);
                if b.is_empty() || r["eof"] == true {
                    break;
                }
            }
            Ok(out)
        })();
        let closed = self.execute("guest-file-close", json!({"handle": h}));
        let out = r?;
        closed?;
        Ok(out)
    }

    /// What a Linux guest's text console shows right now. The kernel offers it
    /// as files: `vcsa` begins with the number of lines, `vcsu` has the
    /// characters. Kernels before 4.19 only have `vcs`, in the font's own code.
    pub fn screen_text(&mut self) -> Result<String> {
        let size = self.read_file("/dev/vcsa", 4).map_err(|e| match e.code.as_str() {
            "agent" => Error::unsupported(format!(
                "Only Linux with a text console gives its screen as text. {}",
                e.message
            )),
            _ => e,
        })?;
        let screen: Vec<char> = match self.read_file("/dev/vcsu", SCREEN) {
            Ok(b) if !b.is_empty() => b
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| char::from_u32(u32::from_le_bytes(*c)).unwrap_or(' '))
                .collect(),
            Err(e) if e.code != "agent" => return Err(e),
            _ => self.read_file("/dev/vcs", SCREEN)?.into_iter().map(char::from).collect(),
        };
        let lines = usize::from(*size.first().unwrap_or(&0));
        let text = lines_of(&screen, lines);
        if text.is_empty() {
            return Err(Error::new(
                "no_text",
                "There is no text console on the screen. A Linux desktop shares its clipboard when spice-vdagent is \
                 installed in it.",
            ));
        }
        Ok(text)
    }

    pub fn copy_in(&mut self, mut from: impl Read, to: &str) -> Result<u64> {
        let h = self
            .execute("guest-file-open", json!({"path": to, "mode": "wb"}))?
            .as_i64()
            .ok_or_else(|| Error::new("agent", "The guest agent could not open the file."))?;
        let r = (|| {
            let mut buf = vec![0u8; 48 << 10];
            let mut total = 0;
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    return Ok(total);
                }
                let mut sent = 0;
                while sent < n {
                    let r = self.execute(
                        "guest-file-write",
                        json!({"handle": h, "buf-b64": base64(&buf[sent..n])}),
                    )?;
                    match r["count"].as_u64() {
                        Some(c) if c > 0 && c as usize <= n - sent => sent += c as usize,
                        _ => return Err(Error::new("agent", "The guest could not write the file.")),
                    }
                }
                total += n as u64;
            }
        })();
        let closed = self.execute("guest-file-close", json!({"handle": h}));
        let total = r?;
        closed?;
        Ok(total)
    }
}

/// A screen is one long row of characters.
fn lines_of(screen: &[char], lines: usize) -> String {
    if lines == 0 || screen.len() < lines {
        return String::new();
    }
    let mut out = String::new();
    for l in screen.chunks(screen.len() / lines) {
        let l: String = l.iter().map(|c| if c.is_control() { ' ' } else { *c }).collect();
        out.push_str(l.trim_end());
        out.push('\n');
    }
    out.trim_end().to_owned()
}

pub(crate) fn from_base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for c in s.bytes().filter(|c| !matches!(c, b'=' | b'\n' | b'\r')) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let v = u32::from(c[0]) << 16
            | u32::from(*c.get(1).unwrap_or(&0)) << 8
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            s.push(if i <= c.len() { T[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A guest agent with some garbage left over from an earlier connection.
    #[derive(Default)]
    struct Fake {
        inbox: Vec<u8>,
        outbox: VecDeque<u8>,
        file: Vec<u8>,
        /// Files that can be read, and how much of the open one was.
        files: Vec<(&'static str, Vec<u8>)>,
        open: (usize, usize),
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            Ok(self.outbox.pop_front().map_or(0, |x| {
                b[0] = x;
                1
            }))
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            for &x in b {
                if x == b'\n' {
                    let v: Value = serde_json::from_slice(&std::mem::take(&mut self.inbox)).unwrap();
                    let r = match v["execute"].as_str().unwrap() {
                        "guest-sync-delimited" => {
                            self.outbox.extend(b"{\"return\": 7}\n{\"half\xff");
                            json!({"return": v["arguments"]["id"]})
                        }
                        "guest-ping" => json!({"return": {}}),
                        "guest-file-open" if v["arguments"]["mode"] == "r" => {
                            match self.files.iter().position(|f| v["arguments"]["path"] == f.0) {
                                Some(i) => {
                                    self.open = (i, 0);
                                    json!({"return": i})
                                }
                                None => json!({"error": {"desc": "No such file or directory"}}),
                            }
                        }
                        "guest-file-read" => {
                            // Short reads, as from a slow file.
                            let (all, at) = (&self.files[self.open.0].1, self.open.1);
                            let n = (v["arguments"]["count"].as_u64().unwrap() as usize).min(all.len() - at).min(80);
                            self.open.1 += n;
                            json!({"return": {"count": n, "buf-b64": base64(&all[at..at + n]), "eof": n == 0}})
                        }
                        "guest-file-open" => json!({"return": 1000}),
                        "guest-file-close" => json!({"return": {}}),
                        "guest-file-write" => {
                            let n = v["arguments"]["buf-b64"].as_str().unwrap().len();
                            self.file.push(n as u8);
                            json!({"return": {"count": n / 4 * 3 - 1, "eof": false}})
                        }
                        "guest-network-get-interfaces" => json!({"return": [
                            {"name": "lo", "ip-addresses": [{"ip-address": "127.0.0.1"}]},
                            {"name": "eth0", "hardware-address": "52:54:00:AB:00:01",
                             "ip-addresses": [{"ip-address": "192.168.64.7"}, {"ip-address": "fe80::1"}]},
                        ]}),
                        "guest-get-osinfo" => json!({"return": {"pretty-name": "Debian 13"}}),
                        c => json!({"error": {"class": "CommandNotFound", "desc": format!("no {c}")}}),
                    };
                    self.outbox.extend(serde_json::to_vec(&r).unwrap());
                    self.outbox.push_back(b'\n');
                } else if x != 0xff {
                    self.inbox.push(x);
                }
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn syncs_past_garbage_and_reads_info() {
        let mut a = Agent::new(Fake::default());
        assert!(a.ping());
        let i = a.info().unwrap();
        assert_eq!(i.addresses, ["192.168.64.7"]);
        assert_eq!(i.adapters, [("52:54:00:ab:00:01".to_owned(), Ipv4Addr::new(192, 168, 64, 7))]);
        assert_eq!(i.system.as_deref(), Some("Debian 13"));
        assert_eq!(i.hostname, None);
        assert_eq!(a.freeze().unwrap_err().code, "agent");
    }

    #[test]
    fn copies_files_despite_short_writes() {
        let mut a = Agent::new(Fake::default());
        assert_eq!(a.copy_in(&b"hello"[..], "/tmp/x").unwrap(), 5);
    }

    #[test]
    fn a_console_becomes_text() {
        let screen = |s: &str| s.chars().flat_map(|c| (c as u32).to_le_bytes()).collect::<Vec<u8>>();
        let rows = format!("{:<12}{:<12}{:12}{:<12}{:12}", "héllo ─ 1", "", "", "  $ ls\0", "");
        let sized = ("/dev/vcsa", vec![5, 12, 0, 0, b'x', 7]);
        let read = |files| Agent::new(Fake { files, ..Fake::default() }).screen_text();
        assert_eq!(read(vec![sized.clone(), ("/dev/vcsu", screen(&rows))]).unwrap(), "héllo ─ 1\n\n\n  $ ls");
        // An old kernel.
        assert_eq!(read(vec![sized.clone(), ("/dev/vcs", b"ab       cd    ".to_vec())]).unwrap(), "ab\n\n\ncd");
        assert_eq!(read(vec![sized, ("/dev/vcsu", screen(&" ".repeat(60)))]).unwrap_err().code, "no_text");
        let e = read(vec![]).unwrap_err();
        assert!(e.code == "unsupported" && e.message.ends_with("No such file or directory"), "{e:?}");
        assert_eq!(lines_of(&[], 5), "");
    }

    #[test]
    fn base64_known_answers() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("~~?>", "fn4/Pg==")] {
            assert_eq!(base64(i.as_bytes()), o);
            assert_eq!(from_base64(o).unwrap(), i.as_bytes());
        }
    }
}

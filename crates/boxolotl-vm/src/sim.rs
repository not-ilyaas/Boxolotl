//! A stand-in for computers that cannot run real machines. It has a life cycle,
//! a guest agent and made-up load, and nothing else. It is always labelled as a
//! preview.

use crate::engine::{Engine, Link, Notify, Patience, Stopped, Usage};
use crate::picture::Picture;
use boxolotl_core::agent::base64;
use boxolotl_core::drives::UsbDrive;
use boxolotl_core::ipc::{Clipboard, DrivePort};
use boxolotl_core::model::{EngineKind, VmConfig};
use boxolotl_core::typing::Layout;
use boxolotl_core::{Error, Result};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub struct Sim {
    notify: Notify,
    name: String,
    system: &'static str,
    memory: AtomicU64,
    shares_clipboard: bool,
    /// What was typed at its login prompt.
    typed: Arc<Mutex<String>>,
    takes_drives: bool,
    drives: Mutex<HashMap<String, File>>,
    born: Instant,
    seed: f32,
}

impl Sim {
    pub fn new(c: &VmConfig, notify: Notify) -> Self {
        use boxolotl_core::model::GuestOs::*;
        Self {
            notify,
            name: c.name.clone(),
            system: match c.guest {
                Linux => "Linux (preview)",
                MacOs => "macOS (preview)",
                Windows => "Windows (preview)",
                Other => "Unknown system (preview)",
            },
            memory: AtomicU64::new(c.memory.ceiling_mib()),
            shares_clipboard: c.clipboard_helper(),
            typed: Arc::default(),
            takes_drives: c.engine == EngineKind::Qemu || c.usb_drives,
            drives: Mutex::default(),
            born: Instant::now(),
            seed: f32::from(c.id.as_bytes()[0]),
        }
    }

    fn go_down(notify: Notify) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            notify(Stopped::ByGuest);
        });
    }
}

fn work(ms: u64) -> Result<()> {
    std::thread::sleep(Duration::from_millis(ms));
    Ok(())
}

impl Engine for Sim {
    fn start(&self, saved: Option<&Path>) -> Result<()> {
        if let Some(s) = saved
            && std::fs::read(s)? != b"preview"
        {
            return Err(Error::corrupt("The saved state is not from a preview machine."));
        }
        // For the tests of machines that do not stay on.
        match std::env::var("BOXOLOTL_PREVIEW_END").as_deref() {
            Ok("stop") => Self::go_down(self.notify.clone()),
            Ok("crash") => {
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(1200));
                    eprintln!("*** Something terrible happened");
                    std::process::abort();
                });
            }
            _ => {}
        }
        work(400)
    }
    fn pause(&self) -> Result<()> {
        work(80)
    }
    fn resume(&self) -> Result<()> {
        work(80)
    }
    fn power_button(&self) -> Result<()> {
        Self::go_down(self.notify.clone());
        Ok(())
    }
    fn turn_off(&self) -> Result<()> {
        work(100)
    }
    fn reset(&self) -> Result<()> {
        work(300)
    }
    fn can_save(&self) -> Result<()> {
        Ok(())
    }
    fn save(&self, to: &Path) -> Result<()> {
        std::fs::write(to, "preview")?;
        // For the tests of machines with a lot of memory.
        work(std::env::var("BOXOLOTL_PREVIEW_SAVE_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(300))
    }
    fn connect(&self) -> Result<()> {
        Err(Error::unsupported("This is a preview machine, so it has no screen. Real machines need a Mac."))
    }
    fn type_text(&self, text: &str) -> Result<()> {
        for s in Layout::us().strokes(text, false)? {
            self.typed.lock().unwrap().push(s.text);
        }
        work(text.len() as u64)
    }
    fn set_memory(&self, mib: u64) -> Result<()> {
        self.memory.store(mib, Ordering::Relaxed);
        Ok(())
    }
    fn usage(&self) -> Usage {
        let t = self.born.elapsed().as_secs_f32();
        let wave = (t / 7.0 + self.seed).sin() * 0.5 + (t / 2.3 + self.seed * 2.0).sin() * 0.3;
        let boot = (1.0 - t / 12.0).max(0.0) * 55.0;
        Usage {
            cpu: Some((14.0 + wave * 12.0 + boot).clamp(0.5, 100.0)),
            memory_mib: Some((self.memory.load(Ordering::Relaxed) as f32 * (0.35 + wave * 0.05)) as u64),
        }
    }
    fn clipboard(&self) -> Option<Clipboard> {
        self.shares_clipboard.then_some(Clipboard::Waiting)
    }
    fn drive_port(&self, c: &VmConfig) -> DrivePort {
        match (self.takes_drives, c.usb_drives) {
            (true, _) => DrivePort::Ready,
            (_, true) => DrivePort::NextStart,
            _ => DrivePort::Off,
        }
    }
    /// Leaves a mark on the drive, so that the tests can tell that it was open.
    fn plug_drive(&self, d: &UsbDrive, mut file: File, _: &File, read_only: bool) -> Result<()> {
        if !read_only {
            file.write_all(b"used")?;
        }
        self.drives.lock().unwrap().insert(d.id.clone(), file);
        Ok(())
    }
    fn unplug_drive(&self, id: &str) -> Result<()> {
        self.drives.lock().unwrap().remove(id);
        Ok(())
    }
    /// For the tests of forwarded ports. There is nobody at the agent's address.
    fn addresses(&self, _: &str) -> Vec<Ipv4Addr> {
        std::env::var("BOXOLOTL_PREVIEW_ADDRESS").ok().and_then(|a| a.parse().ok()).into_iter().collect()
    }
    fn picture(&self) -> Result<Picture> {
        let up = self.born.elapsed().as_secs();
        let safe: String = self.name.chars().map(|c| if "<>&".contains(c) { ' ' } else { c }).collect();
        let lines = [self.system.to_owned(), format!("{safe} login:"), format!("up {up} s"), "No real screen".into()];
        let text: String = lines
            .iter()
            .enumerate()
            .map(|(i, l)| format!("<text x='24' y='{}'>{l}</text>", 48 + i * 32))
            .collect();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 640 400'><rect width='640' height='400' \
             fill='#111'/><g fill='#ccc' font-family='monospace' font-size='22'>{text}</g></svg>"
        );
        Ok(Picture { mime: "image/svg+xml", data: svg.into_bytes() })
    }
    fn agent(&self) -> Option<Box<dyn Link>> {
        Some(Box::new(FakeAgent {
            name: self.name.clone(),
            system: self.system,
            notify: self.notify.clone(),
            typed: self.typed.clone(),
            input: Vec::new(),
            output: VecDeque::new(),
            // For the tests of guests without an agent.
            silent: std::env::var_os("BOXOLOTL_PREVIEW_SILENT").is_some(),
            patience: Patience::default(),
        }))
    }
    fn install(&self, _: &Path, progress: &dyn Fn(f64)) -> Result<()> {
        for i in 0..=40 {
            progress(f64::from(i) / 40.0);
            work(100)?;
        }
        Ok(())
    }
}

struct FakeAgent {
    name: String,
    system: &'static str,
    notify: Arc<dyn Fn(Stopped) + Send + Sync>,
    typed: Arc<Mutex<String>>,
    input: Vec<u8>,
    output: VecDeque<u8>,
    silent: bool,
    patience: Patience,
}

/// The size of the pretended text console, and the files that show it.
const LINES: usize = 25;
const COLUMNS: usize = 80;
const FILES: [&str; 2] = ["/dev/vcsa", "/dev/vcsu"];

impl FakeAgent {
    fn screen(&self) -> Vec<u8> {
        let text = format!("{}\n\n{} login: {}", self.system, self.name, self.typed.lock().unwrap());
        let cells = text.lines().flat_map(|l| {
            let l: Vec<char> = l.chars().collect();
            let width = l.len().div_ceil(COLUMNS).max(1) * COLUMNS;
            l.into_iter().chain(std::iter::repeat(' ')).take(width).collect::<Vec<_>>()
        });
        cells.chain(std::iter::repeat(' ')).take(LINES * COLUMNS).flat_map(|c| (c as u32).to_le_bytes()).collect()
    }

    fn answer(&mut self, m: &Value) -> Option<Value> {
        Some(match m["execute"].as_str()? {
            "guest-sync-delimited" => m["arguments"]["id"].clone(),
            "guest-shutdown" => {
                Sim::go_down(self.notify.clone());
                return None;
            }
            "guest-get-osinfo" => json!({"pretty-name": self.system}),
            "guest-get-host-name" => json!({"host-name": self.name}),
            "guest-network-get-interfaces" => {
                json!([{"name": "eth0", "ip-addresses": [{"ip-address": "192.0.2.10", "ip-address-type": "ipv4"}]}])
            }
            "guest-fsfreeze-freeze" | "guest-fsfreeze-thaw" => json!(1),
            "guest-file-open" => {
                json!(FILES.iter().position(|f| m["arguments"]["path"] == *f).unwrap_or(1000))
            }
            "guest-file-read" => {
                let b = match m["arguments"]["handle"].as_u64() {
                    Some(0) => vec![LINES as u8, COLUMNS as u8, 0, 0],
                    _ => self.screen(),
                };
                json!({"count": b.len(), "buf-b64": base64(&b), "eof": true})
            }
            "guest-file-write" => {
                let b = m["arguments"]["buf-b64"].as_str()?;
                json!({"count": b.len() / 4 * 3 - b.bytes().rev().take_while(|c| *c == b'=').count()})
            }
            _ => json!({}),
        })
    }
}

impl Write for FakeAgent {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.silent {
            return Ok(b.len());
        }
        self.input.extend(b.iter().filter(|c| **c != 0xff));
        while let Some(n) = self.input.iter().position(|c| *c == b'\n') {
            let line: Vec<u8> = self.input.drain(..=n).collect();
            if let Ok(m) = serde_json::from_slice::<Value>(&line)
                && let Some(r) = self.answer(&m)
            {
                self.output.extend(json!({"return": r}).to_string().bytes());
                self.output.push_back(b'\n');
            }
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for FakeAgent {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.silent {
            std::thread::sleep(self.patience.limit());
        }
        let r = if self.output.is_empty() { Err(io::ErrorKind::TimedOut.into()) } else { self.output.read(b) };
        self.patience.note(r)
    }
}

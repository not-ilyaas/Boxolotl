//! Serves the interface to a normal browser, for working on it.
//!
//! `cargo build -p boxolotl-vm && cargo run -p boxolotl-core --example dev_server`
//!
//! Its machines are simulated and live in `target/dev-home`, unless
//! `BOXOLOTL_HOME`, `BOXOLOTL_WORKER` or `BOXOLOTL_PREVIEW` say otherwise.
//!
//! It can do everything the app can, so it only answers this computer.

use boxolotl_core::Error;
use boxolotl_core::manager::Manager;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("in a workspace");
    let target = root.join("target");
    let worker = target.join("debug").join(if cfg!(windows) { "boxolotl-vm.exe" } else { "boxolotl-vm" });
    for (k, v) in [("BOXOLOTL_HOME", target.join("dev-home")), ("BOXOLOTL_WORKER", worker), ("BOXOLOTL_PREVIEW", "1".into())] {
        if std::env::var_os(k).is_none() {
            // SAFETY: nothing else runs yet.
            unsafe { std::env::set_var(k, v) };
        }
    }
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(4177);
    let m = Manager::standard().expect("manager");
    let l = TcpListener::bind(("127.0.0.1", port)).expect("port is free");
    println!("http://localhost:{port}");
    for s in l.incoming().flatten() {
        let m = m.clone();
        std::thread::spawn(move || drop(answer(s, &m, port)));
    }
}

fn answer(mut s: TcpStream, m: &Manager, port: u16) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace().map(str::to_owned);
    let (method, path) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let (mut length, mut host, mut origin) = (0usize, String::new(), None);
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        let Some((k, v)) = h.trim().split_once(':') else { break };
        match k.to_lowercase().as_str() {
            "content-length" => length = v.trim().parse().unwrap_or(0),
            "host" => host = v.trim().into(),
            "origin" => origin = Some(v.trim().to_owned()),
            _ => {}
        }
    }
    // Other web pages must not reach this through the browser.
    let ours = [format!("localhost:{port}"), format!("127.0.0.1:{port}")];
    let allowed = ours.contains(&host) && origin.is_none_or(|o| ours.iter().any(|h| o == format!("http://{h}")));
    let (status, kind, body) = if !allowed {
        (403, "text/plain", b"Not from here.".to_vec())
    } else if method == "POST" && path == "/rpc" {
        let mut b = vec![0; length.min(4 << 20)];
        r.read_exact(&mut b)?;
        let q: Value = serde_json::from_slice(&b).unwrap_or_default();
        let a = match q["method"].as_str() {
            Some(name) => m.call_on(q["host"].as_str(), name, q["params"].clone()),
            None => Err(Error::invalid("No method.")),
        };
        let v = a.map_or_else(|e| json!({"error": e}), |v| json!({"ok": v}));
        (200, "application/json", v.to_string().into_bytes())
    } else {
        let p = path.split('?').next().unwrap_or("").trim_start_matches('/');
        let p = Path::new(if p.is_empty() { "index.html" } else { p });
        let inside = p.components().all(|c| matches!(c, Component::Normal(_)));
        match std::fs::read(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/ui")).join(p)) {
            Ok(b) if inside => {
                let kind = match p.extension().and_then(|e| e.to_str()) {
                    Some("html") => "text/html; charset=utf-8",
                    Some("js") => "text/javascript; charset=utf-8",
                    Some("css") => "text/css; charset=utf-8",
                    Some("svg") => "image/svg+xml",
                    _ => "application/octet-stream",
                };
                (200, kind, b)
            }
            _ => (404, "text/plain", b"Not found.".to_vec()),
        }
    };
    write!(
        s,
        "HTTP/1.1 {status} -\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(&body)
}

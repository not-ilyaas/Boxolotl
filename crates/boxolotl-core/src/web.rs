//! Downloads, made by the curl that comes with macOS.

use crate::disk::Progress;
use crate::{Error, Result};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const CURL: &str = if cfg!(windows) { "curl.exe" } else { "/usr/bin/curl" };
/// The server cannot send a file from the middle.
const NO_RESUME: i32 = 33;

/// "https://example.org/a" is on example.org.
fn host(url: &str) -> &str {
    url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or(url)
}

/// What curl's exit code means for the person in front of the Mac.
fn failure(url: &str, code: Option<i32>) -> Error {
    let h = host(url);
    let why = match code {
        Some(5 | 6) => format!("{h} was not found. Is this Mac connected to the internet?"),
        Some(7 | 28) => format!("{h} does not answer. Check the internet connection and try again."),
        Some(18 | 52 | 55 | 56 | 92) => format!("The connection to {h} was lost. Try again to continue the download."),
        Some(22) => format!("{h} does not have the file any more, or refuses to send it."),
        Some(23) => "The download could not be written. Is the disk full?".into(),
        Some(35 | 51 | 58 | 59 | 60) => format!("There is no secure connection to {h}. Something in the network may be in between."),
        Some(c) => format!("The download from {h} failed (curl error {c})."),
        None => format!("The download from {h} was stopped."),
    };
    Error::new("download", why)
}

fn curl(more: &[&str]) -> Command {
    let mut c = Command::new(CURL);
    // -q: whatever the user set up for their own curl is not for us.
    c.args(["-q", "-sfL", "--connect-timeout", "20"]).args(more).stdin(Stdio::null()).stderr(Stdio::null());
    c
}

/// A short text, such as a list of files.
pub fn text(url: &str) -> Result<String> {
    // Nothing checks a list later, so every step to it has to be secure.
    let safe: &[&str] = if url.starts_with("https:") { &["--proto-redir", "=https"] } else { &[] };
    let out = curl(&["--max-time", "60", "--retry", "2", "--max-filesize", "20000000"])
        .args(safe)
        .args(["--", url])
        .output()
        .map_err(|e| Error::io("Could not start curl", e))?;
    if !out.status.success() {
        return Err(failure(url, out.status.code()));
    }
    String::from_utf8(out.stdout).map_err(|_| Error::new("download", format!("{} sent something unexpected.", host(url))))
}

/// How large a file is, if the server says so.
pub(crate) fn size(url: &str) -> Option<u64> {
    let out = curl(&["-I", "--max-time", "60", "--", url]).output().ok()?;
    // Every stop on the way has its own headers. The last one is the file.
    let all = String::from_utf8_lossy(&out.stdout).into_owned();
    all.lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .filter_map(|(_, v)| v.trim().parse().ok())
        .next_back()
        .filter(|n| *n > 0)
}

/// Puts the file at `part` first, and continues there if that was interrupted.
/// `to` only exists once it is complete.
pub fn download(url: &str, part: &Path, to: &Path, p: &mut Progress) -> Result<()> {
    let have = || std::fs::metadata(part).map_or(0, |m| m.len());
    p.step(0, 1)?;
    let total = size(url);
    if total.is_some_and(|t| have() > t) {
        std::fs::remove_file(part)?;
    }
    let mut again = true;
    while total.is_none_or(|t| have() < t) {
        let mut c = curl(&["--retry", "5", "-C", "-", "-o"])
            .arg(part)
            .args(["--", url])
            .spawn()
            .map_err(|e| Error::io("Could not start curl", e))?;
        let status = loop {
            if let Some(s) = c.try_wait()? {
                break s;
            }
            if let Err(e) = p.step(total.map_or(0, |_| have()), total.unwrap_or(1)) {
                let _ = c.kill();
                let _ = c.wait();
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        if status.success() {
            break;
        }
        if status.code() == Some(NO_RESUME) && std::mem::take(&mut again) {
            std::fs::remove_file(part)?;
            continue;
        }
        return Err(failure(url, status.code()));
    }
    if total.is_some_and(|t| have() != t) {
        return Err(Error::new("download", format!("The file from {} is not complete. Try again.", host(url))));
    }
    std::fs::rename(part, to)?;
    p.step(1, 1)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// A small server. Returns its address, and a list of what was asked.
    fn server(content: Vec<u8>, ranges: bool, slow: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = log.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, content, seen) = (s.unwrap(), content.clone(), seen.clone());
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(|l| l.ok()).take_while(|l| !l.is_empty());
                    let first = lines.next().unwrap_or_default();
                    let from = lines.filter_map(|l| l.strip_prefix("Range: bytes=")?.trim_end_matches('-').parse::<usize>().ok()).last();
                    seen.lock().unwrap().push(format!("{} {}", first.split(" HTTP").next().unwrap(), from.unwrap_or(0)));
                    let from = from.filter(|_| ranges);
                    let _ = if first.contains("/gone") {
                        write!(s, "HTTP/1.1 404 No\r\nContent-Length: 4\r\nConnection: close\r\n\r\ngone")
                    } else if first.contains("/moved") {
                        write!(s, "HTTP/1.1 302 Go\r\nContent-Length: 0\r\nLocation: /file\r\nConnection: close\r\n\r\n")
                    } else {
                        let rest = &content[from.unwrap_or(0)..];
                        let (code, range) = match from {
                            Some(f) => (206, format!("Content-Range: bytes {f}-{}/{}\r\n", content.len() - 1, content.len())),
                            None => (200, String::new()),
                        };
                        let r = write!(s, "HTTP/1.1 {code} OK\r\n{range}Content-Length: {}\r\nConnection: close\r\n\r\n", rest.len());
                        if !first.starts_with("HEAD") {
                            for part in rest.chunks(1000) {
                                if s.write_all(part).is_err() {
                                    break;
                                }
                                if slow {
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                            }
                        }
                        r
                    };
                });
            }
        });
        (url, log)
    }

    fn folder() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bw-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn get(url: &str, dir: &Path) -> Result<Vec<u8>> {
        let mut quiet = Progress { cancel: &AtomicBool::new(false), report: &mut |_, _| {} };
        download(url, &dir.join("a.part"), &dir.join("a"), &mut quiet)?;
        Ok(std::fs::read(dir.join("a")).unwrap())
    }

    #[test]
    fn a_download_continues_where_it_stopped() {
        let content: Vec<u8> = (0..50_000u32).map(|n| (n * 7 / 5) as u8).collect();
        for ranges in [true, false] {
            let (url, log) = server(content.clone(), ranges, false);
            let d = folder();
            assert!(get(&format!("{url}/moved"), &d).unwrap() == content);
            assert!(!d.join("a.part").exists());
            // The start is here already.
            std::fs::write(d.join("a.part"), &content[..20_000]).unwrap();
            log.lock().unwrap().clear();
            assert!(get(&format!("{url}/file"), &d).unwrap() == content, "ranges: {ranges}");
            let asked = log.lock().unwrap().clone();
            assert_eq!(asked[..2], ["HEAD /file 0", "GET /file 20000"], "{asked:?}");
            assert_eq!(asked.len(), if ranges { 2 } else { 3 }, "{asked:?}");
            // Everything is here, or too much is.
            for (have, requests) in [(content.clone(), 1), ([&content[..], b"more"].concat(), 2)] {
                std::fs::write(d.join("a.part"), have).unwrap();
                log.lock().unwrap().clear();
                assert!(get(&format!("{url}/file"), &d).unwrap() == content);
                assert_eq!(log.lock().unwrap().len(), requests);
            }
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn a_download_can_be_stopped_and_explains_what_went_wrong() {
        let (url, _) = server(vec![1; 200_000], true, true);
        let d = folder();
        let stop = AtomicBool::new(false);
        let mut reports = Vec::new();
        let mut report = |done, total| {
            reports.push((done, total));
            stop.store(done > 0, Ordering::Relaxed);
        };
        let e = download(&format!("{url}/file"), &d.join("a.part"), &d.join("a"), &mut Progress { cancel: &stop, report: &mut report });
        assert_eq!(e.unwrap_err().code, "cancelled");
        let last = *reports.last().unwrap();
        assert!(last.0 > 0 && last.0 < 200_000 && last.1 == 200_000, "{last:?}");
        assert!(d.join("a.part").is_file() && !d.join("a").exists(), "what is here is kept for the next time");

        assert!(get(&format!("{url}/gone"), &d).unwrap_err().message.contains("does not have the file"));
        assert!(text(&format!("{url}/gone")).unwrap_err().message.contains("does not have the file"));
        // Nobody listens there.
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let e = text(&format!("http://{free}/a")).unwrap_err();
        assert!(e.message.contains(&format!("{free} does not answer")), "{}", e.message);
        std::fs::remove_dir_all(d).unwrap();

        let (url, _) = server(b"a list".to_vec(), true, false);
        assert_eq!(text(&format!("{url}/moved")).unwrap(), "a list");
    }
}

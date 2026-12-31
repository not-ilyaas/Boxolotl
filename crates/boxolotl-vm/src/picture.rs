//! Small pictures of machines' screens for the list.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use boxolotl_core::{Error, Result};
use std::path::Path;

pub struct Picture {
    pub mime: &'static str,
    pub data: Vec<u8>,
}

pub fn none() -> Error {
    Error::new("no_picture", "There is no picture of the machine's screen right now.")
}

/// Turns a full screenshot into a thumbnail, and removes the screenshot.
pub fn thumbnail(file: &Path) -> Result<Picture> {
    let ok = std::process::Command::new("/usr/bin/sips")
        .args(["-Z", "640"])
        .arg(file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let data = if ok { std::fs::read(file).ok() } else { None };
    let _ = std::fs::remove_file(file);
    Ok(Picture { mime: "image/png", data: data.ok_or_else(none)? })
}

//! Other Macs, reached over SSH.
//!
//! The other Mac needs Boxolotl and an SSH key for this user. Requests go to
//! `boxolotl rpc` there, so no extra network service has to listen.

use crate::store::{Paths, read_json, write_json};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteHost {
    pub name: String,
    /// `user@host`, a host name, or an alias from `~/.ssh/config`.
    pub address: String,
}

fn check_address(a: &str) -> Result<()> {
    let ok = !a.is_empty()
        && a.len() <= 255
        && !a.starts_with('-')
        && a.chars().all(|c| c.is_ascii_alphanumeric() || "@.-_:[]%".contains(c));
    if ok { Ok(()) } else { Err(Error::invalid("Enter an address like user@studio.local.")) }
}

pub fn list(paths: &Paths) -> Result<Vec<RemoteHost>> {
    Ok(read_json(&paths.hosts_file())?.unwrap_or_default())
}

pub fn add(paths: &Paths, h: RemoteHost) -> Result<()> {
    check_address(&h.address)?;
    crate::model::check_name(&h.name)?;
    let _l = paths.lock()?;
    let mut all = list(paths)?;
    all.retain(|x| x.address != h.address);
    all.push(h);
    write_json(&paths.hosts_file(), &all)
}

pub fn remove(paths: &Paths, address: &str) -> Result<()> {
    let _l = paths.lock()?;
    let mut all = list(paths)?;
    all.retain(|x| x.address != address);
    write_json(&paths.hosts_file(), &all)
}

/// `boxolotl <what>` on another Mac, still to be started.
pub(crate) fn command(paths: &Paths, address: &str, what: &str) -> Result<Command> {
    check_address(address)?;
    let mut c = Command::new("ssh");
    c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"]);
    if cfg!(unix) {
        // Reuse one connection, so only the first request pays for the handshake.
        c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=120"]);
        c.arg("-o").arg(format!("ControlPath={}/ssh-%C", paths.run_dir().display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let places = "/usr/local/bin:/opt/homebrew/bin:/Applications/Boxolotl.app/Contents/MacOS";
    c.args(["--", address]).arg(format!("PATH=\"$PATH:{places}\" boxolotl {what}"));
    Ok(c)
}

/// Runs one manager request on another Mac.
pub fn call(paths: &Paths, address: &str, method: &str, params: Value) -> Result<Value> {
    let mut child = command(paths, address, "rpc")?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io("Could not start ssh", e))?;
    let line = serde_json::to_vec(&json!({"method": method, "params": params}))?;
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(&line);
    }
    let out = child.wait_with_output()?;
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Reply {
        Ok(Value),
        Error(Error),
    }
    match serde_json::from_slice(&out.stdout) {
        Ok(Reply::Ok(v)) => Ok(v),
        Ok(Reply::Error(e)) => Err(e),
        Err(_) => {
            let why = String::from_utf8_lossy(&out.stderr);
            let why = why.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no answer");
            Err(Error::new("unreachable", format!("Could not reach {address}: {why}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_cannot_smuggle_options_or_commands() {
        for a in ["", "-oProxyCommand=x", "a b", "a;b", "a$(b)", "a\nb"] {
            assert!(check_address(a).is_err(), "{a}");
        }
        for a in ["studio", "me@studio.local", "me@[fe80::1%en0]"] {
            assert!(check_address(a).is_ok(), "{a}");
        }
    }
}

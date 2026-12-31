//! A small append-only event log, the counterpart of Hyper-V's event channel.

use crate::{Result, now_ms};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

const KEEP_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub at_ms: u64,
    pub level: Level,
    pub vm: Option<Uuid>,
    pub vm_name: Option<String>,
    pub message: String,
}

pub fn append(log: &Path, level: Level, vm: Option<(Uuid, &str)>, message: impl Into<String>) {
    let e = Event {
        at_ms: now_ms(),
        level,
        vm: vm.map(|v| v.0),
        vm_name: vm.map(|v| v.1.to_owned()),
        message: message.into(),
    };
    // The log must never be the reason an operation fails.
    let _ = write(log, &e);
}

fn write(log: &Path, e: &Event) -> Result<()> {
    if std::fs::metadata(log).is_ok_and(|m| m.len() > KEEP_BYTES) {
        let _ = std::fs::rename(log, log.with_extension("old.jsonl"));
    }
    let mut line = serde_json::to_vec(e)?;
    line.push(b'\n');
    OpenOptions::new().create(true).append(true).open(log)?.write_all(&line)?;
    Ok(())
}

/// The newest events first.
pub fn recent(log: &Path, limit: usize) -> Vec<Event> {
    let mut all = Vec::new();
    for p in [log.with_extension("old.jsonl"), log.to_path_buf()] {
        if let Ok(s) = std::fs::read_to_string(p) {
            all.extend(s.lines().filter_map(|l| serde_json::from_str::<Event>(l).ok()));
        }
    }
    all.reverse();
    all.truncate(limit);
    all
}

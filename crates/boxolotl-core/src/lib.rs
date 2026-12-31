//! Platform-neutral core of Boxolotl.
//!
//! Everything that does not need Apple's frameworks lives here, so it can be
//! built and tested on any OS: the VM model, disk formats, checkpoints, the
//! virtual switch, the worker protocol and the manager API used by both the
//! desktop app and the command-line tool.

pub mod about;
pub mod agent;
pub mod checkpoint;
pub mod disk;
pub mod dock;
pub mod drives;
pub mod error;
pub mod events;
#[cfg(unix)]
pub mod fds;
pub mod host;
pub mod hyperv;
pub mod ipc;
pub mod jobs;
pub mod manager;
pub mod memory;
pub mod model;
pub mod net;
pub mod qemu;
pub mod ready;
pub mod remote;
pub mod store;
pub mod transfer;
pub mod typing;
pub mod update;
pub mod web;
pub mod windows;

pub use error::{Error, Result};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

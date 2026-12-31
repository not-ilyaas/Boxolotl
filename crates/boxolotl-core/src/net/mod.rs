//! Boxolotl's own virtual switch.
//!
//! [`fabric`] decides where each Ethernet frame goes and enforces the adapter
//! rules. [`daemon`] moves the frames between VM processes.
//!
//! Machines on a NAT switch are not on it. For them, [`relay`] opens ports of
//! this Mac, and [`address`] finds out where they are.

pub mod address;
#[cfg(unix)]
pub mod daemon;
pub mod fabric;
pub mod relay;

//! Dynamic memory: how much a VM should hold, given how short the Mac is.
//!
//! macOS already hands memory to a VM only when the guest touches it. The
//! balloon is what gets it *back*, so the policy only acts under pressure.

use crate::model::Memory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

/// The next balloon target in MiB. Called every few seconds.
pub fn next_target(m: &Memory, current_mib: u64, pressure: Pressure) -> u64 {
    let top = m.ceiling_mib();
    if !m.dynamic {
        return top;
    }
    let low = m.minimum_mib.min(top);
    let range = top - low;
    match pressure {
        // Grow back gently so a short dip does not start a tug of war.
        Pressure::Normal => (current_mib + (range / 16).max(64)).clamp(low, top),
        // Light VMs give up as much as a quarter of their range per step,
        // heavy ones hardly anything.
        Pressure::Warning => {
            let share = range * (100 - u64::from(m.weight.min(100))) / 400;
            current_mib.saturating_sub(share).clamp(low, top)
        }
        Pressure::Critical => low,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(weight: u8) -> Memory {
        Memory { startup_mib: 4096, dynamic: true, minimum_mib: 1024, maximum_mib: 9216, weight }
    }

    #[test]
    fn static_memory_never_moves() {
        let m = Memory { dynamic: false, ..mem(50) };
        for p in [Pressure::Normal, Pressure::Warning, Pressure::Critical] {
            assert_eq!(next_target(&m, 1, p), 4096);
        }
    }

    #[test]
    fn stays_in_range_and_recovers() {
        let m = mem(0);
        let mut t = 9216;
        for _ in 0..100 {
            t = next_target(&m, t, Pressure::Warning);
            assert!((1024..=9216).contains(&t));
        }
        assert_eq!(t, 1024);
        for _ in 0..100 {
            t = next_target(&m, t, Pressure::Normal);
        }
        assert_eq!(t, 9216);
        assert_eq!(next_target(&m, t, Pressure::Critical), 1024);
    }

    #[test]
    fn weight_protects() {
        let light = next_target(&mem(10), 9216, Pressure::Warning);
        let heavy = next_target(&mem(90), 9216, Pressure::Warning);
        assert!(light < heavy);
        assert_eq!(next_target(&mem(100), 9216, Pressure::Warning), 9216);
    }
}

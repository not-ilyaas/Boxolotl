//! Keeps this computer from falling asleep while a machine works.
//!
//! Like a download that must not be cut off: macOS sleeps when nobody uses the
//! keyboard for a while, and a machine that installs something for an hour does
//! not count as someone. The screen still turns off, and closing the lid still
//! means sleep. macOS forgets the request when this process ends in any way.

use boxolotl_core::model::VmState;

/// A paused machine has nothing to do, and waits as well asleep.
pub fn needed(state: VmState, wanted: bool) -> bool {
    wanted && state.is_live() && state != VmState::Paused
}

#[cfg(target_os = "macos")]
mod request {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString};

    /// Lasts until it is dropped. `pmset -g assertions` shows it with its reason.
    pub struct Request(Retained<ProtocolObject<dyn NSObjectProtocol>>);
    impl Request {
        pub fn new(reason: &str) -> Self {
            autoreleasepool(|_| {
                Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::IdleSystemSleepDisabled,
                    &NSString::from_str(reason),
                ))
            })
        }
    }
    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: the object is the one that beginActivity returned, and it
            // is ended only once.
            autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
        }
    }
}

/// The preview on other systems only keeps count.
#[cfg(not(target_os = "macos"))]
mod request {
    pub struct Request;
    impl Request {
        pub fn new(_reason: &str) -> Self {
            Self
        }
    }
}

pub use request::Request;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_machine_that_works_needs_it() {
        use VmState::*;
        for s in [Installing, Starting, Running, Pausing, Resuming, Saving, Stopping] {
            assert!(needed(s, true) && !needed(s, false), "{s:?}");
        }
        for s in [Off, Saved, Paused] {
            assert!(!needed(s, true), "{s:?}");
        }
    }
}

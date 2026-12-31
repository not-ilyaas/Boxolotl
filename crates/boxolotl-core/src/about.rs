//! What this copy of Boxolotl is. `scripts/stamp.sh` tells the compiler what
//! only the build knows; a build without it says that it is one for developers.

use serde::Serialize;

pub const AUTHOR: &str = "not-ilyaas";
pub const SOURCE: &str = "github.com/not-ilyaas/Boxolotl";

#[derive(Debug, Clone, Serialize)]
pub struct About {
    pub version: &'static str,
    /// The number of a test version.
    pub test: Option<u32>,
    pub built_ms: Option<u64>,
    /// The commit of the source, with a `+` when it was changed afterwards.
    pub commit: Option<&'static str>,
    pub compiler: Option<&'static str>,
    pub arch: &'static str,
    pub author: &'static str,
    pub source: &'static str,
    /// The system it runs on now.
    pub system: String,
}

fn known(s: Option<&'static str>) -> Option<&'static str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

pub fn about() -> About {
    About {
        version: env!("CARGO_PKG_VERSION"),
        test: known(option_env!("BOXOLOTL_TEST")).and_then(|s| s.parse().ok()),
        built_ms: known(option_env!("BOXOLOTL_BUILT")).and_then(|s| s.parse::<u64>().ok()).map(|s| s * 1000),
        commit: known(option_env!("BOXOLOTL_COMMIT")),
        compiler: known(option_env!("BOXOLOTL_COMPILER")),
        arch: std::env::consts::ARCH,
        author: AUTHOR,
        source: SOURCE,
        system: sysinfo::System::long_os_version().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_known() {
        let a = about();
        assert_eq!(a.author, "not-ilyaas");
        assert!(a.version.split('.').count() == 3 && !a.system.is_empty());
        assert_eq!(known(Some(" ")), None);
        assert_eq!(known(Some("7b3e373+")), Some("7b3e373+"));
    }
}

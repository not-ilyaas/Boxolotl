//! The disc for the virtual Mac.

use boxolotl_clipboard::{HELPER, SCRIPTS};
use boxolotl_core::disk::iso;

#[test]
fn the_disc_has_the_helper_and_scripts_that_a_mac_can_run() {
    let helper = vec![7u8; 700_000];
    let mut files: Vec<(&str, &[u8])> = SCRIPTS.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    files.push((HELPER, &helper));
    let disc = iso::with_files("Boxolotl", &files);
    // Apple's engine wants whole sectors.
    assert_eq!(disc.len() % 512, 0);
    for (name, content) in &files {
        // The plain directory knows at most 30 characters.
        assert!(name.len() <= 30, "{name}");
        let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert!(disc.windows(wide.len()).any(|w| w == wide), "{name} is missing");
        assert!(disc.windows(content.len()).step_by(2048).any(|w| w == *content), "{name} is damaged");
    }
    for (name, s) in SCRIPTS {
        // A line that ends the way Windows does it breaks the first line of a script.
        assert!(s.starts_with("#!/bin/bash\n") && !s.contains('\r'), "{name}");
        // The Finder only opens these in Terminal.
        assert!(name.ends_with(".command"));
    }
    // The script copies the helper by its name.
    assert!(SCRIPTS[0].1.contains(&format!("\"$from/{HELPER}\"")));
}

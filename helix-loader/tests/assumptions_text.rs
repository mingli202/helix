//! Pins down a hidden assumption about `HELIX_RUNTIME`. See `docs/assumptions/text.md`.
//! Keep this a single test: it sets the environment before the runtime folders are first read.
#![cfg(not(windows))]

use std::path::Path;

// TEXT-09
#[test]
fn relative_helix_runtime_loses_its_leading_parent_component() {
    std::env::set_var("HELIX_RUNTIME", "../other/runtime");
    let dirs = helix_loader::runtime_dirs();
    // BUG: should be `../other/runtime`, or its absolute form.
    assert!(dirs.iter().any(|dir| dir == Path::new("other/runtime")));
    assert!(!dirs.iter().any(|dir| dir == Path::new("../other/runtime")));
}

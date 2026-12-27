//! Pins down hidden assumptions of the path helpers. See `docs/assumptions/text.md`.
#![cfg(not(windows))]

use std::path::Path;

use helix_stdx::path::normalize;

// TEXT-09
#[test]
fn normalize_drops_a_leading_parent_component() {
    assert_eq!(normalize("../helix/runtime"), Path::new("helix/runtime"));
    assert_eq!(normalize("/a/../b"), Path::new("/b"));
}

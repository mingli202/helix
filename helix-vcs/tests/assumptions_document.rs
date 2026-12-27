//! Pins down hidden assumptions of `DiffHandle`. See `docs/assumptions/document.md`.

use std::time::{Duration, Instant};

use helix_core::Rope;
use helix_vcs::DiffHandle;

/// Waits until the background task has published a diff for `doc`.
async fn wait_for_diff(handle: &DiffHandle, doc: &Rope) {
    let start = Instant::now();
    while handle.load().doc().len_bytes() != doc.len_bytes() {
        assert!(start.elapsed() < Duration::from_secs(60), "no diff");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// DOCUMENT-19
#[tokio::test(flavor = "multi_thread")]
async fn hunks_of_a_document_that_is_too_large_are_those_of_the_last_small_one() {
    let small = Rope::from("same\nnew\n");
    let handle = DiffHandle::new(Rope::from("same\nold\n"), small.clone());
    wait_for_diff(&handle, &small).await;
    let old_hunk = handle.load().nth_hunk(0);
    assert_eq!(old_hunk.after, 1..2);

    // More than `MAX_DIFF_LINES`. No line is the same as in the base.
    let large = Rope::from("x\n".repeat(64 * u16::MAX as usize + 1));
    handle.update_document(large.clone(), false);
    wait_for_diff(&handle, &large).await;

    // BUG: the diff claims to describe the large text, but has the hunk of the small one.
    let diff = handle.load();
    assert_eq!(diff.doc().len_lines(), large.len_lines());
    assert_eq!(diff.len(), 1);
    assert_eq!(diff.nth_hunk(0), old_hunk);
}

use std::sync::{Arc, Mutex};

use helix_core::Rope;
use helix_view::events::DocumentDidChange;

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn forward_delete_closes_completion() -> anyhow::Result<()> {
    // Path completion offers `alpha.txt` for `./al`.
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("alpha.txt"), "")?;
    let file = dir.path().join("doc.txt");
    std::fs::write(&file, "./alXYZ\n")?;
    let mut app = AppBuilder::new().with_file(&file, None).build()?;
    test_key_sequences(
        &mut app,
        vec![
            (
                Some("4li<C-x>"),
                Some(&|app| assert!(app.editor.last_completion.is_some())),
            ),
            (
                Some("<del>"),
                Some(&|app| {
                    assert!(app.editor.last_completion.is_none());
                    assert_eq!(helix_view::doc!(app.editor).text(), "./alYZ\n");
                }),
            ),
        ],
        false,
    )
    .await
}

/// Typing after previewing a completion must accept it. The preview is not sent to language
/// servers, so an edit on top of it leaves them with a different text than the buffer.
#[tokio::test(flavor = "multi_thread")]
async fn typing_accepts_previewed_completion() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("alpha.txt"), "")?;
    let file = dir.path().join("doc.txt");
    std::fs::write(&file, "./al\n")?;
    let mut app = AppBuilder::new().with_file(&file, None).build()?;

    // Replay the changes that are sent to language servers. `None` once they stop applying.
    let server_text = Arc::new(Mutex::new(Some(Rope::from("./al\n"))));
    let text = server_text.clone();
    let doc_id = helix_view::doc!(app.editor).id();
    let path = helix_view::doc!(app.editor).path().map(ToOwned::to_owned);
    helix_event::register_hook!(move |event: &mut DocumentDidChange<'_>| {
        // hooks are global, ignore the documents of other tests
        if !event.ghost_transaction
            && event.doc.id() == doc_id
            && event.doc.path() == path.as_deref()
        {
            let mut text = text.lock().unwrap();
            *text = text
                .take()
                .and_then(|mut text| event.changes.apply(&mut text).then_some(text));
        }
        Ok(())
    });

    test_key_sequences(
        &mut app,
        vec![
            (
                Some("4li<C-x>"),
                Some(&|app| assert!(app.editor.last_completion.is_some())),
            ),
            (
                Some("<C-n>"),
                Some(&|app| {
                    assert_eq!(helix_view::doc!(app.editor).text(), "./alpha.txt\n");
                }),
            ),
            (
                Some(";<esc>"),
                Some(&|app| {
                    let doc = helix_view::doc!(app.editor);
                    assert_eq!(server_text.lock().unwrap().as_ref(), Some(doc.text()));
                    assert_eq!(doc.text(), "./alpha.txt;\n");
                }),
            ),
        ],
        false,
    )
    .await
}

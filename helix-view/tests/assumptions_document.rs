//! Pins down hidden assumptions of `Document` and the clipboard. See `docs/assumptions/document.md`.

use std::{
    io::Read,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use arc_swap::ArcSwap;
use helix_core::{encoding, history::UndoKind, syntax, Rope, Transaction};
use helix_event::{register_event, register_hook};
use helix_view::{
    clipboard::{ClipboardProvider, ClipboardType},
    document::{from_reader, read_to_string, to_writer},
    editor::{Config, GutterConfig},
    events::{DocumentDidChange, SelectionDidChange},
    view::Jump,
    Document, View,
};

fn document(text: &str) -> (Document, View) {
    let mut doc = Document::from(
        Rope::from(text),
        None,
        Arc::new(ArcSwap::new(Arc::new(Config::default()))),
        Arc::new(ArcSwap::from_pointee(syntax::Loader::default())),
    );
    let view = View::new(doc.id(), GutterConfig::default());
    doc.ensure_view_init(view.id);
    (doc, view)
}

fn insert(doc: &mut Document, view: &View, text: &str) {
    let edit = Transaction::change(doc.text(), [(0, 0, Some(text.into()))].into_iter());
    assert!(doc.apply(&edit, view.id));
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

// DOCUMENT-09
#[tokio::test]
async fn second_of_two_queued_saves_blames_an_external_process() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "\n").unwrap();
    // No matter how coarse the timestamps are, the first save has to change this one.
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();

    let (mut doc, mut view) = document("\n");
    doc.set_path(Some(&path));
    insert(&mut doc, &view, "one");
    doc.append_changes_to_history(&mut view);
    let first = doc.save::<PathBuf>(None, false).unwrap();
    insert(&mut doc, &view, "two");
    doc.append_changes_to_history(&mut view);
    let second = doc.save::<PathBuf>(None, false).unwrap();

    first.await.unwrap();
    // BUG: nobody else touched the file.
    let error = second.await.err().unwrap().to_string();
    assert!(error.contains("modified by an external process"), "{error}");
    assert_eq!(read(&path), "one\n");
}

// DOCUMENT-18
#[test]
fn history_is_empty_in_hooks_of_undo_but_not_of_earlier() {
    register_event::<DocumentDidChange>();
    register_event::<SelectionDidChange>();

    /// Revision and modified state as seen by the hook.
    static SEEN: Mutex<Vec<(usize, bool)>> = Mutex::new(Vec::new());
    static JUMP: Mutex<Option<Jump>> = Mutex::new(None);
    static JUMP_PANICKED: Mutex<Vec<bool>> = Mutex::new(Vec::new());
    register_hook!(move |event: &mut DocumentDidChange<'_>| {
        // Hooks see the documents of all tests in this process.
        if event.doc.path().is_some_and(|p| p.ends_with("undo-hook")) {
            let state = (event.doc.get_current_revision(), event.doc.is_modified());
            SEEN.lock().unwrap().push(state);
            if let Some(jump) = &*JUMP.lock().unwrap() {
                let result = catch_unwind(AssertUnwindSafe(|| jump.selection(event.doc)));
                JUMP_PANICKED.lock().unwrap().push(result.is_err());
            }
        }
        Ok(())
    });
    let seen = || std::mem::take(&mut *SEEN.lock().unwrap());

    let (mut doc, mut view) = document("\n");
    doc.set_path(Some(Path::new("/nonexistent/undo-hook")));
    insert(&mut doc, &view, "a");
    // The first change after a save does not look like a modification yet.
    assert_eq!(seen(), [(0, false)]);
    assert!(doc.is_modified());
    for text in ["b", "c"] {
        doc.append_changes_to_history(&mut view);
        insert(&mut doc, &view, text);
    }
    doc.append_changes_to_history(&mut view);
    assert_eq!(doc.get_current_revision(), 3);
    seen();

    // Not 2 (after) or 3 (before), and an undo to revision 2 looks unmodified.
    doc.undo(&mut view);
    assert_eq!(seen(), [(0, false)]);
    assert_eq!(doc.get_current_revision(), 2);
    assert!(doc.is_modified());

    // The same step with `earlier` shows the real revision.
    doc.earlier(&mut view, UndoKind::Steps(1));
    assert_eq!(seen(), [(1, true)]);

    // Mapping a stored jump needs the history.
    doc.later(&mut view, UndoKind::Steps(1));
    let jump = Jump::new(&doc, doc.selection(view.id).clone());
    *JUMP.lock().unwrap() = Some(jump);
    doc.undo(&mut view);
    assert_eq!(*JUMP_PANICKED.lock().unwrap(), [true]);
}

// DOCUMENT-17
#[test]
fn read_to_string_guesses_the_encoding_from_the_first_chunk() {
    let mut bytes = b"a\n".repeat(8192);
    bytes.extend(b"caf\xe9\n");

    let (rope, encoding, _, lossy) = from_reader(&mut bytes.as_slice(), None).unwrap();
    assert_eq!(encoding, encoding::WINDOWS_1252);
    assert!(rope.to_string().ends_with("caf\u{e9}\n"));
    assert!(!lossy);

    // BUG: the same bytes, but damaged and without a hint that they are.
    let (text, encoding, _) = read_to_string(&mut bytes.as_slice(), None).unwrap();
    assert_eq!(encoding, encoding::UTF_8);
    assert!(text.ends_with("caf\u{fffd}\n"));

    // The first chunk ends where the first `read` returns, which for a pipe can be anywhere.
    let mut slow_pipe = (&b"a\n"[..]).chain(&b"caf\xe9\n"[..]);
    let (text, encoding, _) = read_to_string(&mut slow_pipe, None).unwrap();
    assert_eq!(
        (text.as_str(), encoding),
        ("a\ncaf\u{fffd}\n", encoding::UTF_8)
    );
}

// DOCUMENT-22
#[tokio::test]
async fn encoder_is_not_told_that_the_text_ended() {
    let iso_2022_jp = |text: &str| {
        let rope = Rope::from(text);
        async move {
            let mut bytes = Vec::new();
            to_writer(&mut bytes, (encoding::ISO_2022_JP, false), &rope)
                .await
                .unwrap();
            bytes
        }
    };
    let expected = encoding::ISO_2022_JP.encode("日").0;
    assert_eq!(*expected, *b"\x1b$BF|\x1b(B");
    // BUG: the switch back to ASCII is missing.
    let saved = iso_2022_jp("日").await;
    assert_eq!(saved, b"\x1b$BF|");

    // Text that something else appends is then read as Japanese.
    let appended = [saved.as_slice(), b"text"].concat();
    let decoded = encoding::ISO_2022_JP.decode(&appended).0;
    assert!(!decoded.contains("text"), "{decoded}");

    // A final newline hides it.
    assert_eq!(iso_2022_jp("日\n").await, b"\x1b$BF|\x1b(B\n");
}

/// The clipboard provider in `[editor.clipboard-provider.custom]`, with the given extra keys.
#[cfg(unix)]
fn custom_provider(dir: &Path, extra: [&str; 2]) -> ClipboardProvider {
    let command = |program: &str, file: &str| {
        let file = dir.join(file);
        format!("{{ command = '{program}', args = ['{}'] }}", file.display())
    };
    let config = format!(
        "[clipboard-provider.custom]\nyank = {}\npaste = {}\n{} = {}\n{} = {}\n",
        command("cat", "system"),
        command("tee", "system"),
        extra[0],
        command("cat", "primary"),
        extra[1],
        command("tee", "primary"),
    );
    toml::from_str::<Config>(&config)
        .unwrap()
        .clipboard_provider
}

// DOCUMENT-04
#[cfg(unix)]
#[test]
fn custom_provider_reads_the_primary_clipboard_from_the_system_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("system"), "system").unwrap();
    std::fs::write(dir.path().join("primary"), "primary").unwrap();

    let provider = custom_provider(dir.path(), ["yank-primary", "paste-primary"]);
    provider
        .set_contents("new", ClipboardType::Selection)
        .unwrap();
    assert_eq!(read(&dir.path().join("primary")), "new");
    assert_eq!(read(&dir.path().join("system")), "system");
    // BUG: `yank-primary` is not used.
    let contents = provider.get_contents(&ClipboardType::Selection).unwrap();
    assert_eq!(contents, "system");
}

// DOCUMENT-04
#[cfg(unix)]
#[test]
fn custom_provider_ignores_the_key_names_from_the_book() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("system"), "system").unwrap();

    // BUG: the config loads, but writes to the primary clipboard are dropped.
    let provider = custom_provider(dir.path(), ["primary-yank", "primary-paste"]);
    provider
        .set_contents("new", ClipboardType::Selection)
        .unwrap();
    assert!(!dir.path().join("primary").exists());
    assert_eq!(read(&dir.path().join("system")), "system");
}

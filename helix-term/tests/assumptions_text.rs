//! Pins down hidden assumptions of the text editing core that show up in the running editor.
//! See `docs/assumptions/text.md`.
//! Tests with a `BUG:` comment assert today's wrong behaviour. Update them when fixing the bug.
#![cfg(feature = "integration")]

#[path = "test/helpers.rs"]
#[allow(dead_code)]
mod helpers;

use helix_core::diagnostic::{Diagnostic, DiagnosticProvider, LanguageServerId, Range, Severity};
use helix_term::{application::Application, keymap::Keymaps, ui::EditorView};
use helix_view::{current, current_ref, graphics::Rect};
use tui::buffer::Buffer;

use self::helpers::*;

fn primary(app: &Application) -> (usize, usize) {
    let (view, doc) = current_ref!(app.editor);
    let range = doc.selection(view.id).primary();
    (range.from(), range.to())
}

/// Types `keys` into a buffer with `text` and returns the primary selection.
async fn primary_after(text: &str, keys: &str) -> (usize, usize) {
    let mut app = AppBuilder::new().with_input_text(text).build().unwrap();
    let result = std::sync::Mutex::new((0, 0));
    let read = |app: &Application| *result.lock().unwrap() = primary(app);
    test_key_sequence(&mut app, Some(keys), Some(&read), false)
        .await
        .unwrap();
    let result = *result.lock().unwrap();
    result
}

// TEXT-01
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "out of range for changeset len 4")]
async fn highlight_past_the_end_panics_on_the_next_key() {
    let mut app = AppBuilder::new()
        .with_input_text("#[a|]#bc\n")
        .build()
        .unwrap();
    let (view, doc) = current!(app.editor);
    // Accepted without any check.
    doc.set_document_highlights(view.id, vec![50..53]);
    let _ = test_key_sequence(&mut app, Some("ix"), None, false).await;
}

// TEXT-04
#[tokio::test(flavor = "multi_thread")]
async fn next_function_is_unreachable_without_a_final_newline() -> anyhow::Result<()> {
    let text = "#[f|]#n a() {}\nfn b() {}";
    let keys = ":lang rust<ret>]f";
    assert_eq!(primary_after(&format!("{text}\n"), keys).await, (10, 19));
    // BUG: `fn b` should be selected here too.
    assert_eq!(primary_after(text, keys).await, (0, 1));

    let inside_b = "fn a() {}\nfn #[b|]#() {}";
    let keys = ":lang rust<ret>maf";
    assert_eq!(
        primary_after(&format!("{inside_b}\n"), keys).await,
        (10, 19)
    );
    // BUG: same for the function under the cursor.
    assert_eq!(primary_after(inside_b, keys).await, (13, 14));
    Ok(())
}

/// Draws the focused view and returns its rows.
fn draw(app: &mut Application) -> Vec<String> {
    let area = Rect::new(0, 0, 80, 10);
    app.editor.resize(area);
    let (view, doc) = current_ref!(app.editor);
    let mut buffer = Buffer::empty(area);
    EditorView::new(Keymaps::default()).render_view(
        &app.editor,
        doc,
        view,
        area,
        &mut buffer,
        true,
    );
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol.as_str())
                .collect()
        })
        .collect()
}

// TEXT-05
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "get_char_idx(annot) >= char_idx")
)]
async fn jump_label_inside_a_grapheme_breaks_the_labels_after_it() {
    for (first_word, labels_shown) in [("abc", true), ("न्दीमा", false)] {
        let text = format!("{first_word} hello world foo #[b|]#ar\n");
        let mut app = AppBuilder::new().with_input_text(text).build().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for key in helix_view::input::parse_macro("gw").unwrap() {
            let key = termina::event::KeyEvent::from(key);
            tx.send(Ok(termina::event::Event::Key(key))).unwrap();
        }
        let mut keys = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
        app.event_loop_until_idle(&mut keys).await;
        // BUG: a release build must show the labels in both cases, a debug build must not panic.
        let unlabelled = draw(&mut app)[0].contains("hello world foo");
        assert_eq!(unlabelled, !labels_shown);
    }
}

// TEXT-07
#[tokio::test(flavor = "multi_thread")]
async fn jump_back_does_nothing_after_a_vertical_move() -> anyhow::Result<()> {
    let text = "#[a|]#\nb\nc\nd\ne\nf\n";
    assert_eq!(primary_after(text, "5gg<C-s><C-o>").await, (0, 1));
    // BUG: `jk` returns to the same place, so this should go to the first line as well.
    assert_eq!(primary_after(text, "5gg<C-s>jk<C-o>").await, (8, 9));
    assert_eq!(primary_after(text, "5gg<C-s>jk<C-o><C-o>").await, (0, 1));
    Ok(())
}

// TEXT-08
#[tokio::test(flavor = "multi_thread")]
async fn selecting_all_children_moves_the_primary_to_another_selection() -> anyhow::Result<()> {
    let text = "#(|[1,2,3])#\n#[|[4,5,6]]#\n";
    // BUG: the primary selection was the second list (8..15), this is the `2` of the first.
    let after = primary_after(text, ":lang json<ret><A-I>").await;
    assert_eq!(after, (3, 4));
    Ok(())
}

// TEXT-09
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_symlink_and_its_target_are_separate_buffers() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("file.txt");
    let link = dir.path().join("link.txt");
    std::fs::write(&file, "text\n")?;
    std::os::unix::fs::symlink(&file, &link)?;
    let mut app = AppBuilder::new().with_file(&file, None).build()?;
    test_key_sequences(
        &mut app,
        vec![
            (
                Some(&format!(":o {}<ret>", link.display())),
                Some(&|app| assert_eq!(app.editor.documents().count(), 2)),
            ),
            (
                Some("ione<esc>:w<ret>"),
                Some(&|app| assert_status_not_error(&app.editor)),
            ),
            // The second save is refused because the file is newer than this buffer.
            (
                Some(&format!(":o {}<ret>itwo<esc>:w<ret>", file.display())),
                Some(&|app| {
                    let (status, severity) = app.editor.get_status().unwrap();
                    assert_eq!(*severity, Severity::Error);
                    assert!(
                        status.contains("modified by an external process"),
                        "{status}"
                    );
                }),
            ),
        ],
        false,
    )
    .await?;
    assert_eq!(std::fs::read_to_string(&file)?, "onetext\n");
    Ok(())
}

// TEXT-10
#[tokio::test(flavor = "multi_thread")]
async fn statusline_counts_a_missing_severity_as_hint() -> anyhow::Result<()> {
    let statusline = |shown: Severity| -> anyhow::Result<String> {
        let mut config = test_config();
        config.editor.statusline.diagnostics = vec![shown];
        let mut app = AppBuilder::new()
            .with_config(config)
            .with_input_text("#[a|]#bc\n")
            .build()?;
        let (_, doc) = current!(app.editor);
        let diagnostic = Diagnostic {
            range: Range { start: 0, end: 1 },
            ends_at_word: false,
            starts_at_word: false,
            zero_width: false,
            line: 0,
            message: "message".into(),
            severity: None,
            code: None,
            provider: DiagnosticProvider::Lsp {
                server_id: LanguageServerId::default(),
                identifier: None,
            },
            tags: vec![],
            source: None,
            data: None,
        };
        assert_eq!(diagnostic.severity(), Severity::Warning);
        doc.replace_diagnostics([diagnostic], &[], None);

        Ok(draw(&mut app).concat())
    };
    assert!(statusline(Severity::Hint)?.contains("● 1 "));
    assert!(!statusline(Severity::Warning)?.contains("● 1 "));
    Ok(())
}

// TEXT-11
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "char boundary")]
async fn non_ascii_editorconfig_section_panics_on_open() {
    let dir = tempfile::tempdir().unwrap();
    // BUG: any file below this folder must open.
    std::fs::write(dir.path().join(".editorconfig"), "[naïve[ab].txt]\n").unwrap();
    let file = dir.path().join("x.txt");
    std::fs::write(&file, "text\n").unwrap();
    let _ = AppBuilder::new().with_file(&file, None).build();
}

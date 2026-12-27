//! Pins the hidden assumptions listed in `docs/assumptions/commands.md`.
//!
//! A test marked `BUG` asserts behaviour that is wrong today. When you fix the bug, update the test and the doc.
#![cfg(all(feature = "integration", unix))]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, LazyLock,
    },
    time::Duration,
};

use helix_core::{
    diagnostic::Severity,
    indent::IndentStyle,
    snippets::{ActiveSnippet, Snippet, SnippetRenderCtx},
    Selection,
};
use helix_loader::workspace_trust::TrustStatus;
use helix_term::{
    application::Application,
    commands::MappableCommand,
    config::Config,
    job::{Callback, Job, Jobs},
    keymap::KeyTrie,
};
use helix_view::{current, current_ref, doc, document::Mode, input::parse_macro};
use termina::event::{Event, KeyEvent};
use tokio_stream::wrappers::UnboundedReceiverStream;

use helpers::*;

const LINES: &str = "#[o|]#ne\ntwo\nthree\nfour\nfive\nsix\nseven\n";

/// Keeps the tests away from the user's config, themes and workspace trust grants.
static ISOLATED_DIRS: LazyLock<()> = LazyLock::new(|| {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("assumptions_commands");
    let _ = std::fs::remove_dir_all(&root);
    for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"] {
        let dir = root.join(var);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(var, dir);
    }
    let config = root.join("config.toml");
    // Loaded by `:workspace-trust`. Must not start a real language server.
    let settings =
        "[editor]\ntrue-color = true\nlsp.enable = false\nword-completion.enable = false\n";
    std::fs::write(&config, settings).unwrap();
    helix_loader::initialize_config_file(Some(config));
});

fn config(keys: &str) -> Config {
    let mut config = test_config();
    config.keys = toml::from_str::<HashMap<Mode, KeyTrie>>(keys).unwrap();
    config
}

fn builder(keys: &str) -> AppBuilder {
    LazyLock::force(&ISOLATED_DIRS);
    AppBuilder::new().with_config(config(keys))
}

fn app(keys: &str, text: &str) -> Application {
    builder(keys).with_input_text(text).build().unwrap()
}

type Step<'a> = (&'a str, &'a dyn Fn(&Application));

async fn run(app: &mut Application, steps: Vec<Step<'_>>) -> anyhow::Result<()> {
    let steps = steps
        .into_iter()
        .map(|(keys, check)| (Some(keys), Some(check)))
        .collect();
    test_key_sequences(app, steps, false).await
}

fn text(app: &Application) -> String {
    doc!(app.editor).text().to_string()
}

fn selection(app: &Application) -> &Selection {
    let (view, doc) = current_ref!(app.editor);
    doc.selection(view.id)
}

fn cursor_line(app: &Application) -> usize {
    let text = doc!(app.editor).text().slice(..);
    selection(app).primary().cursor_line(text)
}

fn status(app: &Application) -> (&str, Severity) {
    let (message, severity) = app.editor.get_status().expect("no status message");
    (message, *severity)
}

fn assert_error(app: &Application, expected: &str) {
    let (message, severity) = status(app);
    assert_eq!(severity, Severity::Error, "{message}");
    assert!(message.contains(expected), "{message}");
}

fn register(app: &Application, name: char) -> String {
    let value = app.editor.registers.first(name, &app.editor).unwrap();
    value.into_owned()
}

/// A directory that counts as a workspace, with an open file in it.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "one\n").unwrap();
    (dir, file)
}

// COMMANDS-02
#[tokio::test(flavor = "multi_thread")]
async fn shell_commands_use_stderr_as_the_result() -> anyhow::Result<()> {
    // BUG: a failing command should leave the text alone and report an error.
    let mut failing = app("", LINES);
    run(
        &mut failing,
        vec![("x|echo boom <gt>&2; exit 3<ret>", &|app| {
            assert!(text(app).starts_with("boom\ntwo\n"));
            assert_status_not_error(&app.editor);
        })],
    )
    .await?;

    // Without output on stderr the same failure is noticed.
    let mut silent = app("", LINES);
    run(
        &mut silent,
        vec![("x|exit 3<ret>", &|app| {
            assert!(text(app).starts_with("one\ntwo\n"));
            assert_error(app, "Shell command failed");
        })],
    )
    .await?;

    // BUG: a warning on stderr replaces the output of a command that worked.
    let mut warning = app("", LINES);
    run(
        &mut warning,
        vec![("x|echo warn <gt>&2; tr a-z A-Z<ret>", &|app| {
            assert!(text(app).starts_with("warn\ntwo\n"));
        })],
    )
    .await
}

// COMMANDS-02
#[tokio::test(flavor = "multi_thread")]
async fn keep_pipe_keeps_selections_when_the_failing_command_prints_to_stderr() -> anyhow::Result<()>
{
    let mut quiet = app("", LINES);
    run(
        &mut quiet,
        vec![("%<A-s>$grep -q one<ret>", &|app| {
            assert_eq!(selection(app).len(), 1);
        })],
    )
    .await?;

    // BUG: only the `one` line should stay selected.
    let mut noisy = app("", LINES);
    run(
        &mut noisy,
        vec![(
            "%<A-s>$grep -q one || { echo no <gt>&2; exit 1; }<ret>",
            &|app| assert_eq!(selection(app).len(), 7),
        )],
    )
    .await
}

/// Lines 3 to 8 are one added hunk. `keys` edits inside it and uses the hunk in one event.
async fn use_stale_hunk(keys: &str) {
    let mut app = app(keys, "#[1|]#\n2\n3\n4\n5\n6\n7\n8\n");
    current!(app.editor).1.set_diff_base(b"1\n2\n".to_vec());
    while doc!(app.editor).diff_handle().unwrap().load().is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    // The single-threaded runtime cannot update the diff while the macro runs.
    let _ = run(&mut app, vec![("<C-x>", &|_| ())]).await;
}

// COMMANDS-03
// BUG: the hunk should be clamped to the text, like `hunk_range` does.
#[tokio::test]
#[should_panic(expected = "Line index out of bounds")]
async fn change_textobject_panics_on_a_hunk_older_than_the_text() {
    use_stale_hunk("[normal]\nC-x = '@5gg3xdkmig'").await;
}

// COMMANDS-03
// BUG: as above.
#[tokio::test]
#[should_panic(expected = "Line index out of bounds")]
async fn reset_diff_change_panics_on_a_hunk_older_than_the_text() {
    use_stale_hunk("[normal]\nC-x = '@5gg3xdk:diffget<ret>'").await;
}

// COMMANDS-04
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_typed_line_number_leaves_the_preview_active() -> anyhow::Result<()> {
    // Cancelling without deleting the number restores the cursor.
    let mut restored = app("", LINES);
    run(
        &mut restored,
        vec![(":5<esc>", &|app| {
            assert_eq!(cursor_line(app), 0);
            assert!(app.editor.last_selection.is_none());
        })],
    )
    .await?;

    // BUG: the cursor should be back on line 0 and nothing should be left over.
    let mut leftover = app("", LINES);
    run(
        &mut leftover,
        vec![(":5<backspace><esc>", &|app| {
            assert_eq!(cursor_line(app), 4);
            assert!(app.editor.last_selection.is_some());
        })],
    )
    .await
}

// COMMANDS-04
// BUG: the selection of the long buffer is restored in the short one.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "char_idx <= slice.len_chars()")]
async fn leftover_line_number_preview_panics_in_a_shorter_buffer() {
    let mut app = app("", "one\ntwo\nthree\nfour\nfive\nsix\nsev#[e|]#n\n");
    let _ = run(
        &mut app,
        vec![(":2<C-u><esc>", &|_| ()), (":new<ret>:1<esc>", &|_| ())],
    )
    .await;
}

// COMMANDS-05
#[tokio::test(flavor = "multi_thread")]
async fn command_palette_drops_what_a_command_defers() -> anyhow::Result<()> {
    // BUG: `x` should be the target of `find_next_char`, and select `a b x`.
    let mut next_key = app("", "#[a|]# b x c\n");
    run(
        &mut next_key,
        vec![
            ("<space>?find_next_char", &|_| ()),
            ("<ret>", &|app| {
                assert_eq!(selection(app).primary().len(), 1)
            }),
            ("x", &|app| {
                assert_eq!(selection(app).primary().len(), "a b x c\n".len());
            }),
        ],
    )
    .await?;

    // BUG: `command_mode` should open a prompt that takes these keys. They reach the buffer.
    let mut layer = app("", "#[a|]# b x c\n");
    run(
        &mut layer,
        vec![
            ("<space>?command_mode", &|_| ()),
            ("<ret>", &|_| ()),
            ("iZ<esc>", &|app| assert_eq!(text(app), "Za b x c\n")),
        ],
    )
    .await
}

// COMMANDS-05
#[tokio::test(flavor = "multi_thread")]
async fn replaying_a_macro_from_the_palette_blocks_macros_for_the_session() -> anyhow::Result<()> {
    let mut app = app("", LINES);
    run(
        &mut app,
        vec![
            ("QxdQ<space>?replay_macro", &|_| ()),
            // BUG: the macro should have run and `macro_replaying` should be empty.
            ("<ret>", &|app| {
                assert_eq!(app.editor.macro_replaying, ['@']);
                assert!(text(app).starts_with("two\n"));
            }),
            ("q", &|app| assert_error(app, "already replaying")),
            // Recording is off while a macro counts as replaying.
            ("\"aQxd\"aQ", &|app| assert_eq!(register(app, 'a'), "")),
        ],
    )
    .await
}

// COMMANDS-06
#[tokio::test(flavor = "multi_thread")]
async fn repeat_misses_insert_mode_entered_from_the_palette() -> anyhow::Result<()> {
    let mut app = app("", "#[\n|]#");
    run(
        &mut app,
        vec![
            ("ifoo<esc>o<esc><space>?insert_mode", &|_| ()),
            ("<ret>", &|app| assert_eq!(app.editor.mode(), Mode::Insert)),
            ("bar<esc>", &|app| assert_eq!(text(app), "foo\nbar\n")),
            // BUG: should insert `bar` in place. It opens a line, because `o` was the last command.
            (".", &|app| assert_eq!(text(app), "foo\nbar\nbar\n")),
        ],
    )
    .await
}

// COMMANDS-06
#[tokio::test(flavor = "multi_thread")]
async fn repeat_forgets_the_register() -> anyhow::Result<()> {
    let mut app = app("", "#[one|]# two\n");
    run(
        &mut app,
        vec![
            ("y\"_cfoo<esc>", &|app| {
                assert_eq!(text(app), "foo two\n");
                assert_eq!(register(app, '"'), "one");
            }),
            // BUG: should delete into the black hole again and keep `one`.
            ("wmiw.", &|app| {
                assert_eq!(text(app), "foo foo\n");
                assert_eq!(register(app, '"'), "two");
            }),
        ],
    )
    .await
}

// COMMANDS-07
#[tokio::test(flavor = "multi_thread")]
async fn trusting_a_workspace_drops_runtime_settings() -> anyhow::Result<()> {
    LazyLock::force(&ISOLATED_DIRS);
    let (_dir, file) = workspace();
    let mut config = test_config();
    config.editor.true_color = true;
    let mut app = AppBuilder::new()
        .with_config(config)
        .with_file(&file, None)
        .build()?;
    let default_theme = app.editor.theme.name().to_string();
    assert_ne!(default_theme, "nord");
    run(
        &mut app,
        vec![
            (
                ":theme nord<ret>:set-language diff<ret>:set scrolloff 1<ret>",
                &|app| {
                    assert_eq!(app.editor.theme.name(), "nord");
                    assert_eq!(doc!(app.editor).language_name(), Some("diff"));
                    assert_eq!(app.editor.config().scrolloff, 1);
                },
            ),
            // BUG: trusting a workspace should not touch these.
            (":workspace-trust<ret>", &|app| {
                assert_eq!(app.editor.theme.name(), default_theme);
                assert_ne!(doc!(app.editor).language_name(), Some("diff"));
                assert_eq!(app.editor.config().scrolloff, 5);
            }),
        ],
    )
    .await
}

// COMMANDS-08
#[tokio::test(flavor = "multi_thread")]
async fn workspace_trust_ignores_its_argument() -> anyhow::Result<()> {
    let (_dir, file) = workspace();
    let (other, _) = workspace();
    let trust = |app: &Application| {
        let trust = &app.editor.workspace_trust;
        (
            trust.status(doc!(app.editor).workspace_root()),
            trust.status(&other.path().canonicalize().unwrap()),
        )
    };
    let mut app = builder("").with_file(&file, None).build()?;
    assert_eq!(
        trust(&app),
        (TrustStatus::Untrusted, TrustStatus::Untrusted)
    );

    let other_path = other.path().display();
    let trust_other = format!(":workspace-trust {other_path}<ret>");
    let untrust_other = format!(":workspace-untrust {other_path}<ret>");
    run(
        &mut app,
        vec![
            // BUG: the current workspace is trusted, not the one that was named.
            (&trust_other, &|app| {
                assert_eq!(trust(app), (TrustStatus::Trusted, TrustStatus::Untrusted));
            }),
            (&untrust_other, &|app| {
                assert_eq!(trust(app), (TrustStatus::Untrusted, TrustStatus::Untrusted));
            }),
        ],
    )
    .await
}

fn app_with_formatter(file: &Path, formatter: &str) -> Application {
    std::fs::write(file, "fn main() {\nx;\n}\n").unwrap();
    let language =
        format!("[[language]]\nname = 'rust'\nauto-format = true\nformatter = {{ {formatter} }}\n");
    builder("")
        .with_file(file, None)
        .with_lang_loader(test_syntax_loader(Some(language)))
        .build()
        .unwrap()
}

// COMMANDS-10
#[tokio::test(flavor = "multi_thread")]
async fn format_errors_on_save_are_not_shown() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("a.rs");
    let mut app = app_with_formatter(
        &file,
        "command = 'sh', args = ['-c', 'echo bad syntax >&2; exit 2']",
    );
    run(
        &mut app,
        vec![
            (":format<ret>", &|app| assert_error(app, "bad syntax")),
            // BUG: should mention that formatting failed.
            (":w<ret>", &|app| {
                let (message, severity) = status(app);
                assert!(message.contains("written"), "{message}");
                assert_eq!(severity, Severity::Info);
            }),
        ],
    )
    .await
}

// COMMANDS-10
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_formatter_counts_as_no_formatter() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("a.rs");
    let mut app = app_with_formatter(&file, "command = 'helix-test-no-such-formatter'");
    run(
        &mut app,
        vec![
            (":w<ret>", &|app| {
                assert!(status(app).0.contains("written"));
                assert_eq!(text(app), "fn main() {\nx;\n}\n");
            }),
            // BUG: should say that the formatter was not found. It re-indents instead.
            (":format<ret>", &|app| {
                assert_status_not_error(&app.editor);
                assert_eq!(text(app), "fn main() {\n    x;\n}\n");
            }),
        ],
    )
    .await
}

// COMMANDS-11
#[tokio::test(flavor = "multi_thread")]
async fn a_quoted_expansion_with_empty_output_is_not_expanded() -> anyhow::Result<()> {
    let mut app = app("", LINES);
    run(
        &mut app,
        vec![
            (":echo %sh{true}<ret>", &|app| assert_eq!(status(app).0, "")),
            // BUG: should be empty.
            (":echo \"%sh{true}\"<ret>", &|app| {
                assert_eq!(status(app).0, "%sh{true}");
            }),
            // BUG: should be `foo`.
            (":echo \"%reg{z}foo\"<ret>", &|app| {
                assert_eq!(status(app).0, "%reg{z}foo");
            }),
            (":echo \"a%reg{z}foo\"<ret>", &|app| {
                assert_eq!(status(app).0, "afoo");
            }),
        ],
    )
    .await
}

// COMMANDS-12
#[tokio::test(flavor = "multi_thread")]
async fn the_second_set_or_toggle_in_a_sequence_undoes_the_first() -> anyhow::Result<()> {
    let keys = r#"
        [normal]
        C-x = [":set scrolloff 1", ":set text-width 50"]
        C-y = [":toggle cursorline", ":toggle cursorcolumn"]
    "#;
    let mut app = app(keys, LINES);
    run(
        &mut app,
        vec![
            // BUG: scrolloff should be 1.
            ("<C-x>", &|app| {
                let config = app.editor.config();
                assert_eq!((config.scrolloff, config.text_width), (5, 50));
            }),
            // BUG: both should be on.
            ("<C-y>", &|app| {
                let config = app.editor.config();
                assert_eq!((config.cursorline, config.cursorcolumn), (false, true));
            }),
        ],
    )
    .await
}

// COMMANDS-13
#[tokio::test(flavor = "multi_thread")]
async fn a_sequence_does_not_wait_for_a_command_that_needs_a_key() -> anyhow::Result<()> {
    let keys = "[normal]\nC-x = ['extend_next_char', 'delete_selection']";
    let mut app = app(keys, "#[o|]#ne two; three\n");
    run(
        &mut app,
        vec![
            // The delete has already run, before the target key is typed.
            ("<C-x>", &|app| assert_eq!(text(app), "ne two; three\n")),
            (";", &|app| {
                assert_eq!(text(app), "ne two; three\n");
                assert_eq!(selection(app).primary().len(), "ne two;".len());
            }),
        ],
    )
    .await
}

// COMMANDS-14
#[tokio::test(flavor = "multi_thread")]
async fn clearing_the_prompt_keeps_a_theme_preview() -> anyhow::Result<()> {
    LazyLock::force(&ISOLATED_DIRS);
    let mut config = test_config();
    config.editor.true_color = true;
    let mut app = AppBuilder::new().with_config(config).build()?;
    let initial = app.editor.theme.name().to_string();
    run(
        &mut app,
        vec![
            (":theme nord<esc>", &|app| {
                assert_eq!(app.editor.theme.name(), initial);
            }),
            // BUG: should also go back to the initial theme.
            (":theme nord<C-u><esc>", &|app| {
                assert_eq!(app.editor.theme.name(), "nord");
            }),
        ],
    )
    .await
}

// COMMANDS-15
// BUG: should exit cleanly.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "entered unreachable code")]
async fn a_command_after_quit_in_a_sequence_panics() {
    let mut app = app("[normal]\nC-x = [':quit!', 'move_char_left']", LINES);
    let _ = test_key_sequence(&mut app, Some("<C-x>"), None, true).await;
}

// COMMANDS-15
// BUG: should exit cleanly.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "entered unreachable code")]
async fn a_key_after_quit_in_a_macro_panics() {
    let mut app = app("[normal]\nC-x = '@:q!<ret>j'", LINES);
    let _ = test_key_sequence(&mut app, Some("<C-x>"), None, true).await;
}

// COMMANDS-16
#[tokio::test(flavor = "multi_thread")]
async fn goto_file_does_not_decode_file_urls() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("a b.txt");
    std::fs::write(&file, "hello\n")?;
    let url = helix_stdx::Url::from_file_path(&file).unwrap();
    assert_eq!(url.to_file_path().unwrap(), file);

    // BUG: should open the existing file.
    let mut selected = app("", &format!("#[{url}|]#\n"));
    run(
        &mut selected,
        vec![("gf", &|app| {
            let path = doc!(app.editor).path().unwrap();
            assert!(path.ends_with("a%20b.txt"), "{path:?}");
            assert_eq!(text(app), "\n");
        })],
    )
    .await?;

    // BUG: path detection around a one-character cursor cuts the URL after `file://`.
    let mut under_cursor = app("", &format!("#[f|]#{}\n", &url.as_str()[1..]));
    run(
        &mut under_cursor,
        vec![("gf", &|app| assert_error(app, "IrregularFile"))],
    )
    .await
}

// COMMANDS-16
#[test]
fn a_path_with_a_line_number_parses_as_a_url() {
    // BUG: `goto_file_impl` tries this first, and opens every scheme but `file` externally.
    let url = helix_stdx::Url::parse("main.rs:12").unwrap();
    assert_eq!(url.scheme(), "main.rs");
}

// COMMANDS-17
#[tokio::test(flavor = "multi_thread")]
async fn record_macro_drops_only_the_last_key_of_its_binding() -> anyhow::Result<()> {
    let mut app = app("[normal]\nC-x = { r = 'record_macro' }", LINES);
    run(
        &mut app,
        // BUG: should be `x`.
        vec![("<C-x>rx<C-x>r", &|app| {
            assert_eq!(register(app, '@'), "x<C-x>");
        })],
    )
    .await
}

// COMMANDS-17
#[tokio::test(flavor = "multi_thread")]
async fn macros_do_not_record_pasted_text() -> anyhow::Result<()> {
    let mut app = app("", "#[\n|]#");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut input = UnboundedReceiverStream::new(rx);
    let send_keys = |keys: &str| {
        for key in parse_macro(keys).unwrap() {
            tx.send(Ok(Event::Key(KeyEvent::from(key)))).unwrap();
        }
    };
    send_keys("Qi");
    tx.send(Ok(Event::Paste("PASTED".into())))?;
    send_keys("z<esc>Q");
    app.event_loop_until_idle(&mut input).await;
    assert_eq!(text(&app), "PASTEDz\n");
    // BUG: replaying this gives a different result, and nothing says so.
    assert_eq!(register(&app, '@'), "iz<esc>");
    Ok(())
}

// COMMANDS-18
#[tokio::test(flavor = "multi_thread")]
async fn a_macro_binding_cannot_replay_the_default_register() -> anyhow::Result<()> {
    let keys = "[normal]\nC-x = '@xq'\nC-y = '@x\"aq'";
    let mut app = app(keys, LINES);
    run(
        &mut app,
        vec![
            // BUG: the two macros are different, so this should delete the line.
            ("QdQ<C-x>", &|app| {
                assert_error(app, "already replaying");
                assert!(text(app).starts_with("ne\n"));
            }),
            // It works with any other register.
            ("\"aQd\"aQ", &|app| assert!(text(app).starts_with("two\n"))),
            ("<C-y>", &|app| assert!(text(app).starts_with("three\n"))),
        ],
    )
    .await
}

// COMMANDS-19
#[tokio::test(flavor = "multi_thread")]
async fn going_back_at_the_first_tabstop_ends_the_snippet() -> anyhow::Result<()> {
    let keys = "[insert]\nC-x = 'goto_prev_tabstop'\nC-y = 'goto_next_tabstop'";
    let mut app = app(keys, "#[\n|]#");
    {
        let (view, doc) = current!(app.editor);
        let mut ctx = SnippetRenderCtx {
            resolve_var: Box::new(|_| None),
            tab_width: 4,
            indent_style: IndentStyle::Spaces(4),
            line_ending: "\n",
        };
        let (transaction, selection, snippet) = Snippet::parse("fn $1($2) {$0}")?.render(
            doc.text(),
            &Selection::point(0),
            |_| (0, 0),
            &mut ctx,
        );
        doc.apply(&transaction, view.id);
        doc.set_selection(view.id, selection);
        doc.active_snippet = ActiveSnippet::new(snippet);
    }
    run(
        &mut app,
        vec![
            ("i<C-y><C-x>", &|app| {
                assert!(doc!(app.editor).active_snippet.is_some());
            }),
            // BUG: the snippet should stay active.
            ("<C-x>", &|app| {
                assert!(doc!(app.editor).active_snippet.is_none());
            }),
            ("<C-y>", &|app| {
                assert_error(app, "no snippet is currently active");
            }),
        ],
    )
    .await
}

// COMMANDS-20
#[tokio::test(flavor = "multi_thread")]
async fn word_bounding_a_search_does_not_group_alternatives() -> anyhow::Result<()> {
    let keys = "[normal]\nC-x = 'make_search_word_bounded'";
    let mut app = app(keys, "#[z|]#z xbar foo\n");
    run(
        &mut app,
        vec![
            ("/foo|bar<ret>gg<C-x>", &|app| {
                assert_eq!(register(app, '/'), r"\bfoo|bar\b");
            }),
            // BUG: should skip `xbar` and select `foo`.
            ("n", &|app| {
                let range = selection(app).primary();
                assert_eq!((range.from(), range.to()), (4, 7));
            }),
        ],
    )
    .await
}

// COMMANDS-21
#[tokio::test(flavor = "multi_thread")]
async fn select_line_below_shares_its_count_between_cursors() -> anyhow::Result<()> {
    let keys = "[normal]\nC-x = 'select_line_below'";
    let mut app = app(keys, "#[a|]#a\nbb\ncc\ndd\n#(e|)#e\nff\ngg\nhh\n");
    run(
        &mut app,
        vec![("3<C-x>", &|app| {
            let text = doc!(app.editor).text().slice(..);
            let lines: Vec<_> = selection(app).line_ranges(text).collect();
            // BUG: the second cursor should also get three lines (4, 6).
            assert_eq!(lines, [(0, 2), (4, 5)]);
        })],
    )
    .await
}

// COMMANDS-22
#[tokio::test(flavor = "multi_thread")]
async fn insert_char_interactive_stays_in_insert_mode_after_its_error() -> anyhow::Result<()> {
    let keys = "[normal]\nC-x = 'insert_char_interactive'";
    let mut app = app(keys, LINES);
    run(
        &mut app,
        vec![
            ("3<C-x>z", &|app| {
                assert_eq!(app.editor.mode(), Mode::Normal)
            }),
            // BUG: should be back in normal mode.
            ("3<C-x><ret>", &|app| {
                assert_error(app, "multiple newlines not yet supported");
                assert_eq!(app.editor.mode(), Mode::Insert);
            }),
        ],
    )
    .await
}

// COMMANDS-23
#[tokio::test(flavor = "multi_thread")]
async fn update_reads_a_flag_that_it_rejects() -> anyhow::Result<()> {
    let mut app = app("", LINES);
    run(
        &mut app,
        // BUG: `update` handles this flag, but its signature does not declare it.
        vec![(":update --no-code-actions<ret>", &|app| {
            assert_error(app, "unknown flag '--no-code-actions'");
        })],
    )
    .await
}

// COMMANDS-23
// BUG: `Args::has_flag` asserts that the flag is declared, so debug builds crash here.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "flag '--no-code-actions' does not belong to the command's signature")]
async fn update_of_a_modified_buffer_panics_in_debug_builds() {
    let mut app = app("", LINES);
    let _ = run(&mut app, vec![("ix<esc>:update<ret>", &|_| ())]).await;
}

// COMMANDS-24
#[tokio::test(flavor = "multi_thread")]
async fn commands_unknown_to_the_completion_hook_close_the_menu() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("alpha.txt"), "")?;
    let file = dir.path().join("doc.txt");
    std::fs::write(&file, "./alp\n")?;
    let mut app = builder("").with_file(&file, None).build()?;
    run(
        &mut app,
        vec![
            ("5li<C-x>", &|app| {
                assert!(app.editor.last_completion.is_some());
            }),
            // `delete_char_backward` is on the list, `move_char_left` is not.
            ("<backspace>", &|app| {
                assert!(app.editor.last_completion.is_some());
            }),
            ("<left>", &|app| {
                assert!(app.editor.last_completion.is_none());
            }),
        ],
    )
    .await
}

// COMMANDS-24
#[test]
fn command_names_matched_as_strings_exist() {
    // Reads the source because a pattern in a private function cannot be inspected.
    let source = include_str!("../src/handlers/completion.rs");
    let hook = source
        .split_once("fn completion_post_command_hook(")
        .and_then(|(_, rest)| rest.split_once("\npub(super) fn register_hooks("))
        .expect("the completion hook moved")
        .0;
    let names: Vec<_> = hook.split('"').skip(1).step_by(2).collect();
    assert!(names.contains(&"delete_char_backward"), "{names:?}");
    for name in names {
        assert!(
            MappableCommand::STATIC_COMMAND_LIST
                .iter()
                .any(|command| command.name() == name),
            "`{name}` is matched in completion.rs but is not a command"
        );
    }

    // `no_op` is hidden from the key hints by name.
    let keys: KeyTrie = toml::from_str("a = 'no_op'\nb = 'search'").unwrap();
    assert_eq!(keys.reverse_map().keys().collect::<Vec<_>>(), ["search"]);
}

// COMMANDS-25
#[tokio::test(flavor = "multi_thread")]
async fn flushing_jobs_before_quit_drops_some_kinds_of_work() -> anyhow::Result<()> {
    let mut app = app("", LINES);
    let mut jobs = Jobs::new();
    let ran = Arc::new(AtomicUsize::new(0));

    let followup = |wait: bool| {
        let ran = ran.clone();
        let inner = Job::with_callback(async move {
            Ok(Callback::Editor(Box::new(move |_| {
                ran.fetch_add(1, Ordering::Relaxed);
            })))
        });
        let inner = if wait {
            inner.wait_before_exiting()
        } else {
            inner
        };
        Job::with_callback(async move { Ok(Callback::Followup(Box::new(move |_| Some(inner)))) })
            .wait_before_exiting()
    };

    jobs.add(followup(true));
    jobs.finish(&mut app.editor, None).await?;
    assert_eq!(ran.load(Ordering::Relaxed), 1);

    // The inner job does not ask to be waited for: never polled.
    jobs.add(followup(false));
    jobs.finish(&mut app.editor, None).await?;
    assert_eq!(ran.load(Ordering::Relaxed), 1);

    // Needs a compositor, but `block_try_flush_writes` has none: never called.
    let counter = ran.clone();
    jobs.add(
        Job::with_callback(async move {
            Ok(Callback::EditorCompositor(Box::new(move |_, _| {
                counter.fetch_add(1, Ordering::Relaxed);
            })))
        })
        .wait_before_exiting(),
    );
    jobs.finish(&mut app.editor, None).await?;
    assert_eq!(ran.load(Ordering::Relaxed), 1);
    Ok(())
}

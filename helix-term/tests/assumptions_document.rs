//! Pins down hidden assumptions around documents, views and editor state.
//! Explained in `docs/assumptions/document.md`.
#![cfg(all(feature = "integration", not(windows)))]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime},
};

use futures_util::FutureExt;
use helix_core::{indent::IndentStyle, Selection};
use helix_lsp::{lsp, OffsetEncoding};
use helix_term::{application::Application, config::Config};
use helix_view::{clipboard::ClipboardProvider, current, doc, editor::Action, input::parse_macro};
use termina::event::{Event, KeyEvent};

use tokio_stream::wrappers::UnboundedReceiverStream;

use helpers::{test_config, test_syntax_loader, AppBuilder};

/// Long enough for anything that is going to happen. Only reached when a test fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// Keeps the tests away from the user's config and state.
static ISOLATED_DIRS: LazyLock<()> = LazyLock::new(|| {
    // One directory per process, since one of the tests starts this binary again.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("assumptions_document-{}", std::process::id()));
    for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"] {
        let dir = root.join(var);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(var, dir);
    }
    std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    std::env::set_var("GIT_CONFIG_SYSTEM", "/dev/null");
    let config = root.join("config.toml");
    let settings = "[editor]\nlsp.enable = false\nword-completion.enable = false\n\
                    workspace-trust.level = 'insecure'\n";
    std::fs::write(&config, settings).unwrap();
    helix_loader::initialize_config_file(Some(config));
});

fn builder() -> AppBuilder {
    LazyLock::force(&ISOLATED_DIRS);
    AppBuilder::new()
}

fn open(path: &Path) -> Application {
    builder().with_file(path, None).build().unwrap()
}

fn config(edit: impl FnOnce(&mut Config)) -> Config {
    let mut config = test_config();
    edit(&mut config);
    config
}

/// Queues all keys, then runs the main loop until idle. Returns false if the editor exited.
async fn press(app: &mut Application, keys: &str) -> bool {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    for key in parse_macro(keys).unwrap() {
        tx.send(Ok(Event::Key(KeyEvent::from(key)))).unwrap();
    }
    // The timer is off after it fired, and without it the loop does not become idle.
    app.editor.reset_idle_timer();
    app.event_loop_until_idle(&mut UnboundedReceiverStream::new(rx))
        .await
}

/// Runs the main loop until `condition` holds.
async fn run_until(app: &mut Application, what: &str, condition: impl Fn(&Application) -> bool) {
    let start = Instant::now();
    while !condition(app) {
        assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
        assert!(press(app, "").await, "editor exited");
    }
}

/// Presses `keys`, then waits for a status message with `expected` in it. Saves and config changes
/// may take longer than the main loop needs to become idle.
async fn press_until(app: &mut Application, keys: &str, expected: &str) {
    app.editor.clear_status();
    assert!(press(app, keys).await, "editor exited");
    run_until(app, expected, |app| status(app).contains(expected)).await;
}

fn status(app: &Application) -> &str {
    app.editor.get_status().map_or("", |(msg, _)| msg)
}

fn text(app: &Application) -> String {
    doc!(app.editor).text().to_string()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// A temporary directory and its path without symlinks.
fn temp_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    (dir, path)
}

fn write_file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// Formats Rust files with a shell script, which gets the name of the buffer as `$0`.
fn formatter(script: &str) -> helix_core::syntax::Loader {
    test_syntax_loader(Some(format!(
        "[[language]]\nname = 'rust'\nauto-format = true\n\
         formatter = {{ command = 'sh', args = ['-c', \"{script}\", '%{{buffer_name}}'] }}\n"
    )))
}

// -- Saving

/// DOCUMENT-02
#[tokio::test(flavor = "multi_thread")]
async fn save_with_uncommitted_changes_makes_undo_look_saved() {
    let (_guard, dir) = temp_dir();
    let path = write_file(&dir, "a.rs", "a\n");
    let go = dir.join("go");
    let slow = formatter(&format!(
        "while [ ! -e '{}' ]; do sleep 0.01; done; cat",
        go.display()
    ));
    let mut app = builder()
        .with_file(&path, None)
        .with_lang_loader(slow)
        .build()
        .unwrap();

    press(&mut app, "ix<esc>:w<ret>").await;
    press(&mut app, "ihello").await;
    assert_eq!(read(&path), "a\n");
    // The formatter ends while the user types.
    std::fs::write(go, "").unwrap();
    run_until(&mut app, "the save", |app| status(app).contains("written")).await;
    assert_eq!(read(&path), "xhelloa\n");

    press(&mut app, "<esc>u").await;
    assert_eq!(text(&app), "xa\n");
    // BUG: the file has another text, but the buffer counts as saved and `:q` does not warn.
    assert!(!doc!(app.editor).is_modified());
    assert!(!press(&mut app, ":q<ret>").await);
    assert_eq!(read(&path), "xhelloa\n");
}

/// DOCUMENT-05
#[tokio::test(flavor = "multi_thread")]
async fn renaming_a_buffer_forgets_that_the_file_was_changed_outside() {
    let (_guard, dir) = temp_dir();
    let path = write_file(&dir, "a.txt", "old\n");
    let mut app = open(&path);
    press(&mut app, "%cmine<esc>").await;

    std::fs::write(&path, "theirs\n").unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    press_until(&mut app, ":w<ret>", "modified by an external process").await;

    let renamed = dir.join("b.txt");
    press(&mut app, &format!(":mv {}<ret>", renamed.display())).await;
    assert_eq!(read(&renamed), "theirs\n");
    // BUG: the same `:w` now overwrites the change.
    press_until(&mut app, ":w<ret>", "written").await;
    assert_eq!(read(&renamed), "mine\n");
}

/// DOCUMENT-09
#[tokio::test(flavor = "multi_thread")]
async fn write_quit_right_after_write_reports_an_external_change() {
    let (_guard, dir) = temp_dir();
    let path = write_file(&dir, "a.txt", "\n");
    let mut app = open(&path);
    // BUG: nobody else touched the file.
    assert!(press(&mut app, "ione<esc>:w<ret>:wq<ret>").await);
    assert!(status(&app).contains("modified by an external process"));
    drop(app);

    // Without auto-format each save has its own text, and the later text is not written.
    let path = write_file(&dir, "b.txt", "\n");
    let mut app = builder()
        .with_config(config(|config| config.editor.auto_format = false))
        .with_file(&path, None)
        .build()
        .unwrap();
    let error = "modified by an external process";
    press_until(&mut app, "ione<esc>:w<ret>atwo<esc>:w<ret>", error).await;
    assert_eq!(read(&path), "one\n");
    assert_eq!(text(&app), "one\ntwo\n");
    assert!(doc!(app.editor).is_modified());
}

/// DOCUMENT-06, the part that is not covered by EVENTS-01
#[tokio::test(flavor = "multi_thread")]
async fn quitting_after_a_saved_scratch_buffer_was_replaced_panics() {
    let (_guard, dir) = temp_dir();
    let new = dir.join("new.txt");
    let other = write_file(&dir, "other.txt", "other\n");
    let mut app = builder()
        .with_config(config(|config| config.editor.auto_format = false))
        .build()
        .unwrap();
    let keys = format!(":w {}<ret>:o {}<ret>", new.display(), other.display());

    // The main loop only logs that the document is gone.
    assert!(press(&mut app, &keys).await);
    run_until(&mut app, "the save", |app| app.editor.write_count == 0).await;
    assert_eq!(read(&new), "\n");
    drop(app);

    let mut app = builder()
        .with_config(config(|config| config.editor.auto_format = false))
        .build()
        .unwrap();
    // BUG: `:q` looks for the document of the save, but opening a file removed it.
    let keys = format!("{keys}:q<ret>");
    let quit = AssertUnwindSafe(press(&mut app, &keys));
    let panic = quit.catch_unwind().await.unwrap_err();
    let message = panic.downcast_ref::<&str>().unwrap();
    assert!(message.contains("`Option::unwrap()` on a `None`"));
}

/// DOCUMENT-08
#[tokio::test(flavor = "multi_thread")]
async fn formatter_arguments_name_the_focused_buffer() {
    let (_guard, dir) = temp_dir();
    let a = write_file(&dir, "a.rs", "a\n");
    let b = write_file(&dir, "b.rs", "b\n");
    let mut app = builder()
        .with_file(&a, None)
        .with_lang_loader(formatter("cat > /dev/null; basename $0"))
        .build()
        .unwrap();
    press(
        &mut app,
        &format!("ix<esc>:o {}<ret>ix<esc>:wa<ret>", b.display()),
    )
    .await;
    run_until(&mut app, "the saves", |app| {
        !app.editor.documents().any(|doc| doc.is_modified())
    })
    .await;
    assert_eq!(read(&b), "b.rs\n");
    // BUG: a.rs was formatted as b.rs.
    assert_eq!(read(&a), "b.rs\n");
}

// -- Clipboard

/// DOCUMENT-01
#[tokio::test(flavor = "multi_thread")]
async fn clipboard_that_starts_with_the_last_yank_is_taken_for_it() {
    let (_guard, dir) = temp_dir();
    let clipboard = write_file(&dir, "clipboard", "");
    let command = |program: &str| serde_json::json!({ "command": program, "args": [clipboard] });
    let provider: ClipboardProvider = serde_json::from_value(serde_json::json!({
        "custom": { "yank": command("cat"), "paste": command("tee") }
    }))
    .unwrap();
    let mut app = builder()
        .with_config(config(|config| config.editor.clipboard_provider = provider))
        .with_input_text("#[foo|]#\n")
        .build()
        .unwrap();
    press(&mut app, "\"+y").await;
    assert_eq!(read(&clipboard), "foo");

    // Another program copies something.
    std::fs::write(&clipboard, "barfoo").unwrap();
    press(&mut app, "\"+R").await;
    assert_eq!(text(&app), "barfoo\n");
    // BUG: the clipboard has "foobar".
    std::fs::write(&clipboard, "foobar").unwrap();
    press(&mut app, "\"+R").await;
    assert_eq!(text(&app), "foo\n");
}

/// DOCUMENT-03
#[tokio::test(flavor = "multi_thread")]
async fn primary_register_loses_the_yank_without_a_primary_clipboard() {
    // The macOS provider starts no process for `*`, so this does not touch a real clipboard.
    for (provider, keys, expected) in [
        (ClipboardProvider::None, "\"*p", "foofoo\n"),
        (ClipboardProvider::None, "\"*R", "foo\n"),
        // BUG: pasting does nothing, and replacing deletes the text.
        (ClipboardProvider::Pasteboard, "\"*p", "foo\n"),
        (ClipboardProvider::Pasteboard, "\"*R", "\n"),
    ] {
        let mut app = builder()
            .with_config(config(|config| config.editor.clipboard_provider = provider))
            .with_input_text("#[foo|]#\n")
            .build()
            .unwrap();
        press(&mut app, "\"*y").await;
        assert_eq!(status(&app), "yanked 1 selection to register *");
        press(&mut app, keys).await;
        assert_eq!(text(&app), expected);
    }
}

// -- Paths and settings

/// DOCUMENT-10
#[tokio::test(flavor = "multi_thread")]
async fn renaming_a_directory_leaves_open_files_on_the_old_path() {
    let (_guard, dir) = temp_dir();
    let old = dir.join("old");
    std::fs::create_dir(&old).unwrap();
    let path = write_file(&old, "a.txt", "a\n");
    let mut app = open(&path);

    // What a language server sends to rename a package.
    let url = |path: &Path| lsp::Url::from_file_path(path).unwrap();
    let rename = lsp::RenameFile {
        old_uri: url(&old),
        new_uri: url(&dir.join("new")),
        options: None,
        annotation_id: None,
    };
    let edit = lsp::WorkspaceEdit {
        document_changes: Some(lsp::DocumentChanges::Operations(vec![
            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(rename)),
        ])),
        ..Default::default()
    };
    app.editor
        .apply_workspace_edit(OffsetEncoding::Utf8, &edit)
        .unwrap();
    assert!(!old.exists());

    // BUG: the buffer should be `new/a.txt`.
    assert_eq!(doc!(app.editor).path(), Some(path.as_path()));
    press_until(&mut app, "ix<esc>:w<ret>", "use :w! to create it").await;
    // Following the advice makes a second copy.
    press_until(&mut app, ":w!<ret>", "written").await;
    assert_eq!(read(&path), "xa\n");
    assert_eq!(read(&dir.join("new/a.txt")), "a\n");
}

/// DOCUMENT-12
#[tokio::test(flavor = "multi_thread")]
async fn language_set_by_hand_is_detected_again() {
    let (_guard, dir) = temp_dir();
    let language = |app: &Application| doc!(app.editor).language_name().map(str::to_owned);

    let mut app = builder().build().unwrap();
    press(&mut app, "ix<esc>:set-language rust<ret>").await;
    assert_eq!(language(&app).as_deref(), Some("rust"));
    // BUG: saving under a name that says nothing about the language drops it.
    let path = dir.join("noext");
    press_until(&mut app, &format!(":w {}<ret>", path.display()), "written").await;
    assert_eq!(doc!(app.editor).path(), Some(path.as_path()));
    assert_eq!(language(&app), None);

    // BUG: so does reloading the config.
    press(&mut app, ":set-language rust<ret>").await;
    assert_eq!(language(&app).as_deref(), Some("rust"));
    press_until(&mut app, ":config-reload<ret>", "Config refreshed").await;
    assert_eq!(language(&app), None);
}

/// DOCUMENT-12
#[tokio::test(flavor = "multi_thread")]
async fn indent_style_set_by_hand_is_detected_again() {
    let (_guard, dir) = temp_dir();
    let path = write_file(&dir, "a.rs", "{\n\ta\n}\n");
    let mut app = builder()
        .with_file(&path, None)
        .with_lang_loader(formatter("cat"))
        .build()
        .unwrap();
    let indent = |app: &Application| doc!(app.editor).indent_style;
    let set = ":indent-style 7<ret>";
    assert_eq!(indent(&app), IndentStyle::Tabs);

    // BUG: each of these drops the style, even though the formatter changes nothing.
    let save_as = format!(":w {}<ret>", dir.join("b.rs").display());
    for keys in [":reload<ret>", ":w<ret>", &save_as] {
        press(&mut app, set).await;
        assert_eq!(indent(&app), IndentStyle::Spaces(7));
        press(&mut app, keys).await;
        run_until(&mut app, keys, |app| indent(app) == IndentStyle::Tabs).await;
    }
}

/// DOCUMENT-20
#[tokio::test(flavor = "multi_thread")]
async fn config_reload_applies_half_of_a_changed_editorconfig() {
    let (_guard, dir) = temp_dir();
    let path = write_file(&dir, "a.txt", "#\n");
    let editorconfig =
        |size| format!("root = true\n[*]\nindent_style = space\nindent_size = {size}\n");
    write_file(&dir, ".editorconfig", &editorconfig(2));
    let mut app = open(&path);
    assert_eq!(doc!(app.editor).tab_width(), 2);

    write_file(&dir, ".editorconfig", &editorconfig(6));
    press_until(&mut app, ":config-reload<ret>", "Config refreshed").await;
    assert_eq!(doc!(app.editor).tab_width(), 6);
    // BUG: `>` still indents by 2.
    press(&mut app, "<gt>").await;
    assert_eq!(text(&app), "  #\n");
}

/// DOCUMENT-13
#[tokio::test(flavor = "multi_thread")]
async fn save_as_keeps_the_diff_base_of_the_old_file() {
    let (_guard, dir) = temp_dir();
    let tracked = write_file(&dir, "a", "tracked\n");
    LazyLock::force(&ISOLATED_DIRS);
    for args in [
        &["init"][..],
        &["add", "a"],
        &["-c", "user.name=x", "-c", "user.email=x", "commit", "-mx"],
    ] {
        let output = Command::new("git").current_dir(&dir).args(args).output();
        assert!(output.unwrap().status.success());
    }
    let base = |app: &Application| {
        let handle = doc!(app.editor).diff_handle()?;
        Some(handle.load().diff_base().to_string())
    };

    let mut app = open(&tracked);
    run_until(&mut app, "the diff", |app| {
        base(app).as_deref() == Some("tracked\n")
    })
    .await;
    let new = dir.join("b");
    press_until(&mut app, &format!(":w {}<ret>", new.display()), "written").await;
    assert_eq!(doc!(app.editor).path(), Some(new.as_path()));
    // BUG: the new file is not in git, but it is compared with the other file.
    assert_eq!(base(&app).as_deref(), Some("tracked\n"));
    press(&mut app, ":reload<ret>").await;
    assert_eq!(base(&app), None);
    drop(app);

    // BUG: the other way round there is no diff.
    let mut app = builder().build().unwrap();
    press_until(
        &mut app,
        &format!("inew<esc>:w! {}<ret>", tracked.display()),
        "written",
    )
    .await;
    assert_eq!(doc!(app.editor).path(), Some(tracked.as_path()));
    assert!(doc!(app.editor).diff_handle().is_none());
    press(&mut app, ":reload<ret>").await;
    assert!(doc!(app.editor).diff_handle().is_some());
}

// -- Stdin

/// DOCUMENT-17
#[tokio::test(flavor = "multi_thread")]
async fn text_from_stdin_is_damaged_and_saved_without_a_warning() {
    const NAME: &str = "text_from_stdin_is_damaged_and_saved_without_a_warning";
    const OUTPUT: &str = "ASSUMPTIONS_DOCUMENT_OUTPUT";

    let Some(output) = std::env::var_os(OUTPUT) else {
        // Run this test again in a process with its own stdin.
        let (_guard, dir) = temp_dir();
        let mut latin1 = b"a\n".repeat(8192);
        latin1.extend(b"caf\xe9\n");
        let input = dir.join("latin1");
        std::fs::write(&input, latin1).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(OUTPUT, dir.join("saved"))
            .stdin(Stdio::from(std::fs::File::open(&input).unwrap()))
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{log}");
        // BUG: the last character is lost, although `:w` did not complain.
        assert!(read(&dir.join("saved")).ends_with("\ncaf\u{fffd}\n"));

        // Opening the same file works.
        assert!(text(&open(&input)).ends_with("\ncaf\u{e9}\n"));
        return;
    };

    let mut app = builder().build().unwrap();
    app.editor.new_file_from_stdin(Action::Replace).unwrap();
    press_until(
        &mut app,
        &format!(":w {}<ret>", output.to_str().unwrap()),
        "written",
    )
    .await;
}

/// DOCUMENT-17
#[tokio::test(flavor = "multi_thread")]
async fn reading_a_file_with_another_encoding_damages_it_silently() {
    let (_guard, dir) = temp_dir();
    let latin1 = dir.join("latin1");
    std::fs::write(&latin1, b"caf\xe9\n").unwrap();
    let path = write_file(&dir, "a.txt", "");
    let mut app = open(&path);
    press(&mut app, &format!(":read {}<ret>", latin1.display())).await;
    assert!(!app.editor.is_err());
    press_until(&mut app, ":w<ret>", "written").await;
    // BUG: the character is lost without a message.
    assert_eq!(read(&path), "caf\u{fffd}\n");
}

// -- Views

/// DOCUMENT-16
#[tokio::test(flavor = "multi_thread")]
async fn last_modified_file_does_nothing_after_that_buffer_was_closed() {
    let (_guard, dir) = temp_dir();
    let [a, b, c] = ["a", "b", "c"].map(|name| write_file(&dir, name, name));
    let open_keys = |path: &Path| format!(":o {}<ret>", path.display());
    let close_keys = |path: &Path| format!(":bc {}<ret>", path.display());

    // Edit a, then b, then look at c.
    let mut app = open(&a);
    press(&mut app, &format!("ix<esc>:w<ret>{}", open_keys(&b))).await;
    press(&mut app, &format!("ix<esc>:w<ret>{}", open_keys(&c))).await;
    press(&mut app, "gm").await;
    assert_eq!(doc!(app.editor).path(), Some(b.as_path()));
    press(&mut app, &open_keys(&c)).await;

    press(&mut app, &close_keys(&b)).await;
    assert!(app.editor.document_by_path(&b).is_none());
    app.editor.clear_status();
    // BUG: this should go to a, or at least say why it does not.
    press(&mut app, "gm").await;
    assert_eq!(doc!(app.editor).path(), Some(c.as_path()));
    assert!(app.editor.document_by_path(&a).is_some());
    assert!(app.editor.get_status().is_none());
}

/// DOCUMENT-21
#[tokio::test(flavor = "multi_thread")]
async fn jumping_in_an_unfocused_view_changes_the_focused_document() {
    let (_guard, dir) = temp_dir();
    let a = write_file(&dir, "a", "one\ntwo\nthree\n");
    let b = write_file(&dir, "b", "same length..\n");
    let short = write_file(&dir, "short", "s\n");
    let mut app = open(&a);
    let view_a = app.editor.tree.focus;
    let doc_a = doc!(app.editor).id();
    let (first, second) = (Selection::single(4, 5), Selection::single(8, 9));
    // Saves a jump to `first` and moves on to `second`.
    let leave_a_jump = |app: &mut Application| {
        let (view, doc) = current!(app.editor);
        doc.set_selection(view_a, first.clone());
        view.push_jump(doc);
        doc.set_selection(view_a, second.clone());
    };

    leave_a_jump(&mut app);
    app.editor.jump_backward(view_a, 1);
    assert_eq!(doc!(app.editor).selection(view_a), &first);

    leave_a_jump(&mut app);
    let doc_b = app.editor.open(&b, Action::VerticalSplit).unwrap();
    assert_ne!(app.editor.tree.focus, view_a);
    app.editor.jump_backward(view_a, 1);
    // The view did not move, and b now has a selection for a view that does not show it.
    let selections = |doc| app.editor.document(doc).unwrap().selections();
    assert_eq!(selections(doc_a)[&view_a], second);
    assert!(selections(doc_b).contains_key(&view_a));

    // If the focused document is shorter, it crashes.
    app.editor.focus(view_a);
    leave_a_jump(&mut app);
    app.editor.open(&short, Action::VerticalSplit).unwrap();
    let jump = AssertUnwindSafe(|| app.editor.jump_backward(view_a, 1));
    assert!(catch_unwind(jump).is_err());
}

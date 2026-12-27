//! Pins the hidden assumptions listed in `docs/assumptions/ui.md`.
//!
//! A test marked `BUG` asserts behaviour that is wrong today. When you fix the bug, update the test and the doc.
#![cfg(all(feature = "integration", unix))]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

use helix_core::Rope;
use helix_loader::workspace_trust::{self, ImplicitTrustLevel, TrustQuery};
use helix_term::{
    application::Application,
    compositor::{Component, Compositor, Context},
    config::Config,
    events::OnModeSwitch,
    job::{self, Jobs},
    keymap::KeyTrie,
    ui::{
        self, menu, overlay::overlaid, Markdown, Menu, Picker, PickerColumn, Popup, Prompt,
        PromptEvent, Select, Text,
    },
};
use helix_view::{
    current_ref, doc,
    document::Mode,
    editor::{Action, CompleteAction, PopupBorderConfig},
    events::DocumentDidChange,
    graphics::Rect,
    input::parse_macro,
    Editor,
};
use termina::event::{Event, KeyEvent, Modifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::unbounded_channel;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tui::buffer::Buffer;

use helpers::{test_config, AppBuilder};

/// Long enough for anything that is going to happen. Only reached when a test fails.
const PATIENCE: Duration = Duration::from_secs(20);

/// Keeps the tests away from the user's config and workspace trust grants, and from this repo.
static ISOLATED_DIRS: LazyLock<PathBuf> = LazyLock::new(|| {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("assumptions_ui");
    let _ = std::fs::remove_dir_all(&root);
    for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"] {
        let dir = root.join(var);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(var, dir);
    }
    let config = root.join("config.toml");
    // Loaded when a workspace is trusted. Must not start a real language server.
    let settings = "[editor]\nlsp.enable = false\nword-completion.enable = false\n";
    std::fs::write(&config, settings).unwrap();
    helix_loader::initialize_config_file(Some(config));
    let cwd = root.join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    helix_stdx::env::set_current_working_dir(&cwd).unwrap();
    cwd
});

fn builder(keys: &str) -> AppBuilder {
    LazyLock::force(&ISOLATED_DIRS);
    let mut config: Config = test_config();
    config.keys = toml::from_str::<HashMap<Mode, KeyTrie>>(keys).unwrap();
    AppBuilder::new().with_config(config)
}

fn app(keys: &str, text: &str) -> Application {
    builder(keys).with_input_text(text).build().unwrap()
}

fn open(file: &Path) -> Application {
    builder("").with_file(file, None).build().unwrap()
}

fn key_events(keys: &str) -> Vec<Event> {
    parse_macro(keys)
        .unwrap()
        .into_iter()
        .map(|key| Event::Key(KeyEvent::from(key)))
        .collect()
}

/// Queues all events at once, then runs the main loop until idle.
async fn send(app: &mut Application, events: Vec<Event>) {
    let (tx, rx) = unbounded_channel();
    for event in events {
        tx.send(Ok(event)).unwrap();
    }
    // The timer is off after it fired, and without it the loop does not become idle.
    app.editor.reset_idle_timer();
    let mut rx = UnboundedReceiverStream::new(rx);
    let running = tokio::time::timeout(PATIENCE, app.event_loop_until_idle(&mut rx)).await;
    assert!(running.expect("never idle"), "editor exited");
}

/// The keys arrive in one go, like fast typing or a macro.
async fn press(app: &mut Application, keys: &str) {
    send(app, key_events(keys)).await;
}

async fn paste(app: &mut Application, text: &str) {
    send(app, vec![Event::Paste(text.into())]).await;
}

async fn click(app: &mut Application, column: u16, row: u16) {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: Modifiers::NONE,
    };
    send(app, vec![Event::Mouse(event)]).await;
}

/// Runs `f` as a job on the main loop.
async fn on_main_loop<T: Send + 'static>(
    app: &mut Application,
    f: impl FnOnce(&mut Editor, &mut Compositor) -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    job::dispatch_blocking(move |editor, compositor| {
        let _ = tx.send(f(editor, compositor));
    });
    press(app, "").await;
    rx.recv().unwrap()
}

async fn has_layer<T: 'static>(app: &mut Application) -> bool {
    on_main_loop(app, |_, compositor| compositor.find::<T>().is_some()).await
}

async fn wait_for_layer<T: 'static>(app: &mut Application) {
    let start = Instant::now();
    while !has_layer::<T>(app).await {
        assert!(start.elapsed() < PATIENCE, "layer did not open");
    }
}

/// Runs the main loop until idle. False if it is still busy after a time in which it could have
/// become idle many times.
async fn becomes_idle(app: &mut Application) -> bool {
    let (_tx, rx) = unbounded_channel();
    app.editor.reset_idle_timer();
    let mut rx = UnboundedReceiverStream::new(rx);
    tokio::time::timeout(Duration::from_secs(4), app.event_loop_until_idle(&mut rx))
        .await
        .is_ok()
}

fn text(app: &Application) -> String {
    doc!(app.editor).text().to_string()
}

fn selected(app: &Application) -> String {
    let (view, doc) = current_ref!(app.editor);
    let text = doc.text().slice(..);
    doc.selection(view.id).primary().fragment(text).into_owned()
}

fn file_name(app: &Application) -> String {
    let path = doc!(app.editor).path().unwrap();
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// `doc.rs` contains `./al`, for which path completion offers `./alpha.rs`.
fn completion_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.rs"), "").unwrap();
    let file = dir.path().join("doc.rs");
    std::fs::write(&file, "./al\n").unwrap();
    (dir, file)
}

const OPEN_COMPLETION: &str = "4li<C-x>";

fn dir_with(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for file in files {
        std::fs::write(dir.path().join(file), format!("{file}\n")).unwrap();
    }
    dir
}

struct Item(&'static str);

impl menu::Item for Item {
    type Data = ();

    fn format(&self, _data: &Self::Data) -> menu::Row<'_> {
        self.0.into()
    }
}

/// Runs `f` with a compositor that has no `EditorView` in it.
fn with_compositor(f: impl FnOnce(&mut Compositor, &mut Context)) {
    let mut app = app("", "#[a|]#\n");
    let mut compositor = Compositor::new(Rect::new(0, 0, 80, 40));
    let mut cx = Context {
        editor: &mut app.editor,
        scroll: None,
        jobs: &mut Jobs::new(),
    };
    f(&mut compositor, &mut cx);
}

/// Returns whether a layer consumed the key.
fn press_in(compositor: &mut Compositor, cx: &mut Context, key: &str) -> bool {
    let key = key.parse().unwrap();
    compositor.handle_event(&helix_view::input::Event::Key(key), cx)
}

// UI-01
#[tokio::test(flavor = "multi_thread")]
async fn pasting_accepts_a_previewed_completion() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);

    // Replay the changes that are sent to language servers. `None` once they stop applying.
    let server_text = Arc::new(Mutex::new(Some(Rope::from("./al\n"))));
    let replayed = server_text.clone();
    let path = doc!(app.editor).path().unwrap().to_owned();
    helix_event::register_hook!(move |event: &mut DocumentDidChange<'_>| {
        if !event.ghost_transaction && event.doc.path() == Some(&path) {
            let mut text = replayed.lock().unwrap();
            *text = text
                .take()
                .and_then(|mut text| event.changes.apply(&mut text).then_some(text));
        }
        Ok(())
    });

    press(&mut app, OPEN_COMPLETION).await;
    press(&mut app, "<C-n>").await;
    assert_eq!(text(&app), "./alpha.rs\n");
    assert_eq!(*server_text.lock().unwrap(), Some(Rope::from("./al\n")));

    paste(&mut app, "ZZ").await;
    assert_eq!(text(&app), "./alpha.rsZZ\n");
    press(&mut app, "q").await;
    assert_eq!(text(&app), "./alpha.rsZZq\n");
    assert_eq!(
        *server_text.lock().unwrap(),
        Some(Rope::from("./alpha.rsZZq\n"))
    );
}

// UI-01
#[tokio::test(flavor = "multi_thread")]
async fn pasting_closes_a_completion_menu_without_a_preview() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);
    press(&mut app, OPEN_COMPLETION).await;
    assert!(app.editor.last_completion.is_some());
    paste(&mut app, " ZZ").await;
    assert!(app.editor.last_completion.is_none());
    assert_eq!(text(&app), "./al ZZ\n");
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn enter_in_a_completion_menu_types_a_newline() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);
    press(&mut app, OPEN_COMPLETION).await;
    assert!(app.editor.last_completion.is_some());
    press(&mut app, "<ret>").await;
    assert_eq!(text(&app), "./al\n\n");
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn enter_accepts_a_previewed_completion_and_types_a_newline() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);
    press(&mut app, OPEN_COMPLETION).await;
    press(&mut app, "<C-n><ret>").await;
    assert_eq!(text(&app), "./alpha.rs\n\n");
}

// UI-02
#[tokio::test(flavor = "multi_thread")]
async fn closing_a_prompt_below_a_popup_closes_the_popup_instead() {
    with_compositor(|compositor, cx| {
        let runs = Rc::new(RefCell::new(Vec::new()));
        let log = runs.clone();
        let prompt = Prompt::new(
            ":".into(),
            None,
            ui::completers::none,
            move |_, input, event| {
                if event == PromptEvent::Validate {
                    log.borrow_mut().push(input.to_string());
                }
            },
        );
        compositor.push(Box::new(prompt));
        compositor.push(Box::new(Popup::new("shell", Text::new("output".into()))));

        press_in(compositor, cx, "a");
        press_in(compositor, cx, "ret");
        // BUG: the command ran, but its prompt is still open.
        assert_eq!(*runs.borrow(), ["a"]);
        assert!(compositor.find::<Prompt>().is_some());
        assert!(compositor.find::<Popup<Text>>().is_none());

        press_in(compositor, cx, "ret");
        assert_eq!(*runs.borrow(), ["a", "a"]);
        assert!(compositor.find::<Prompt>().is_none());
    });
}

// UI-02
#[tokio::test(flavor = "multi_thread")]
async fn output_of_a_shell_command_keeps_the_next_prompt_open() {
    let mut app = app("", "#[f|]#oo\n");
    press(&mut app, ":sh echo hi<ret>:set-register x ").await;
    wait_for_layer::<Popup<Markdown>>(&mut app).await;
    press(&mut app, "1<ret>").await;
    let value = app.editor.registers.first('x', &app.editor).unwrap();
    assert_eq!(value, "1");
    // BUG: the command ran, so `d` should delete a character.
    press(&mut app, "d").await;
    assert_eq!(text(&app), "foo\n");
    assert!(has_layer::<Prompt>(&mut app).await);
}

// UI-03
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_that_is_removed_does_not_undo_its_preview() {
    let dir = dir_with(&["a.rs", "b.rs"]);
    let mut app = open(&dir.path().join("a.rs"));
    let other = dir.path().join("b.rs");
    let other = app.editor.open(&other, Action::Load).unwrap();

    press(&mut app, "/rs").await;
    assert_eq!(selected(&app), "rs");
    press(&mut app, "<esc>").await;
    assert_eq!(selected(&app), "a");

    press(&mut app, "/rs").await;
    // What a late answer of a language server does, for example.
    on_main_loop(&mut app, move |editor, _| {
        editor.switch(other, Action::Replace)
    })
    .await;
    assert!(!has_layer::<Prompt>(&mut app).await);
    press(&mut app, "ga").await;
    assert_eq!(file_name(&app), "a.rs");
    // BUG: the search was never confirmed.
    assert_eq!(selected(&app), "rs");
}

// UI-04
#[tokio::test(flavor = "multi_thread")]
async fn keys_typed_right_after_an_explorer_key_go_to_the_explorer() {
    let dir = dir_with(&["doc.rs", "yes.rs"]);
    let doc = dir.path().join("doc.rs");

    let mut app = open(&doc);
    press(&mut app, "<space>.").await;
    // BUG: this should answer the question whether to delete `doc.rs`.
    press(&mut app, "<C-x>y<ret>").await;
    assert_eq!(file_name(&app), "yes.rs");
    assert!(doc.exists());
}

// UI-04
#[tokio::test(flavor = "multi_thread")]
async fn explorer_deletes_a_file_if_the_answer_comes_later() {
    let dir = dir_with(&["doc.rs", "yes.rs"]);
    let doc = dir.path().join("doc.rs");
    let mut app = open(&doc);
    press(&mut app, "<space>.").await;
    press(&mut app, "<C-x>").await;
    press(&mut app, "y<ret>").await;
    assert!(!doc.exists());
}

// UI-05
#[tokio::test(flavor = "multi_thread")]
async fn control_and_alt_keys_without_a_binding_type_nothing() {
    // The keys of menus and popups, with nothing open.
    let mut scratch = app("", "#[a|]#\n");
    press(&mut scratch, "i<C-y><C-n><C-p><C-f><C-b><A-z>").await;
    assert_eq!(text(&scratch), "a\n");
    // Windows terminals send AltGr as Ctrl and Alt.
    press(&mut scratch, "x<C-A-@>").await;
    assert_eq!(text(&scratch), "x@a\n");
}

// UI-05
#[tokio::test(flavor = "multi_thread")]
async fn accepting_a_completion_without_a_highlighted_item_types_nothing() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);
    press(&mut app, OPEN_COMPLETION).await;
    assert!(app.editor.last_completion.is_some());
    press(&mut app, "<C-y>").await;
    // no item is highlighted until <C-n>
    assert_eq!(text(&app), "./al\n");
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_key_cancels_a_select_dialog_and_reaches_the_layer_below() {
    with_compositor(|compositor, cx| {
        for (key, event, consumed) in [
            ("ret", PromptEvent::Validate, true),
            ("x", PromptEvent::Abort, false),
            ("C-y", PromptEvent::Validate, true),
        ] {
            let events = Rc::new(RefCell::new(Vec::new()));
            let log = events.clone();
            let select = Select::new("question", [Item("yes")], (), move |_, item: &Item, e| {
                log.borrow_mut().push((item.0, e))
            });
            compositor.push(Box::new(select));
            assert_eq!(press_in(compositor, cx, key), consumed, "{key}");
            assert!(*events.borrow() == [("yes", event)], "{key}");
            assert_eq!(compositor.layer_count(), 0, "{key}");
        }
    });
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn enter_runs_the_highlighted_item_of_a_popup_menu() {
    with_compositor(|compositor, cx| {
        // built like the code action menu
        for (key, runs) in [("ret", true), ("C-y", true), ("x", false)] {
            let ran = Rc::new(RefCell::new(false));
            let log = ran.clone();
            let mut menu = Menu::new(vec![Item("fix")], (), move |_, _, event| {
                *log.borrow_mut() |= event == PromptEvent::Validate
            });
            menu.move_down();
            compositor.push(Box::new(Popup::new("code-action", menu).auto_close(true)));
            assert_eq!(press_in(compositor, cx, key), runs, "{key}");
            assert_eq!(*ran.borrow(), runs, "{key}");
            assert_eq!(compositor.layer_count(), 0, "{key}");
        }
    });
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn tab_moves_through_dialogs_and_code_actions() {
    with_compositor(|compositor, cx| {
        for (keys, expected) in [
            (&["tab"][..], "two"),
            (&["tab", "tab"], "three"),
            (&["tab", "tab", "tab"], "one"),
            (&["S-tab"], "three"),
            (&["tab", "S-tab"], "one"),
        ] {
            for dialog in [true, false] {
                let accepted = Rc::new(RefCell::new(None));
                let log = accepted.clone();
                let items = [Item("one"), Item("two"), Item("three")];
                if dialog {
                    let select = Select::new("?", items, (), move |_, item: &Item, event| {
                        if event == PromptEvent::Validate {
                            *log.borrow_mut() = Some(item.0);
                        }
                    });
                    compositor.push(Box::new(select));
                } else {
                    // built like the code action menu
                    let mut menu =
                        Menu::new(items.into(), (), move |_, item: Option<&Item>, event| {
                            if event == PromptEvent::Validate {
                                *log.borrow_mut() = item.map(|item| item.0);
                            }
                        });
                    menu.move_down();
                    compositor.push(Box::new(Popup::new("code-action", menu).auto_close(true)));
                }
                for key in keys {
                    assert!(press_in(compositor, cx, key), "{keys:?}");
                    assert_eq!(compositor.layer_count(), 1, "{keys:?}");
                }
                assert!(press_in(compositor, cx, "ret"), "{keys:?}");
                assert_eq!(*accepted.borrow(), Some(expected), "{keys:?}");
                assert_eq!(compositor.layer_count(), 0, "{keys:?}");
            }
        }
    });
}

/// A directory that is not trusted, with a file in it.
fn untrusted_workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::create_dir(dir.path().join(".helix")).unwrap();
    std::fs::write(dir.path().join(".helix/config.toml"), "").unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(dir.path().join(file), "text\n").unwrap();
    }
    let path = dir.path().canonicalize().unwrap();
    (dir, path)
}

fn is_trusted(app: &Application) -> bool {
    let root = doc!(app.editor).workspace_root();
    let trust = &app.editor.workspace_trust;
    trust.query(root, TrustQuery::Git).is_trusted()
}

async fn open_untrusted(app: &mut Application, dir: &Path) {
    app.editor
        .workspace_trust
        .set_config(workspace_trust::Config {
            level: ImplicitTrustLevel::None,
            ..Default::default()
        });
    press(app, &format!(":open {}<ret>", dir.join("a.txt").display())).await;
    assert!(!is_trusted(app));
    let dialogs = on_main_loop(app, |_, compositor| compositor.layer_count() - 1).await;
    assert_eq!(dialogs, 1);
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn enter_accepts_the_workspace_trust_prompt() {
    let (_dir, path) = untrusted_workspace();
    let mut app = app("", "#[|]#\n");
    open_untrusted(&mut app, &path).await;
    // "Trust" is highlighted
    press(&mut app, "<ret>").await;
    assert!(is_trusted(&app));
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_key_declines_the_workspace_trust_prompt_for_the_session() {
    let (_dir, path) = untrusted_workspace();
    let mut app = app("", "#[|]#\n");
    open_untrusted(&mut app, &path).await;
    press(&mut app, "x").await;
    assert!(!is_trusted(&app));
    assert!(app.editor.get_status().is_none());

    press(
        &mut app,
        &format!(":open {}<ret>", path.join("b.txt").display()),
    )
    .await;
    assert_eq!(file_name(&app), "b.txt");
    let layers = on_main_loop(&mut app, |_, compositor| compositor.layer_count()).await;
    assert_eq!(layers, 1, "asked again");
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn tab_keeps_the_workspace_trust_prompt_open() {
    let (_dir, path) = untrusted_workspace();
    let mut app = app("", "#[|]#\n");
    open_untrusted(&mut app, &path).await;
    press(&mut app, "<tab><S-tab>").await;
    let layers = on_main_loop(&mut app, |_, compositor| compositor.layer_count()).await;
    assert_eq!(layers, 2);
    press(&mut app, "<ret>").await;
    assert!(is_trusted(&app));
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_y_accepts_the_workspace_trust_prompt() {
    let (_dir, path) = untrusted_workspace();
    let mut app = app("", "#[|]#\n");
    open_untrusted(&mut app, &path).await;
    press(&mut app, "<C-y>").await;
    assert!(is_trusted(&app));
}

// UI-06
#[tokio::test(flavor = "multi_thread")]
async fn enter_in_a_dialog_does_not_reach_insert_mode() {
    let mut app = app("", "#[a|]#\n");
    press(&mut app, "i").await;
    on_main_loop(&mut app, |_, compositor| {
        compositor.push(Box::new(Select::new("?", [Item("yes")], (), |_, _, _| ())))
    })
    .await;
    press(&mut app, "<ret>").await;
    assert_eq!(text(&app), "a\n");
}

// UI-08
#[tokio::test(flavor = "multi_thread")]
async fn repeating_an_inserted_register_waits_for_a_key() {
    let mut app = app("", "#[foo|]# bar\n");
    press(&mut app, "yi<C-r>\"X<esc>").await;
    assert_eq!(text(&app), "fooXfoo bar\n");
    // BUG: should insert "fooX" again.
    press(&mut app, ".").await;
    let repeated = text(&app);
    assert_eq!(repeated, "fooXXfoo bar\n");
    // BUG: `d` is taken as the name of a register.
    press(&mut app, "d").await;
    assert_eq!(text(&app), repeated);
    press(&mut app, "d").await;
    assert_ne!(text(&app), repeated);
}

// UI-08
#[tokio::test(flavor = "multi_thread")]
async fn repeating_an_insert_leaves_out_pasted_text() {
    let mut app = app("", "#[f|]#oo\n");
    press(&mut app, "ia").await;
    paste(&mut app, "PASTED").await;
    press(&mut app, "b<esc>").await;
    assert_eq!(text(&app), "aPASTEDbfoo\n");
    // BUG: should insert "aPASTEDb" again.
    press(&mut app, "gh.").await;
    assert_eq!(text(&app), "abaPASTEDbfoo\n");
}

// UI-18
#[tokio::test(flavor = "multi_thread")]
async fn repeating_a_key_sequence_runs_only_the_command_that_entered_insert_mode() {
    let keys = "normal.C = ['extend_to_line_end', 'change_selection']";
    let mut app = app(keys, "#[a|]#aa bbb\nccc ddd\n");
    press(&mut app, "CX<esc>").await;
    assert_eq!(text(&app), "X\nccc ddd\n");
    // BUG: should replace the whole second line.
    press(&mut app, "jgh.").await;
    assert_eq!(text(&app), "X\nXcc ddd\n");
}

const JK: &str = "insert.j = { k = 'normal_mode' }";

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_control_key_after_a_pending_insert_mapping_runs_its_command() {
    let mut app = app(JK, "abc #[d|]#ef\n");
    press(&mut app, "ij<C-w>").await;
    // deletes the word before the cursor, which is the `j`
    assert_eq!(text(&app), "abc def\n");
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn escape_after_a_pending_insert_mapping_leaves_insert_mode() {
    let mut app = app(JK, "#[a|]#\n");
    press(&mut app, "ij<esc>").await;
    assert_eq!(text(&app), "ja\n");
    assert_eq!(app.editor.mode(), Mode::Normal);
    press(&mut app, "gh.").await;
    assert_eq!(text(&app), "jja\n");
    assert_eq!(app.editor.mode(), Mode::Normal);
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_insert_mapping_still_works_after_pending_keys() {
    let mut app = app(JK, "#[a|]#\n");
    press(&mut app, "ijjk").await;
    assert_eq!(text(&app), "ja\n");
    assert_eq!(app.editor.mode(), Mode::Normal);
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_key_sequence_after_a_pending_insert_mapping_runs() {
    let keys = format!("{JK}\ninsert.F2 = ['insert_newline', 'normal_mode']");
    let mut app = app(&keys, "#[a|]#\n");
    press(&mut app, "ij<F2>").await;
    assert_eq!(text(&app), "j\na\n");
    assert_eq!(app.editor.mode(), Mode::Normal);
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn several_pending_insert_keys_are_all_typed() {
    // After `jj`, both keys are pending, and the second one can start the mapping again.
    let mut app = app("insert.j.j.x = 'normal_mode'", "#[a|]#\n");
    press(&mut app, "ijjb").await;
    assert_eq!(text(&app), "jjba\n");
    press(&mut app, "jj").await;
    paste(&mut app, "Z").await;
    assert_eq!(text(&app), "jjbjjZa\n");
    press(&mut app, "jjjx").await;
    assert_eq!(text(&app), "jjbjjZja\n");
    assert_eq!(app.editor.mode(), Mode::Normal);
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_pending_key_is_typed_before_the_completion_menu_takes_a_key() {
    let (_dir, file) = completion_dir();
    let mut app = builder(JK).with_file(&file, None).build().unwrap();
    press(&mut app, OPEN_COMPLETION).await;
    press(&mut app, "j").await;
    // nothing starts with "alj", so typing the `j` closes the menu
    press(&mut app, "<C-n>").await;
    assert_eq!(text(&app), "./alj\n");
    assert!(app.editor.last_completion.is_none());
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_pending_key_filters_the_completion_menu() {
    let dir = dir_with(&["alpha.rs", "aljx.rs"]);
    let file = dir.path().join("doc.rs");
    std::fs::write(&file, "./al\n./al\n").unwrap();
    let mut app = builder(JK).with_file(&file, None).build().unwrap();
    press(&mut app, OPEN_COMPLETION).await;
    press(&mut app, "j").await;
    press(&mut app, "<C-n><C-y>;<esc>").await;
    assert_eq!(text(&app), "./aljx.rs;\n./al\n");
    press(&mut app, "jgh4l.").await;
    assert_eq!(text(&app), "./aljx.rs;\n./aljx.rs;\n");
}

// UI-09
#[tokio::test(flavor = "multi_thread")]
async fn a_special_key_after_a_pending_insert_mapping_runs_with_events() {
    static SWITCHES: AtomicUsize = AtomicUsize::new(0);
    // Leaves insert mode with a key that has no letter, like Escape with other bindings.
    let keys = format!("{JK}\ninsert.F2 = 'normal_mode'");
    let mut app = app(&keys, "#[a|]#\n");
    app.editor
        .registers
        .write('t', vec!["marker".into()])
        .unwrap();
    helix_event::register_hook!(move |event: &mut OnModeSwitch<'_, '_>| {
        // hooks are global, ignore the other tests
        let marker = event.cx.editor.registers.first('t', event.cx.editor);
        if marker.as_deref() == Some("marker") && event.old_mode == Mode::Insert {
            SWITCHES.fetch_add(1, SeqCst);
        }
        Ok(())
    });
    press(&mut app, "i<F2>").await;
    assert_eq!(app.editor.mode(), Mode::Normal);
    assert_eq!(SWITCHES.load(SeqCst), 1);
    press(&mut app, "ij<F2>").await;
    assert_eq!(app.editor.mode(), Mode::Normal);
    assert_eq!(SWITCHES.load(SeqCst), 2);
}

// UI-10
#[tokio::test(flavor = "multi_thread")]
async fn a_picker_has_no_selection_before_it_is_drawn() {
    let dir = dir_with(&["one.rs", "two.rs"]);
    let mut app = builder("normal.Y = '@<space>btwo<ret>'")
        .with_file(dir.path().join("one.rs"), None)
        .build()
        .unwrap();
    app.editor
        .open(&dir.path().join("two.rs"), Action::Load)
        .unwrap();
    // BUG: should switch to two.rs, or at least say that it did not.
    press(&mut app, "Y").await;
    assert_eq!(file_name(&app), "one.rs");
    assert!(app.editor.get_status().is_none());
    let layers = on_main_loop(&mut app, |_, compositor| compositor.layer_count()).await;
    assert_eq!(layers, 1);

    press(&mut app, "<space>b").await;
    press(&mut app, "two").await;
    press(&mut app, "<ret>").await;
    assert_eq!(file_name(&app), "two.rs");
}

// UI-11
#[tokio::test(flavor = "multi_thread")]
async fn paging_does_nothing_in_a_replaced_explorer() {
    let names: Vec<_> = (0..60).map(|i| format!("f{i:02}.rs")).collect();
    let dir = dir_with(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let mut app = open(&dir.path().join("f00.rs"));

    press(&mut app, "<space>.").await;
    press(&mut app, "<C-d><ret>").await;
    assert_ne!(file_name(&app), "f00.rs");

    press(&mut app, ":open ").await;
    let first = dir.path().join("f00.rs");
    press(&mut app, &format!("{}<ret>", first.display())).await;
    press(&mut app, "<space>.").await;
    press(&mut app, "<C-g>").await;
    // BUG: should move down by a page, as above.
    press(&mut app, "<C-d><ret>").await;
    assert_eq!(file_name(&app), "f00.rs");
}

// UI-12
#[tokio::test(flavor = "multi_thread")]
async fn clicks_and_pastes_run_what_is_bound_to_null() {
    let mut app = app("normal.null = 'delete_char_forward'", "#[f|]#oo\n");
    // BUG: a click should only move the cursor.
    click(&mut app, 6, 0).await;
    assert_eq!(text(&app), "oo\n");
}

// UI-12
#[tokio::test(flavor = "multi_thread")]
async fn a_paste_or_click_keeps_a_pending_insert_key() {
    let mut app = app(JK, "#[a|]#\n");
    press(&mut app, "ij").await;
    paste(&mut app, "Z").await;
    press(&mut app, "<esc>").await;
    assert_eq!(text(&app), "jZa\n");
    press(&mut app, "ij").await;
    click(&mut app, 6, 0).await;
    assert_eq!(text(&app), "jZja\n");
}

/// An idle timeout that is much longer than the 150 ms after which previews are highlighted.
fn previewing(file: &Path) -> Application {
    LazyLock::force(&ISOLATED_DIRS);
    let mut config = test_config();
    config.editor.idle_timeout = Duration::from_millis(600);
    config.keys = Default::default();
    AppBuilder::new()
        .with_config(config)
        .with_file(file, None)
        .build()
        .unwrap()
}

/// Presses keys without waiting until the editor is idle.
async fn press_busy(app: &mut Application, keys: &str) {
    let (tx, rx) = unbounded_channel();
    for event in key_events(keys) {
        tx.send(Ok(event)).unwrap();
    }
    let mut rx = UnboundedReceiverStream::new(rx);
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        app.event_loop_until_idle(&mut rx),
    )
    .await;
}

// UI-13
#[tokio::test(flavor = "multi_thread")]
async fn previewing_a_file_without_a_language_redraws_forever() {
    let dir = dir_with(&["a.rs", "b.rs", "c.unknownext"]);
    let mut app = previewing(&dir.path().join("a.rs"));
    press(&mut app, "<space>.").await;
    // The first draw only loads the file. The loop starts when anything causes a second one.
    press_busy(&mut app, "<end>").await;
    assert!(becomes_idle(&mut app).await);
    press_busy(&mut app, "<end>").await;
    // BUG: nothing changes any more.
    assert!(!becomes_idle(&mut app).await);
    // `b.rs` can be highlighted
    press_busy(&mut app, "<C-p>").await;
    press_busy(&mut app, "<end><C-p>").await;
    assert!(becomes_idle(&mut app).await);
}

/// Enters `sub/` with `key`, then previews the file in it.
async fn preview_in_sub(key: &str) -> bool {
    let dir = dir_with(&["a.rs"]);
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/b.rs"), "fn b() {}\n").unwrap();
    let mut app = previewing(&dir.path().join("a.rs"));
    press(&mut app, "<space>.").await;
    press(&mut app, "<home><C-n>").await;
    press(&mut app, key).await;
    press_busy(&mut app, "<end>").await;
    becomes_idle(&mut app).await
}

// UI-14
#[tokio::test(flavor = "multi_thread")]
async fn a_single_explorer_highlights_its_preview() {
    assert!(preview_in_sub("<ret>").await);
}

// UI-14
#[tokio::test(flavor = "multi_thread")]
async fn the_upper_of_two_explorers_never_highlights_its_preview() {
    // BUG: Alt-Enter keeps the first explorer open, and only that one is found.
    assert!(!preview_in_sub("<A-ret>").await);
}

/// A picker that previews a file, like the one for debugger threads.
fn preview_picker(file: PathBuf) -> Picker<PathBuf, ()> {
    let column = PickerColumn::new("path", |path: &PathBuf, _: &()| {
        path.to_string_lossy().into_owned().into()
    });
    Picker::new([column], 0, [file], (), |_, _, _| ())
        .with_preview(|_, path| Some((path.as_path().into(), None)))
}

async fn preview_in(push: fn(&mut Compositor, Picker<PathBuf, ()>)) -> bool {
    let dir = dir_with(&["a.rs", "b.rs"]);
    let mut app = previewing(&dir.path().join("a.rs"));
    press(&mut app, "").await;
    let file = dir.path().join("b.rs");
    job::dispatch_blocking(move |_, compositor| push(compositor, preview_picker(file)));
    becomes_idle(&mut app).await
}

// UI-14
#[tokio::test(flavor = "multi_thread")]
async fn a_picker_in_an_overlay_highlights_its_preview() {
    assert!(preview_in(|compositor, picker| compositor.push(Box::new(overlaid(picker)))).await);
}

// UI-14
#[tokio::test(flavor = "multi_thread")]
async fn a_picker_without_an_overlay_never_highlights_its_preview() {
    assert!(!preview_in(|compositor, picker| compositor.push(Box::new(picker))).await);
}

// UI-15
#[tokio::test(flavor = "multi_thread")]
async fn renaming_to_a_bare_name_moves_the_file_to_the_working_directory() {
    let dir = dir_with(&["renamed.rs"]);
    let mut app = open(&dir.path().join("renamed.rs"));
    press(&mut app, "<space>.").await;
    press(&mut app, "<C-r>").await;
    press(&mut app, "<C-u>moved.rs<ret>").await;
    assert!(!dir.path().join("renamed.rs").exists());
    // BUG: should stay in its directory, where Ctrl-c creates new files.
    assert!(!dir.path().join("moved.rs").exists());
    assert!(ISOLATED_DIRS.join("moved.rs").exists());
}

// UI-15
#[tokio::test(flavor = "multi_thread")]
async fn a_new_file_is_created_in_the_directory_of_the_explorer() {
    let dir = dir_with(&["a.rs"]);
    let mut app = open(&dir.path().join("a.rs"));
    press(&mut app, "<space>.").await;
    press(&mut app, "<C-c>").await;
    press(&mut app, "new.rs<ret>").await;
    assert!(dir.path().join("new.rs").exists());
}

// UI-16
#[tokio::test(flavor = "multi_thread")]
async fn replaying_a_recording_skips_keys_that_are_bound_to_macros() {
    let mut app = app("normal.Z = '@x'", "#[o|]#ne\ntwo\nthree\n");
    // Select the line with a macro binding, delete it.
    press(&mut app, "Q").await;
    press(&mut app, "Zd").await;
    press(&mut app, "Q").await;
    assert_eq!(text(&app), "two\nthree\n");
    // BUG: should delete the next line, not one character.
    press(&mut app, "q").await;
    assert_eq!(text(&app), "wo\nthree\n");
}

// UI-19
#[tokio::test(flavor = "multi_thread")]
async fn some_accepted_key_bindings_never_run() {
    let keys = "[normal]\nS-space = 'delete_selection'\nC-S-1 = 'delete_selection'\n\
        '.' = 'delete_selection'\nC-1 = 'move_char_right'\n";
    let mut app = app(keys, "#[a|]#bc\n");
    // BUG: all three are accepted without a warning.
    press(&mut app, "<S-space><esc>").await;
    assert_eq!(text(&app), "abc\n");
    press(&mut app, ".").await;
    assert_eq!(text(&app), "abc\n");
    assert_eq!(selected(&app), "a");
    // Shift is ignored, so this runs the binding of C-1.
    press(&mut app, "<C-S-1>").await;
    assert_eq!(text(&app), "abc\n");
    assert_eq!(selected(&app), "b");
}

// UI-21
#[tokio::test(flavor = "multi_thread")]
async fn dialogs_with_the_same_id_stack_and_one_key_cancels_all() {
    with_compositor(|compositor, cx| {
        let cancelled = Rc::new(RefCell::new(Vec::new()));
        for name in ["first", "second"] {
            let log = cancelled.clone();
            let select = Select::new("?", [Item(name)], (), move |_, item: &Item, event| {
                assert!(event == PromptEvent::Abort);
                log.borrow_mut().push(item.0);
            });
            compositor.replace_or_push("dialog", select);
        }
        // BUG: the second should wait for its own answer.
        assert_eq!(compositor.layer_count(), 2);
        press_in(compositor, cx, "x");
        assert_eq!(*cancelled.borrow(), ["second", "first"]);
        assert_eq!(compositor.layer_count(), 0);
    });
}

// UI-22
#[tokio::test(flavor = "multi_thread")]
async fn popups_that_share_an_id_but_not_a_type_close_each_other() {
    with_compositor(|compositor, cx| {
        let text = Popup::new("hover", Text::new("lower".into()));
        compositor.replace_or_push("hover", text);
        let markdown = Markdown::new("upper".into(), cx.editor.syn_loader.clone());
        compositor.replace_or_push("hover", Popup::new("hover", markdown));
        assert_eq!(compositor.layer_count(), 2);

        press_in(compositor, cx, "esc");
        assert!(compositor.find::<Popup<Text>>().is_none());
        assert!(compositor.find::<Popup<Markdown>>().is_some());
    });
}

/// A component that only passes everything on to a menu.
struct Wrapped(Menu<Item>);

impl Component for Wrapped {
    fn render(&mut self, area: Rect, surface: &mut Buffer, cx: &mut Context) {
        self.0.render(area, surface, cx)
    }

    fn required_size(&mut self, viewport: (u16, u16)) -> Option<(u16, u16)> {
        self.0.required_size(viewport)
    }
}

// UI-25
#[tokio::test(flavor = "multi_thread")]
async fn a_popup_has_menu_borders_only_if_it_directly_holds_a_menu() {
    fn has_border(mut popup: impl Component, cx: &mut Context) -> bool {
        let area = Rect::new(0, 0, 60, 20);
        let mut surface = Buffer::empty(area);
        popup.render(area, &mut surface, cx);
        surface.content.iter().any(|cell| &*cell.symbol == "┌")
    }
    LazyLock::force(&ISOLATED_DIRS);
    let mut config = test_config();
    config.editor.popup_border = PopupBorderConfig::Menu;
    let mut app = AppBuilder::new().with_config(config).build().unwrap();
    let mut cx = Context {
        editor: &mut app.editor,
        scroll: None,
        jobs: &mut Jobs::new(),
    };
    let menu = || Menu::new(vec![Item("a"), Item("b")], (), |_, _, _| ());
    assert!(has_border(Popup::new("p", menu()), &mut cx));
    assert!(!has_border(Popup::new("p", Wrapped(menu())), &mut cx));
}

// UI-26
#[tokio::test(flavor = "multi_thread")]
async fn the_callback_of_the_completion_menu_is_not_run() {
    let (_dir, file) = completion_dir();
    let mut app = open(&file);
    press(&mut app, OPEN_COMPLETION).await;
    press(&mut app, "<C-n><C-y>").await;
    assert!(!matches!(
        app.editor.last_completion,
        Some(CompleteAction::Selected { .. })
    ));
    // The callback would remove the top layer, which is the editor itself.
    press(&mut app, ";").await;
    assert_eq!(text(&app), "./alpha.rs;\n");
    let layers = on_main_loop(&mut app, |_, compositor| compositor.layer_count()).await;
    assert_eq!(layers, 1);
}

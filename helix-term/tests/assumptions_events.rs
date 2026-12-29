//! Pins down hidden assumptions around events, async work and debugging.
//! Explained in `docs/assumptions/events.md`.
#![cfg(all(feature = "integration", not(windows)))]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use helix_core::syntax::config::DebugAdapterConfig;
use helix_dap::{registry::DebugAdapterId, Payload};
use helix_event::register_hook;
use helix_term::{
    application::Application,
    commands::{write_all_impl, WriteAllOptions},
    compositor::{self, Compositor},
    events::OnModeSwitch,
    job::{self, Callback, Job, Jobs},
    ui,
};
use helix_view::{
    current_ref, doc,
    document::Mode,
    editor::Breakpoint,
    events::{DocumentDidClose, DocumentDidOpen, DocumentFocusLost},
    Editor,
};
use serde_json::{json, Value};
use termina::event::{Event, KeyEvent, Modifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::mpsc::{unbounded_channel, UnboundedSender},
};
use tokio_stream::{wrappers::UnboundedReceiverStream, StreamExt};

use helpers::{test_config, test_syntax_loader, AppBuilder};

/// Long enough for anything that is going to happen. Only reached when a test fails.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long to watch something that must not finish.
const STUCK: Duration = Duration::from_millis(500);

fn key_events(keys: &str) -> Vec<Event> {
    helix_view::input::parse_macro(keys)
        .unwrap()
        .into_iter()
        .map(|key| Event::Key(KeyEvent::from(key)))
        .collect()
}

/// Queues all events, then runs the main loop until idle. Returns false if the editor exited.
async fn send(app: &mut Application, events: Vec<Event>) -> bool {
    let (tx, rx) = unbounded_channel();
    for event in events {
        tx.send(Ok(event)).unwrap();
    }
    // The timer is off after it fired, and without it the loop does not become idle.
    app.editor.reset_idle_timer();
    app.event_loop_until_idle(&mut UnboundedReceiverStream::new(rx))
        .await
}

async fn press(app: &mut Application, keys: &str) -> bool {
    send(app, key_events(keys)).await
}

/// Runs the main loop until `condition` holds.
async fn run_until(app: &mut Application, what: &str, condition: impl Fn(&Application) -> bool) {
    let start = Instant::now();
    while !condition(app) {
        assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
        assert!(press(app, "").await, "editor exited");
    }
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
    assert!(press(app, "").await, "editor exited");
    rx.recv().unwrap()
}

fn status(app: &Application) -> &str {
    app.editor.get_status().map_or("", |(msg, _)| msg)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

// -- Saving

/// EVENTS-01
#[tokio::test(flavor = "multi_thread")]
async fn wq_to_new_path_leaves_other_split_on_old_path() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().canonicalize().unwrap().join("old.txt");
    let new = old.with_file_name("new.txt");
    std::fs::write(&old, "\n").unwrap();

    // The main loop handles `:w` and renames the buffer.
    let mut app = AppBuilder::new().with_file(&old, None).build().unwrap();
    press(&mut app, &format!("ihello<esc>:w {}<ret>", new.display())).await;
    assert_eq!(doc!(app.editor).path(), Some(new.as_path()));
    drop(app);

    // `flush_writes` handles `:wq`.
    let mut app = AppBuilder::new().with_file(&old, None).build().unwrap();
    let keys = format!("ihello<esc>:vsplit<ret>:wq {}<ret>", new.display());
    assert!(press(&mut app, &keys).await);
    assert_eq!(read(&new), "hello\n");
    assert_eq!(read(&old), "\n");
    // BUG: the open buffer holds the text of new.txt, but claims to be an unmodified old.txt.
    let doc = doc!(app.editor);
    assert_eq!(doc.text(), "hello\n");
    assert_eq!(doc.path(), Some(old.as_path()));
    assert!(!doc.is_modified());
    drop(app);

    // BUG: an unnamed buffer stays unnamed.
    let mut app = AppBuilder::new().build().unwrap();
    assert!(press(&mut app, &keys).await);
    assert_eq!(doc!(app.editor).path(), None);
    assert!(!doc!(app.editor).is_modified());
}

/// EVENTS-02
#[tokio::test(flavor = "multi_thread")]
async fn force_write_quit_loses_unnamed_buffer_with_auto_format() {
    let mut config = test_config();
    config.editor.auto_format = false;
    let mut app = AppBuilder::new().with_config(config).build().unwrap();
    assert!(press(&mut app, "ihello<esc>:wq!<ret>").await);
    assert!(app.editor.is_err());

    // BUG: with auto-format, which is the default, the failed save does not stop the exit.
    let mut app = AppBuilder::new().build().unwrap();
    assert!(!press(&mut app, "ihello<esc>:wq!<ret>").await);
    assert!(app.editor.documents().any(|doc| doc.is_modified()));
}

/// EVENTS-03
#[tokio::test(flavor = "multi_thread")]
async fn write_has_not_written_when_the_next_command_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.txt");
    std::fs::write(&path, "old\n").unwrap();
    // BUG: the reload reads the old file, then the late save writes that old text.
    let mut app = AppBuilder::new().with_file(&path, None).build().unwrap();
    press(&mut app, "%cnew<esc>:w<ret>:reload<ret>").await;
    assert_eq!(doc!(app.editor).text(), "old\n");
    assert_eq!(read(&path), "old\n");
    drop(app);

    // Without the reload the same keys write the new text, but shell commands still see the old.
    let mut app = AppBuilder::new().with_file(&path, None).build().unwrap();
    let keys = format!(
        "%cnew<esc>:w<ret>:insert-output cat '{}'<ret>",
        path.display()
    );
    press(&mut app, &keys).await;
    assert!(doc!(app.editor).text().to_string().contains("old"));
}

/// EVENTS-22
#[tokio::test(flavor = "multi_thread")]
async fn failed_save_on_exit_drops_the_saves_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let readonly = helpers::new_readonly_tempfile_in_dir(dir.path()).unwrap();
    let good = dir.path().join("good.txt");

    let mut app = AppBuilder::new().build().unwrap();
    let id = doc!(app.editor).id();
    app.editor.save(id, Some(readonly.path()), false).unwrap();
    app.editor.save(id, Some(&good), false).unwrap();
    assert_eq!(app.close().await.len(), 1);
    assert_eq!(app.editor.write_count, 1);
    assert!(!good.exists());
}

/// EVENTS-13
#[tokio::test(flavor = "multi_thread")]
async fn focus_lost_auto_save_writes_unaccepted_completion() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.txt"), "").unwrap();
    let file = dir.path().join("doc.txt");
    std::fs::write(&file, "./al\n").unwrap();
    let mut config = test_config();
    config.editor.auto_save.focus_lost = true;
    let mut app = AppBuilder::new()
        .with_config(config)
        .with_file(&file, None)
        .build()
        .unwrap();
    press(&mut app, "4li<C-x>").await;
    run_until(&mut app, "completion", |app| {
        app.editor.last_completion.is_some()
    })
    .await;
    // Previews the completion. Nothing is accepted yet.
    press(&mut app, "<C-n>").await;
    assert_eq!(read(&file), "./al\n");

    // BUG: a preview must not reach the disk.
    send(&mut app, vec![Event::FocusOut]).await;
    assert_eq!(app.editor.mode(), Mode::Insert);
    assert_eq!(read(&file), "./alpha.txt\n");

    // Rejecting the completion takes the text back out of the buffer, but not off the disk.
    press(&mut app, "<C-c>").await;
    assert_eq!(doc!(app.editor).text(), "./al\n");
    assert_eq!(read(&file), "./alpha.txt\n");
}

/// EVENTS-15
#[tokio::test(flavor = "multi_thread")]
async fn write_all_with_formatting_and_temporary_jobs_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.txt");
    std::fs::write(&path, "old\n").unwrap();
    let mut app = AppBuilder::new().with_file(&path, None).build().unwrap();
    press(&mut app, "%cnew<esc>").await;

    // Like `request_auto_save`: the `Jobs` is dropped right after the call.
    for (auto_format, on_disk) in [(true, "old\n"), (false, "new\n")] {
        let mut cx = compositor::Context {
            editor: &mut app.editor,
            scroll: Some(0),
            jobs: &mut Jobs::new(),
        };
        let options = WriteAllOptions {
            force: false,
            write_scratch: false,
            auto_format,
            code_actions: false,
        };
        write_all_impl(&mut cx, options).unwrap();
        press(&mut app, "").await;
        assert_eq!(read(&path), on_disk);
    }
}

// -- Jobs and callbacks

/// EVENTS-14
#[tokio::test(flavor = "multi_thread")]
async fn finishing_jobs_without_compositor_drops_callbacks_silently() {
    let mut app = AppBuilder::new().build().unwrap();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let log = |what: &'static str| {
        let ran = ran.clone();
        move || ran.lock().unwrap().push(what)
    };

    let (editor, compositor) = (log("editor"), log("compositor"));
    let (waiting, not_waiting) = (log("waiting follow-up"), log("other follow-up"));
    let callbacks = [
        Callback::Editor(Box::new(move |_| editor())),
        Callback::EditorCompositor(Box::new(move |_, _| compositor())),
        Callback::Followup(Box::new(move |_| {
            let job = Job::new(async move {
                waiting();
                Ok(())
            });
            Some(job.wait_before_exiting())
        })),
        Callback::Followup(Box::new(move |_| {
            Some(Job::new(async move {
                not_waiting();
                Ok(())
            }))
        })),
    ];
    let mut jobs = Jobs::new();
    for callback in callbacks {
        jobs.add(Job::with_callback(async { Ok(callback) }).wait_before_exiting());
    }
    jobs.finish(&mut app.editor, None).await.unwrap();
    press(&mut app, "").await;

    let mut ran = ran.lock().unwrap().clone();
    ran.sort();
    assert_eq!(ran, ["editor", "waiting follow-up"]);
}

/// EVENTS-25
#[tokio::test(flavor = "multi_thread")]
async fn callbacks_beyond_the_queue_capacity_are_dropped() {
    let mut app = AppBuilder::new().build().unwrap();
    let ran = Arc::new(AtomicUsize::new(0));
    let counter = ran.clone();
    let elapsed = on_main_loop(&mut app, move |_, _| {
        let start = Instant::now();
        for _ in 0..1024 + 10 {
            let counter = counter.clone();
            job::dispatch_blocking(move |_, _| {
                counter.fetch_add(1, SeqCst);
            });
        }
        start.elapsed()
    })
    .await;
    // The main loop is the only receiver, so waiting for space cannot help.
    assert!(elapsed >= Duration::from_millis(10 * 10));
    assert_eq!(ran.load(SeqCst), 1024);
}

/// EVENTS-26
#[tokio::test(flavor = "multi_thread")]
async fn dispatching_before_jobs_exist_blocks() {
    let runtime = tokio::runtime::Handle::current();
    let (tx, rx) = mpsc::channel();
    for report_status in [false, true] {
        let (runtime, tx) = (runtime.clone(), tx.clone());
        std::thread::spawn(move || {
            let _guard = runtime.enter();
            if report_status {
                // What a failing hook does.
                helix_event::status::report_blocking("message");
            } else {
                job::dispatch_blocking(|_, _| ());
            }
            tx.send(()).unwrap();
        });
    }
    assert!(rx.recv_timeout(STUCK).is_err());
    let _jobs = Jobs::new();
    rx.recv_timeout(PATIENCE).unwrap();
    rx.recv_timeout(PATIENCE).unwrap();
}

/// EVENTS-11
#[tokio::test(flavor = "multi_thread")]
async fn switching_documents_closes_a_prompt_opened_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = AppBuilder::new()
        .with_file(dir.path().join("a.txt"), None)
        .with_file(dir.path().join("b.txt"), None)
        .build()
        .unwrap();
    let has_prompt =
        |_: &mut Editor, compositor: &mut Compositor| compositor.find::<ui::Prompt>().is_some();
    press(&mut app, ":").await;
    assert!(on_main_loop(&mut app, has_prompt).await);
    // BUG: the prompt was opened after the switch, it should stay.
    press(&mut app, "<esc>gn:").await;
    assert!(!on_main_loop(&mut app, has_prompt).await);
}

/// EVENTS-32
#[tokio::test(flavor = "multi_thread")]
async fn setting_needs_redraw_suppresses_requested_redraws() {
    let mut app = AppBuilder::new().build().unwrap();
    press(&mut app, "").await;
    for (needs_redraw, redraws) in [(true, false), (false, true)] {
        app.editor.clear_idle_timer();
        app.editor.needs_redraw = needs_redraw;
        helix_event::request_redraw();
        let event = tokio::time::timeout(STUCK, app.editor.wait_event()).await;
        assert_eq!(event.is_ok(), redraws);
    }
}

// -- Hooks and events

helix_event::events! { TestEvent {} }

/// EVENTS-33
#[tokio::test(flavor = "multi_thread")]
async fn registering_a_hook_from_a_hook_deadlocks() {
    helix_event::register_event::<TestEvent>();
    let register = Arc::new(AtomicBool::new(false));
    let should_register = register.clone();
    register_hook!(move |_event: &mut TestEvent| {
        if should_register.load(SeqCst) {
            helix_event::register_dynamic_hook(|| Ok(()), "TestEvent")?;
        }
        Ok(())
    });

    let runtime = tokio::runtime::Handle::current();
    let dispatch = || {
        let (tx, rx) = mpsc::channel();
        let runtime = runtime.clone();
        std::thread::spawn(move || {
            let _guard = runtime.enter();
            helix_event::dispatch(TestEvent {});
            let _ = tx.send(());
        });
        rx
    };
    dispatch().recv_timeout(PATIENCE).unwrap();
    register.store(true, SeqCst);
    assert!(dispatch().recv_timeout(STUCK).is_err());
}

/// EVENTS-24
#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_async_hook_never_runs_again() {
    struct Hook(Arc<AtomicUsize>);
    impl helix_event::AsyncHook for Hook {
        type Event = bool;
        fn handle_event(
            &mut self,
            panic: bool,
            _: Option<tokio::time::Instant>,
        ) -> Option<tokio::time::Instant> {
            self.0.fetch_add(1, SeqCst);
            assert!(!panic, "expected panic");
            None
        }
        fn finish_debounce(&mut self) {}
    }

    let handled = Arc::new(AtomicUsize::new(0));
    let tx = helix_event::AsyncHook::spawn(Hook(handled.clone()));
    helix_event::send_blocking(&tx, false);
    helix_event::send_blocking(&tx, true);
    // The process survives, only the task is gone.
    tokio::time::timeout(PATIENCE, tx.closed()).await.unwrap();
    helix_event::send_blocking(&tx, false);
    assert_eq!(handled.load(SeqCst), 2);
}

/// EVENTS-10
#[tokio::test(flavor = "multi_thread")]
async fn focus_lost_names_the_document_that_gained_focus() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = AppBuilder::new()
        .with_file(dir.path().join("a.txt"), None)
        .with_file(dir.path().join("b.txt"), None)
        .build()
        .unwrap();
    let lost = Arc::new(Mutex::new(Vec::new()));
    let events = lost.clone();
    register_hook!(move |event: &mut DocumentFocusLost<'_>| {
        events.lock().unwrap().push(event.doc);
        Ok(())
    });
    let old = doc!(app.editor).id();
    press(&mut app, "gn").await;
    let new = doc!(app.editor).id();
    assert_ne!(old, new);
    // NOTE: this buf is fixed in 599e89022970
    assert_eq!(*lost.lock().unwrap(), [old]);

    // Changing the view instead of its document names the right one.
    press(&mut app, ":vsplit<ret>gp").await;
    lost.lock().unwrap().clear();
    press(&mut app, "<C-w>w").await;
    assert_eq!(*lost.lock().unwrap(), [old]);
}

/// EVENTS-12
#[tokio::test(flavor = "multi_thread")]
async fn clicking_another_split_leaves_insert_mode_without_an_event() {
    let mut app = AppBuilder::new().build().unwrap();
    let switches = Arc::new(Mutex::new(Vec::new()));
    let events = switches.clone();
    register_hook!(move |event: &mut OnModeSwitch<'_, '_>| {
        events.lock().unwrap().push(event.new_mode);
        Ok(())
    });
    press(&mut app, ":vsplit<ret>i").await;
    let area = app
        .editor
        .tree
        .views()
        .find(|(_, focused)| !focused)
        .map(|(view, _)| view.inner_area(doc!(app.editor)))
        .unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: Modifiers::NONE,
    };
    send(&mut app, vec![Event::Mouse(click)]).await;

    assert_eq!(app.editor.mode(), Mode::Normal);
    assert_eq!(*switches.lock().unwrap(), [Mode::Insert]);
    let active = |app: &Application| -> Vec<bool> {
        let views = app.editor.tree.views();
        views.map(|(v, _)| v.diagnostics_handler.active).collect()
    };
    // BUG: inline diagnostics stay off although the editor is back in normal mode.
    assert_eq!(active(&app), [false, false]);
    press(&mut app, "i<esc>").await;
    assert_eq!(active(&app), [true, true]);
}

/// EVENTS-30
#[tokio::test(flavor = "multi_thread")]
async fn document_did_open_fires_before_the_document_is_visible() {
    let dir = tempfile::tempdir().unwrap();
    // The hook has to exist before the first file is opened.
    helix_event::register_event::<DocumentDidOpen>();
    helix_event::register_event::<DocumentDidClose>();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    register_hook!(move |event: &mut DocumentDidOpen<'_>| {
        let tree = &event.editor.tree;
        let focused = tree.try_get(tree.focus).map(|view| view.doc);
        events.lock().unwrap().push((event.doc, focused));
        Ok(())
    });
    let closed = Arc::new(AtomicUsize::new(0));
    let count = closed.clone();
    register_hook!(move |_event: &mut DocumentDidClose<'_>| {
        count.fetch_add(1, SeqCst);
        Ok(())
    });

    let first_path = dir.path().join("a.txt");
    let mut app = AppBuilder::new()
        .with_file(&first_path, None)
        .build()
        .unwrap();
    let first = doc!(app.editor).id();
    let open = format!(":open {}<ret>", dir.path().join("b.txt").display());
    press(&mut app, &open).await;
    let second = doc!(app.editor).id();
    assert_eq!(
        *seen.lock().unwrap(),
        [(first, None), (second, Some(first))]
    );

    // Scratch buffers are not announced, but their end is ...
    press(&mut app, ":new<ret>:bc<ret>").await;
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(closed.load(SeqCst), 1);
    // ... unless opening a file replaces them.
    let documents = app.editor.documents().count();
    press(&mut app, &format!(":new<ret>{open}")).await;
    assert_eq!(app.editor.documents().count(), documents);
    assert_eq!(closed.load(SeqCst), 1);
}

/// EVENTS-31
#[tokio::test(flavor = "multi_thread")]
async fn changing_word_completion_by_language_removes_words_of_other_documents() {
    let languages = r#"
        [[language]]
        name = "quiet"
        scope = "source.quiet"
        file-types = ["quiet"]
        word-completion.enable = false

        [[language]]
        name = "loud"
        scope = "source.loud"
        file-types = ["loud"]
    "#;
    let dir = tempfile::tempdir().unwrap();
    let quiet = dir.path().join("a.quiet");
    let loud = dir.path().join("b.loud");
    std::fs::write(&quiet, "foobar\n").unwrap();
    std::fs::write(&loud, "foobar\n").unwrap();
    let mut config = test_config();
    config.editor.word_completion.enable = true;
    let mut app = AppBuilder::new()
        .with_config(config)
        .with_lang_loader(test_syntax_loader(Some(languages.into())))
        .with_file(&quiet, None)
        .with_file(&loud, None)
        .build()
        .unwrap();
    let indexed = |app: &Application| {
        !app.editor
            .handlers
            .word_index()
            .matches("foobar")
            .is_empty()
    };
    run_until(&mut app, "the index", indexed).await;

    // BUG: b.loud is still open, so its word should stay.
    press(&mut app, ":set-language loud<ret>:bc<ret>").await;
    run_until(&mut app, "the removal", |app| !indexed(app)).await;
    assert_eq!(doc!(app.editor).text(), "foobar\n");
    assert!(doc!(app.editor).word_completion_enabled());
}

// -- Language servers

/// Waits for the reply to `workspace/configuration` before it formats, and holds back document
/// links until the file `gate` exists in its directory.
const LANGUAGE_SERVER: &str = r#"
import json, os, sys, time

def read():
    length = 0
    while (line := sys.stdin.buffer.readline().strip()):
        name, value = line.split(b": ")
        if name == b"Content-Length":
            length = int(value)
    if not length:
        sys.exit()
    return json.loads(sys.stdin.buffer.read(length))

def send(message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()

def span(start, end):
    return {"start": {"line": 0, "character": start}, "end": {"line": 0, "character": end}}

while True:
    message = read()
    method, id = message.get("method"), message.get("id")
    if method == "initialize":
        provider = {sys.argv[1]: True if "Formatting" in sys.argv[1] else {}}
        send({"id": id, "result": {"capabilities": provider}})
    elif method == "textDocument/formatting":
        send({"id": "config", "method": "workspace/configuration", "params": {"items": [{}]}})
        while (reply := read()).get("id") != "config":
            pass
        send({"id": id, "result": [{"range": span(0, 0), "newText": "formatted "}]})
    elif method == "textDocument/documentLink":
        open(os.path.join(sys.argv[2], "asked"), "w").close()
        while not os.path.exists(os.path.join(sys.argv[2], "gate")):
            time.sleep(0.01)
        send({"id": id, "result": [{"range": span(40, 50), "target": "file:///x"}]})
    elif id is not None and method:
        send({"id": id, "result": None})
"#;

/// Opens a file that is handled by `LANGUAGE_SERVER` with the given capability.
fn app_with_language_server(dir: &Path, capability: &str, text: &str) -> Application {
    let script = dir.join("server.py");
    std::fs::write(&script, LANGUAGE_SERVER).unwrap();
    let languages = format!(
        r#"
        [language-server.fake]
        command = "python3"
        args = ['{}', '{capability}', '{}']
        timeout = 3

        [[language]]
        name = "faked"
        scope = "source.faked"
        file-types = ["faked"]
        auto-format = true
        language-servers = ["fake"]
        "#,
        script.display(),
        dir.display()
    );
    let mut config = test_config();
    config.editor.lsp.enable = true;
    let file = dir.join("doc.faked");
    std::fs::write(&file, text).unwrap();
    AppBuilder::new()
        .with_config(config)
        .with_lang_loader(test_syntax_loader(Some(languages)))
        .with_file(file, None)
        .build()
        .unwrap()
}

/// EVENTS-21
#[tokio::test(flavor = "multi_thread")]
async fn wq_cannot_answer_a_server_that_asks_back_while_formatting() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.faked");
    let mut app = app_with_language_server(dir.path(), "documentFormattingProvider", "text\n");
    run_until(&mut app, "the server", |app| {
        doc!(app.editor).language_servers().next().is_some()
    })
    .await;

    press(&mut app, ":w<ret>").await;
    run_until(&mut app, "the format", |_| {
        read(&file) == "formatted text\n"
    })
    .await;

    // BUG: `:wq` stops the main loop, which has to answer the server. It waits for the timeout
    // of the server and saves without formatting.
    let start = Instant::now();
    assert!(!press(&mut app, "ix<esc>:wq<ret>").await);
    assert!(start.elapsed() >= Duration::from_secs(3));
    assert_eq!(read(&file).matches("formatted").count(), 1);
}

/// EVENTS-29
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_task_does_not_revoke_its_result() {
    let mut controller = helix_event::TaskController::new();
    let handle = controller.restart();
    let result = helix_event::cancelable_future(async { 1 }, &handle).await;
    controller.cancel();
    assert_eq!(result, Some(1));
    assert!(handle.is_canceled());
}

/// EVENTS-29
// BUG: a late reply should be dropped, it must not crash the editor.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "are out of range for changeset len")]
async fn links_queued_before_a_deletion_crash_the_next_edit() {
    let dir = tempfile::tempdir().unwrap();
    let text = "a".repeat(60) + "\n";
    let mut app = app_with_language_server(dir.path(), "documentLinkProvider", &text);
    let asked = dir.path().join("asked");
    run_until(&mut app, "the link request", |_| asked.exists()).await;

    // Keep the main loop busy until the reply is queued, then type before it is handled.
    let (tx, rx) = unbounded_channel();
    let gate = dir.path().join("gate");
    job::dispatch_blocking(move |_, _| {
        let runtime = tokio::runtime::Handle::current().metrics();
        let tasks = runtime.num_alive_tasks();
        std::fs::write(gate, "").unwrap();
        let start = Instant::now();
        while runtime.num_alive_tasks() >= tasks {
            assert!(
                start.elapsed() < PATIENCE,
                "the link request did not finish"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let type_keys = move |keys: &str| {
            for event in key_events(keys) {
                tx.send(Ok(event)).unwrap();
            }
        };
        type_keys("%d");
        job::dispatch_blocking(move |editor, _| {
            assert_eq!(doc!(editor).document_links.len(), 1, "no stale link");
            assert_eq!(doc!(editor).text().len_chars(), 0);
            type_keys("ix");
        });
    });
    app.event_loop_until_idle(&mut UnboundedReceiverStream::new(rx))
        .await;
}

// -- Debugging

/// A debug adapter that listens on a local port. It records what it is sent.
struct FakeAdapter {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<Value>>>,
    /// One sender for each connection. `None` closes it.
    connections: Arc<Mutex<Vec<UnboundedSender<Option<Value>>>>>,
    /// How many connections were closed by the editor.
    closed: Arc<AtomicUsize>,
}

/// A successful response to `request`, without a body.
fn success(request: &Value) -> Value {
    json!({
        "type": "response",
        "request_seq": request["seq"],
        "command": request["command"],
        "success": true,
    })
}

fn success_with(request: &Value, body: Value) -> Value {
    let mut response = success(request);
    response["body"] = body;
    response
}

impl FakeAdapter {
    /// `respond` returns what to send after a request, or `None` to close the connection.
    /// It does not see `initialize`, which is answered with `capabilities`.
    async fn start(
        capabilities: Value,
        respond: impl Fn(&Value) -> Option<Vec<Value>> + Send + Sync + 'static,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let adapter = FakeAdapter {
            addr: listener.local_addr().unwrap(),
            received: Arc::default(),
            connections: Arc::default(),
            closed: Arc::default(),
        };
        let received = adapter.received.clone();
        let connections = adapter.connections.clone();
        let closed = adapter.closed.clone();
        let respond = Arc::new(respond);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (reader, mut writer) = stream.into_split();
                let (tx, mut rx) = unbounded_channel::<Option<Value>>();
                connections.lock().unwrap().push(tx.clone());
                tokio::spawn(async move {
                    while let Some(Some(message)) = rx.recv().await {
                        let body = match message {
                            Value::String(raw) => raw,
                            message => message.to_string(),
                        };
                        let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
                        writer.write_all(frame.as_bytes()).await.unwrap();
                    }
                });

                let (received, closed) = (received.clone(), closed.clone());
                let (respond, capabilities) = (respond.clone(), capabilities.clone());
                tokio::spawn(async move {
                    let mut reader = BufReader::new(reader);
                    while let Some(message) = read_message(&mut reader).await {
                        received.lock().unwrap().push(message.clone());
                        let responses = match message["command"].as_str() {
                            _ if message["type"] != "request" => Some(vec![]),
                            Some("initialize") => {
                                Some(vec![success_with(&message, capabilities.clone())])
                            }
                            _ => respond(&message),
                        };
                        match responses {
                            Some(responses) => {
                                for response in responses {
                                    let _ = tx.send(Some(response));
                                }
                            }
                            None => drop(tx.send(None)),
                        }
                    }
                    closed.fetch_add(1, SeqCst);
                });
            }
        });
        adapter
    }

    /// An adapter that answers everything with success and no body.
    async fn agreeable(capabilities: Value) -> Self {
        Self::start(capabilities, |request| Some(vec![success(request)])).await
    }

    /// Connects the editor to this adapter and makes it the active session.
    fn connect(&self, app: &mut Application) -> DebugAdapterId {
        let config: DebugAdapterConfig = serde_json::from_value(json!({
            "name": "fake", "transport": "tcp", "templates": []
        }))
        .unwrap();
        let adapters = &mut app.editor.debug_adapters;
        let id = adapters.start_client(Some(self.addr), &config).unwrap();
        adapters.set_active_client(id);
        id
    }

    fn send(&self, message: Value) {
        self.connections.lock().unwrap()[0]
            .send(Some(message))
            .unwrap();
    }

    /// The commands of all requests it got.
    fn requests(&self) -> Vec<String> {
        let received = self.received.lock().unwrap();
        let commands = received.iter().filter(|m| m["type"] == "request");
        commands
            .map(|m| m["command"].as_str().unwrap().to_owned())
            .collect()
    }
}

async fn read_message(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        match line.trim().strip_prefix("Content-Length: ") {
            Some(value) => length = Some(value.parse().unwrap()),
            None => break,
        }
    }
    let mut body = vec![0; length?];
    reader.read_exact(&mut body).await.ok()?;
    serde_json::from_slice(&body).ok()
}

fn event(name: &str, body: Value) -> Value {
    json!({ "type": "event", "event": name, "body": body })
}

/// Handles a message as if it came from the adapter.
async fn handle_message(app: &mut Application, id: DebugAdapterId, message: Value) -> bool {
    let payload: Payload = serde_json::from_value(message).unwrap();
    app.editor.handle_debugger_message(id, payload).await
}

/// An app with a file whose language has a debugger with two templates.
fn app_with_debugger(dir: &Path) -> Application {
    let languages = r#"
        [[language]]
        name = "faked"
        scope = "source.faked"
        file-types = ["faked"]

        [language.debugger]
        name = "fake"
        transport = "tcp"

        [[language.debugger.templates]]
        name = "app"
        request = "launch"
        completion = ["argument"]
        args = { cwd = "/somewhere", args = ["{0}"] }
    "#;
    AppBuilder::new()
        .with_lang_loader(test_syntax_loader(Some(languages.into())))
        .with_file(dir.join("doc.faked"), None)
        .build()
        .unwrap()
}

/// EVENTS-07
#[tokio::test(flavor = "multi_thread")]
async fn restart_after_terminated_forgets_how_it_was_started() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);
    let client = app.editor.debug_adapters.get_client_mut(id).unwrap();
    client.launch(json!({})).await.unwrap();

    // BUG: the adapter asked for a restart, so a second launch should follow.
    let terminated = event("terminated", json!({ "restart": { "port": 1 } }));
    assert!(!handle_message(&mut app, id, terminated).await);
    assert!(status(&app).starts_with("No starting request found"));
    assert_eq!(adapter.requests(), ["initialize", "launch", "disconnect"]);
    // The dead session stays the active one.
    let active = app.editor.debug_adapters.get_active_client();
    assert_eq!(active.map(|client| client.id()), Some(id));
}

/// EVENTS-08
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_adapter_stays_the_active_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_debugger(dir.path());
    // Exits when it is asked to terminate.
    let adapter = FakeAdapter::start(json!({ "supportsTerminateRequest": true }), |_| None).await;
    let id = adapter.connect(&mut app);

    press(&mut app, "<space>Gt<esc>").await;
    // BUG: nothing clears the session, so no new one can be started.
    run_until(&mut app, "the failure", |app| {
        status(app) == "server closed the stream"
    })
    .await;
    press(&mut app, "<space>Gl").await;
    assert_eq!(status(&app), "Debugger is already running");

    // If the adapter goes away right after it sent `terminated`, the main loop also waits for the
    // reply to `disconnect`, up to the 20 s timeout.
    let terminated = event("terminated", Value::Null);
    let handled = tokio::time::timeout(2 * STUCK, handle_message(&mut app, id, terminated)).await;
    assert!(handled.is_err());
    assert!(app.editor.debug_adapters.get_active_client().is_some());
}

/// EVENTS-08
#[tokio::test(flavor = "multi_thread")]
async fn one_unreadable_message_ends_the_session_silently() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::agreeable(json!({})).await;
    adapter.connect(&mut app);
    adapter.send(json!("not json"));
    adapter.send(event("output", json!({ "output": "hello" })));
    let incoming = &mut app.editor.debug_adapters.incoming;
    let next = tokio::time::timeout(PATIENCE, incoming.next()).await;
    assert!(next.unwrap().is_none());
    assert!(app.editor.debug_adapters.get_active_client().is_some());
}

/// EVENTS-09
#[tokio::test(flavor = "multi_thread")]
async fn terminating_leaves_adapters_without_terminate_support_running() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);

    // BUG: the adapter should be asked to disconnect, and be removed.
    press(&mut app, "<space>Gt").await;
    assert!(app.editor.debug_adapters.get_active_client().is_none());
    assert_eq!(adapter.requests(), ["initialize"]);
    adapter.send(event("output", json!({ "output": "still here" })));
    run_until(&mut app, "output", |app| status(app) == "Debug: still here").await;

    // Its events change the next session: the thread belongs to the first adapter.
    let second = FakeAdapter::agreeable(json!({})).await;
    let second_id = second.connect(&mut app);
    let stopped = event("stopped", json!({ "reason": "step", "threadId": 7 }));
    handle_message(&mut app, id, stopped).await;
    let client = app.editor.debug_adapters.get_client(second_id).unwrap();
    assert_eq!(client.thread_id.map(|id| id.to_string()), Some("7".into()));

    // Only this ends a session.
    app.editor.debug_adapters.remove_client(id);
    run_until(&mut app, "the end", |_| adapter.closed.load(SeqCst) == 1).await;
}

/// EVENTS-09
#[tokio::test(flavor = "multi_thread")]
async fn starting_an_unknown_debug_template_leaves_the_adapter_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_debugger(dir.path());
    let adapter = FakeAdapter::agreeable(json!({})).await;
    press(
        &mut app,
        &format!(":debug-remote {} typo<ret>", adapter.addr),
    )
    .await;
    assert!(status(&app).ends_with("No debug config with given name"));
    assert!(app.editor.debug_adapters.get_active_client().is_none());
    // BUG: nothing can reach this adapter any more, but it is still connected.
    adapter.send(event("output", json!({ "output": "still here" })));
    run_until(&mut app, "output", |app| status(app) == "Debug: still here").await;
}

/// EVENTS-16
#[tokio::test(flavor = "multi_thread")]
async fn breakpoint_moves_to_first_line_if_the_reply_has_no_line() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::start(json!({}), |request| {
        let body = json!({ "breakpoints": [{ "verified": false }] });
        Some(vec![success_with(request, body)])
    })
    .await;
    let id = adapter.connect(&mut app);
    let breakpoint = Breakpoint {
        line: 10,
        ..Default::default()
    };
    let path = Path::new("/doc.txt");
    let breakpoints = &mut app.editor.breakpoints;
    breakpoints.insert(path.to_owned(), vec![breakpoint]);
    handle_message(&mut app, id, event("initialized", Value::Null)).await;
    // BUG: this should stay at 10.
    assert_eq!(app.editor.breakpoints[path][0].line, 0);
}

/// EVENTS-16
#[tokio::test(flavor = "multi_thread")]
async fn one_unsupported_condition_drops_all_breakpoints_of_the_file() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);
    let plain = Breakpoint::default();
    let conditional = Breakpoint {
        line: 1,
        condition: Some("x".into()),
        ..Default::default()
    };
    let breakpoints = &mut app.editor.breakpoints;
    breakpoints.insert("/doc.txt".into(), vec![plain, conditional]);
    // BUG: the plain breakpoint should be set, or at least an error shown.
    handle_message(&mut app, id, event("initialized", Value::Null)).await;
    assert_eq!(adapter.requests(), ["initialize"]);
    assert_eq!(status(&app), "Debugged application started");
}

/// EVENTS-17
#[tokio::test(flavor = "multi_thread")]
async fn step_fails_if_the_reply_has_an_empty_body() {
    let mut app = AppBuilder::new().build().unwrap();
    let thread = |app: &Application| {
        let client = app.editor.debug_adapters.get_active_client();
        client.unwrap().thread_id
    };
    let stop = |app: &mut Application, id| {
        let client = app.editor.debug_adapters.get_client_mut(id).unwrap();
        client.thread_id = Some(serde_json::from_value(json!(7)).unwrap());
    };

    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);
    stop(&mut app, id);
    press(&mut app, "<space>Gn").await;
    run_until(&mut app, "the step", |app| thread(app).is_none()).await;

    // BUG: `"body": {}` means the same, but the thread is still shown as stopped.
    let adapter = FakeAdapter::start(json!({}), |request| {
        Some(vec![success_with(request, json!({}))])
    })
    .await;
    let id = adapter.connect(&mut app);
    stop(&mut app, id);
    press(&mut app, "n").await;
    run_until(&mut app, "the failure", |app| {
        status(app).contains("expected unit")
    })
    .await;
    assert!(thread(&app).is_some());
    assert_eq!(adapter.requests(), ["initialize", "next"]);
}

/// EVENTS-18
#[tokio::test(flavor = "multi_thread")]
async fn error_message_of_the_adapter_is_lost() {
    let mut app = AppBuilder::new().build().unwrap();
    let adapter = FakeAdapter::start(json!({}), |request| {
        let mut response = success(request);
        response["success"] = json!(false);
        response["message"] = json!("program not found");
        Some(vec![response])
    })
    .await;
    let id = adapter.connect(&mut app);
    let client = app.editor.debug_adapters.get_client(id).unwrap();
    // BUG: this should be "program not found".
    assert_eq!(client.threads().await.unwrap_err().to_string(), "None");
}

/// EVENTS-20
#[tokio::test(flavor = "multi_thread")]
async fn child_session_that_starts_after_configuration_done_blocks_the_main_loop() {
    let mut app = AppBuilder::new().build().unwrap();
    // The order from the protocol: `launch` is answered after `configurationDone`.
    let capabilities = json!({ "supportsConfigurationDoneRequest": true });
    let launch = Mutex::new(None);
    let adapter = FakeAdapter::start(capabilities, move |request| {
        Some(match request["command"].as_str() {
            Some("launch") => {
                *launch.lock().unwrap() = Some(request.clone());
                vec![event("initialized", Value::Null)]
            }
            _ => vec![
                success(request),
                success(&launch.lock().unwrap().take().unwrap()),
            ],
        })
    })
    .await;
    let id = adapter.connect(&mut app);
    // Only set for adapters that Helix started itself.
    app.editor.debug_adapters.get_client_mut(id).unwrap().socket = Some(adapter.addr);

    let start = json!({
        "type": "request", "seq": 1, "command": "startDebugging",
        "arguments": { "request": "launch", "configuration": {} },
    });
    // BUG: it waits for the main loop, which waits for it. Only the 20 s timeout ends this.
    let handled = tokio::time::timeout(2 * STUCK, handle_message(&mut app, id, start)).await;
    assert!(handled.is_err());
    assert_eq!(adapter.requests(), ["initialize", "initialize", "launch"]);
}

/// EVENTS-20
#[tokio::test(flavor = "multi_thread")]
async fn failed_run_in_terminal_is_never_answered() {
    let mut config = test_config();
    config.editor.terminal = None;
    let mut app = AppBuilder::new().with_config(config).build().unwrap();
    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);
    let request = |seq, command| {
        json!({
            "type": "request", "seq": seq, "command": command,
            "arguments": { "cwd": "/", "args": [] },
        })
    };
    // BUG: the first request should get an error, like the unknown one.
    handle_message(&mut app, id, request(1, "runInTerminal")).await;
    assert_eq!(status(&app), "No external terminal defined");
    handle_message(&mut app, id, request(2, "unknown")).await;
    let received = &adapter.received;
    let replies = || -> Vec<Value> {
        let received = received.lock().unwrap();
        let replies = received.iter().filter(|m| m["type"] == "response");
        replies.map(|m| m["request_seq"].clone()).collect()
    };
    run_until(&mut app, "the reply", |_| !replies().is_empty()).await;
    assert_eq!(replies(), [json!(2)]);
}

/// EVENTS-34
// BUG: the prompt keeps an index into a list that the adapter can change.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "index out of bounds: the len is 0 but the index is 0")]
async fn breakpoint_removed_while_its_condition_is_edited_crashes() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_debugger(dir.path());
    let adapter = FakeAdapter::agreeable(json!({})).await;
    let id = adapter.connect(&mut app);
    let path = current_ref!(app.editor).1.path().unwrap().to_owned();
    let breakpoint = Breakpoint {
        id: Some(1),
        ..Default::default()
    };
    app.editor.breakpoints.insert(path, vec![breakpoint]);
    press(&mut app, "<space>G<C-c>").await;
    let removed = json!({ "reason": "removed", "breakpoint": { "id": 1, "verified": false } });
    handle_message(&mut app, id, event("breakpoint", removed)).await;
    press(&mut app, "x<ret>").await;
}

/// EVENTS-35
#[tokio::test(flavor = "multi_thread")]
async fn debug_template_loses_its_cwd_and_numbers_are_converted() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_debugger(dir.path());
    let adapter = FakeAdapter::agreeable(json!({})).await;
    press(
        &mut app,
        &format!(":debug-remote {} app 8080<ret>", adapter.addr),
    )
    .await;
    run_until(&mut app, "the launch", |_| adapter.requests().len() == 2).await;
    let received = adapter.received.lock().unwrap();
    let arguments = &received[1]["arguments"];
    // The template has `cwd = "/somewhere"` and `args = ["{0}"]`.
    let cwd = helix_stdx::env::current_working_dir();
    assert_eq!(arguments["cwd"], json!(cwd));
    assert_eq!(arguments["args"], json!([8080]));
}

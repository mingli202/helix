//! Tests which files and cursor positions end up in the persistent history, and how they are
//! opened again. This is a separate test binary because the history file is global.
#![cfg(all(feature = "integration", not(windows)))]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use helix_core::coords_at_pos;
use helix_loader::{
    persistent_history::{initialize_history_file, load_entries_for_current_workspace},
    workspace_trust::WorkspaceTrust,
};
use helix_term::{application::Application, args::Args, config::Config, job};
use helix_view::current_ref;
use tempfile::TempDir;
use termina::event::{Event, KeyEvent};
use tokio_stream::wrappers::UnboundedReceiverStream;

use helpers::{test_config, test_syntax_loader, AppBuilder};

static DATA_DIR: LazyLock<TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    initialize_history_file(history_file(&dir));
    dir
});

fn history_file(dir: &TempDir) -> PathBuf {
    dir.path().join("file_history.toml")
}

/// Runs the test with an empty history and the files `a.rs`, `b.rs` and `c.rs` of 60 lines. They need
/// a known language, see "docs/assumptions/ui.md" about previews that are drawn forever. The tests can't run in
/// parallel because they share the history file.
fn with_files(test: impl FnOnce(&Path)) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(PoisonError::into_inner);

    let _ = std::fs::remove_file(history_file(&DATA_DIR));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    for name in ["a.rs", "b.rs", "c.rs"] {
        std::fs::write(path.join(name), "\n".repeat(60)).unwrap();
    }

    test(&path);
}

/// Runs one instance of the editor. Each needs its own runtime, since jobs always go to the first
/// `Application` of a runtime. Waits for running background writes at the end.
fn session(run: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run);
}

/// Returns false if the editor exited.
async fn press(app: &mut Application, keys: &str) -> bool {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    for key in helix_view::input::parse_macro(keys).unwrap() {
        tx.send(Ok(Event::Key(KeyEvent::from(key)))).unwrap();
    }
    app.editor.reset_idle_timer();
    app.event_loop_until_idle(&mut UnboundedReceiverStream::new(rx))
        .await
}

async fn quit(mut app: Application, keys: &str) {
    assert!(!press(&mut app, keys).await, "editor did not exit");
    assert!(app.close().await.is_empty());
}

/// File names and one-based lines, the most recent first
fn history() -> Vec<(String, usize)> {
    load_entries_for_current_workspace()
        .unwrap()
        .into_iter()
        .map(|e| {
            let name = e.path.file_name().unwrap().to_str().unwrap().to_owned();
            (name, e.line + 1)
        })
        .collect()
}

/// Waits for the history because it is written in the background when focus is lost.
#[track_caller]
fn assert_history(expected: &[(&str, usize)]) {
    let expected: Vec<_> = expected
        .iter()
        .map(|&(name, line)| (name.to_owned(), line))
        .collect();
    let start = Instant::now();
    while history() != expected && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(history(), expected);
}

fn open(files: &[PathBuf]) -> Application {
    let mut builder = AppBuilder::new();
    for file in files {
        builder = builder.with_file(file, None);
    }
    builder.build().unwrap()
}

fn start(args: Args, config: Config) -> Application {
    Application::new(
        args,
        config,
        test_syntax_loader(None),
        WorkspaceTrust::fully_trusted(),
    )
    .unwrap()
}

/// The focused file and the one-based line of its cursor
fn focused(app: &Application) -> (Option<&Path>, usize) {
    let (view, doc) = current_ref!(app.editor);
    let text = doc.text().slice(..);
    let cursor = doc.selection(view.id).primary().cursor(text);
    (doc.path(), coords_at_pos(text, cursor).row + 1)
}

async fn has_picker(app: &mut Application) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    job::dispatch_blocking(move |_, compositor| {
        // The only layer without a picker is the editor.
        tx.send(compositor.layer_count() > 1).unwrap();
    });
    assert!(press(app, "").await);
    rx.recv().unwrap()
}

#[test]
fn background_files_are_not_recorded() {
    with_files(|dir| {
        session(async {
            let mut app = open(&[dir.join("a.rs"), dir.join("b.rs")]);
            press(&mut app, "7G").await;
            quit(app, ":q<ret>").await;
            assert_history(&[("a.rs", 7)]);
        })
    });
}

#[test]
fn closed_split_is_older_than_the_one_behind_it() {
    with_files(|dir| {
        session(async {
            let mut app = open(&[dir.join("a.rs")]);
            let vsplit = format!(":vs {}<ret>5G", dir.join("b.rs").display());
            press(&mut app, &vsplit).await;
            press(&mut app, ":q<ret>20G").await;
            quit(app, ":q<ret>").await;
            assert_history(&[("a.rs", 20), ("b.rs", 5)]);
        })
    });
}

#[test]
fn quit_all_records_the_cursor_of_the_focused_split() {
    // The focused split is the left one, then the right one.
    for (keys, line) in [("50G:vs<ret>2G<C-w>h", 50), ("50G:vs<ret>2G", 2)] {
        with_files(|dir| {
            session(async {
                let mut app = open(&[dir.join("a.rs")]);
                press(&mut app, keys).await;
                quit(app, ":qa<ret>").await;
                assert_history(&[("a.rs", line)]);
            })
        });
    }
}

#[test]
fn quit_all_does_not_record_unfocused_splits_as_newest() {
    with_files(|dir| {
        session(async {
            let mut app = open(&[dir.join("a.rs")]);
            for name in ["b.rs", "c.rs"] {
                let vsplit = format!(":vs {}<ret>", dir.join(name).display());
                press(&mut app, &vsplit).await;
            }
            press(&mut app, "<C-w>h9G").await;
            quit(app, ":qa<ret>").await;
            assert_history(&[("b.rs", 9), ("c.rs", 1), ("a.rs", 1)]);
        })
    });
}

#[test]
fn leaving_a_split_records_its_own_cursor() {
    with_files(|dir| {
        session(async {
            // The left split had `a` at line 3 before it shows `b`.
            let mut app = open(&[dir.join("a.rs")]);
            press(&mut app, "3G:vs<ret>40G<C-w>h").await;
            let open_b = format!(":o {}<ret>", dir.join("b.rs").display());
            press(&mut app, &open_b).await;
            press(&mut app, "<C-w>l<C-w>h").await;
            assert_history(&[("a.rs", 40), ("b.rs", 1)]);
            quit(app, ":qa<ret>").await;
            assert_history(&[("b.rs", 1), ("a.rs", 40)]);
        })
    });
}

#[test]
fn closing_buffers_records_only_the_focused_one() {
    with_files(|dir| {
        session(async {
            let mut app = open(&[dir.join("a.rs"), dir.join("b.rs"), dir.join("c.rs")]);
            // `c` is never visited.
            press(&mut app, "4Ggn6G").await;
            assert_history(&[("a.rs", 4)]);
            press(&mut app, ":bc<ret>").await;
            assert_history(&[("b.rs", 6), ("a.rs", 4)]);
            assert_eq!(focused(&app).0, Some(dir.join("a.rs").as_path()));
            press(&mut app, ":bco<ret>").await;
            assert_history(&[("b.rs", 6), ("a.rs", 4)]);
            quit(app, ":q<ret>").await;
            assert_history(&[("a.rs", 4), ("b.rs", 6)]);
        })
    });
}

#[test]
fn closing_a_buffer_in_two_splits_records_the_focused_cursor() {
    for keys in ["50G:vs<ret>2G<C-w>h", "2G:vs<ret>50G"] {
        with_files(|dir| {
            session(async {
                let mut app = open(&[dir.join("a.rs")]);
                press(&mut app, keys).await;
                press(&mut app, ":bc<ret>").await;
                assert_history(&[("a.rs", 50)]);
            })
        });
    }
}

#[test]
fn file_is_recorded_when_the_views_are_still_open() {
    // Like after SIGTERM
    with_files(|dir| {
        session(async {
            let mut app = open(&[dir.join("a.rs")]);
            press(&mut app, "9G").await;
            assert!(app.close().await.is_empty());
            assert_history(&[("a.rs", 9)]);
        })
    });
}

/// Leaves `a.rs` at line 30.
fn visit_a(dir: &Path) {
    session(async {
        let mut app = open(&[dir.join("a.rs")]);
        press(&mut app, "30G").await;
        quit(app, ":q<ret>").await;
    });
}

fn last() -> Args {
    Args {
        load_last: true,
        ..Default::default()
    }
}

#[test]
fn last_opens_the_last_file_at_its_cursor() {
    with_files(|dir| {
        visit_a(dir);
        session(async {
            let mut app = start(last(), test_config());
            assert_eq!(focused(&app), (Some(dir.join("a.rs").as_path()), 30));
            assert!(!has_picker(&mut app).await);
        });
    });
}

#[test]
fn last_without_history_opens_a_scratch_buffer() {
    with_files(|_| {
        session(async {
            assert_eq!(focused(&start(last(), test_config())).0, None);
        });
    });
}

#[test]
fn startup_picker_opens_the_selected_file() {
    with_files(|dir| {
        visit_a(dir);
        session(async {
            let mut app = start(Args::default(), test_config());
            assert!(has_picker(&mut app).await);
            press(&mut app, "<ret>").await;
            assert_eq!(focused(&app), (Some(dir.join("a.rs").as_path()), 30));
            // The scratch buffer is gone.
            assert_eq!(app.editor.documents().count(), 1);
        });
    });
}

#[test]
fn startup_picker_can_be_closed() {
    with_files(|dir| {
        visit_a(dir);
        session(async {
            let mut app = start(Args::default(), test_config());
            press(&mut app, "<esc>").await;
            assert!(!has_picker(&mut app).await);
            assert_eq!(focused(&app).0, None);
        });
    });
}

#[test]
fn startup_picker_is_only_shown_when_useful() {
    with_files(|dir| {
        // No history
        session(async {
            assert!(!has_picker(&mut start(Args::default(), test_config())).await);
        });
        visit_a(dir);
        // Started with a file
        session(async {
            assert!(!has_picker(&mut open(&[dir.join("b.rs")])).await);
        });
        // Disabled
        session(async {
            let mut config = test_config();
            config.editor.startup_history_picker = false;
            assert!(!has_picker(&mut start(Args::default(), config)).await);
        });
    });
}

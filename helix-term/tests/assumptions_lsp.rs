//! Hidden assumptions of the language server code. See docs/assumptions/lsp.md.
//!
//! The servers are scripts for `assumptions_lsp_server.py`, which needs `python3` in the `PATH`.
//! Tests wait for messages and states, not for time. Where a server has to be slow, it waits for
//! `Server::release`.
#![cfg(all(feature = "integration", unix))]

#[path = "test/helpers.rs"]
#[allow(dead_code)]
mod helpers;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use helix_term::{application::Application, config::Config};
use helix_view::{
    doc,
    document::Mode,
    input::{parse_macro, Event},
    view, Document,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_stream::wrappers::UnboundedReceiverStream;

/// The workspace of all tests. Also keeps the user's configuration out of them.
fn workspace() -> &'static Path {
    static WORKSPACE: OnceLock<PathBuf> = OnceLock::new();
    WORKSPACE.get_or_init(|| {
        let workspace = Path::new(env!("CARGO_TARGET_TMPDIR")).join("assumptions_lsp");
        std::fs::create_dir_all(workspace.join(".helix")).unwrap();
        for (var, dir) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
        ] {
            std::fs::create_dir_all(workspace.join(dir).join("helix")).unwrap();
            std::env::set_var(var, workspace.join(dir));
        }
        helix_loader::initialize_config_file(None);
        std::fs::write(helix_loader::config_file(), "").unwrap();
        helix_stdx::env::set_current_working_dir(&workspace).unwrap();
        helix_stdx::path::canonicalize(workspace)
    })
}

fn tempdir() -> TempDir {
    tempfile::tempdir_in(workspace()).unwrap()
}

fn write(dir: &TempDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

/// The path relative to the working directory, for use in a prompt. The path completer opens every
/// folder next to each part of the path, so an absolute path would open those in the home directory.
/// One that is slow or needs a permission blocks the test.
fn typed(path: &Path) -> std::path::Display<'_> {
    path.strip_prefix(workspace()).unwrap().display()
}

fn uri(path: &Path) -> String {
    helix_lsp::Url::from_file_path(path).unwrap().to_string()
}

struct Server {
    dir: PathBuf,
    name: &'static str,
    /// Seconds before a request of the editor fails.
    timeout: u64,
}

impl Server {
    fn new(dir: &TempDir, name: &'static str, capabilities: Value, on: Value) -> Self {
        let spec = json!({ "capabilities": capabilities, "on": on });
        write(dir, &format!("{name}.json"), &spec.to_string());
        Self {
            dir: dir.path().to_path_buf(),
            name,
            timeout: 60,
        }
    }

    /// Opens a gate that a script waits for.
    fn release(&self, gate: &str) {
        std::fs::write(self.dir.join(gate), "").unwrap();
    }

    fn log(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.dir.join(self.name).with_extension("log"));
        // the last line may be incomplete
        log.unwrap_or_default()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The messages with this method that the editor sent.
    fn received(&self, method: &str) -> Vec<Value> {
        let mut log = self.log();
        log.retain(|entry| entry["method"] == method && entry["note"].is_null());
        log
    }

    fn notes(&self, note: &str) -> Vec<Value> {
        let mut log = self.log();
        log.retain(|entry| entry["note"] == note);
        log
    }

    /// The index in the log of the first message with this method for the file.
    fn position(&self, method: &str, uri: &str) -> Option<usize> {
        self.log().iter().position(|entry| {
            entry["method"] == method && entry["params"]["textDocument"]["uri"] == uri
        })
    }
}

fn languages(servers: &[&Server], language_config: &str) -> String {
    let names: Vec<_> = servers.iter().map(|server| server.name).collect();
    let mut toml = format!(
        r#"
        [[language]]
        name = "lsptest"
        scope = "source.lsptest"
        file-types = ["lsptest"]
        roots = ["root.marker"]
        language-servers = {names:?}
        {language_config}
        "#
    );
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/assumptions_lsp_server.py"
    );
    for Server { dir, name, timeout } in servers {
        toml.push_str(&format!(
            r#"
            [language-server.{name}]
            command = "python3"
            args = [{script:?}, {dir:?}, {name:?}]
            timeout = {timeout}
            "#
        ));
    }
    toml
}

fn config() -> Config {
    let mut config = helpers::test_config();
    config.editor.lsp.enable = true;
    config.editor.idle_timeout = Duration::from_millis(20);
    config
}

fn start_with(
    file: &Path,
    servers: &[&Server],
    language_config: &str,
    config: Config,
) -> Application {
    helpers::AppBuilder::new()
        .with_config(config)
        .with_lang_loader(helpers::test_syntax_loader(Some(languages(
            servers,
            language_config,
        ))))
        .with_file(file, None)
        .build()
        .unwrap()
}

/// Opens `file` and waits until all the servers are ready.
async fn open_with(
    file: &Path,
    servers: &[&Server],
    language_config: &str,
    config: Config,
) -> Application {
    let mut app = start_with(file, servers, language_config, config);
    wait_for(&mut app, "the servers to start", |_| {
        servers
            .iter()
            .all(|server| !server.received("textDocument/didOpen").is_empty())
    })
    .await;
    app
}

async fn open(file: &Path, servers: &[&Server]) -> Application {
    open_with(file, servers, "", config()).await
}

/// Sends the keys and runs the editor until it is idle. Returns whether it is still running.
async fn press(app: &mut Application, keys: &str) -> bool {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    for key in parse_macro(keys).unwrap() {
        let Event::Key(key) = Event::Key(key) else {
            unreachable!()
        };
        tx.send(Ok(termina::event::Event::Key(key.into()))).unwrap();
    }
    // The timer is off after the last idle, and only an event would start it again.
    app.editor.reset_idle_timer();
    app.event_loop_until_idle(&mut UnboundedReceiverStream::new(rx))
        .await
}

/// Events and jobs are global per runtime, so a test with two editors needs two of them.
fn run<T>(test: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Runtime::new().unwrap().block_on(test)
}

async fn wait_for(app: &mut Application, what: &str, mut done: impl FnMut(&Application) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(app) {
        let status = app.editor.get_status();
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}, the status is {status:?}"
        );
        press(app, "").await;
    }
}

async fn wait_for_status(app: &mut Application, text: &str) {
    wait_for(
        app,
        text,
        |app| matches!(app.editor.get_status(), Some((status, _)) if status.contains(text)),
    )
    .await
}

fn focused(app: &Application) -> &Document {
    doc!(app.editor)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn diagnostic(message: &str) -> Value {
    json!({
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
        "message": message,
        "severity": 1,
    })
}

fn publish(message: &str) -> Value {
    json!({ "notify": [
        "textDocument/publishDiagnostics",
        { "uri": "$uri", "diagnostics": [diagnostic(message)] },
    ] })
}

fn show_message(message: &str) -> Value {
    json!({ "notify": ["window/showMessage", { "type": 3, "message": message }] })
}

fn report(message: &str) -> Value {
    json!({ "result": { "kind": "full", "items": [diagnostic(message)] } })
}

fn pull_diagnostics(inter_file_dependencies: bool) -> Value {
    json!({
        "textDocumentSync": 2,
        "diagnosticProvider": {
            "interFileDependencies": inter_file_dependencies,
            "workspaceDiagnostics": false,
        },
    })
}

const FIX_ON_SAVE: &str = r#"code-actions-on-save = ["source.fixAll"]"#;

// LSP-01
#[tokio::test(flavor = "multi_thread")]
async fn save_is_lost_when_code_action_request_fails() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({ "codeActionProvider": true }),
        json!({ "textDocument/codeAction": [
            [{ "error": { "code": -32603, "message": "broken" } }],
            [{ "result": [] }],
        ] }),
    );
    let mut app = open_with(&file, &[&server], FIX_ON_SAVE, config()).await;

    press(&mut app, "ihello<esc>:w<ret>").await;
    wait_for_status(&mut app, "Async job failed").await;
    // BUG: the file must be saved without the code actions.
    assert_eq!(read(&file), "x\n");
    assert!(focused(&app).is_modified());

    // The same command saves once the server answers.
    press(&mut app, ":w<ret>").await;
    wait_for(&mut app, "the save", |app| !focused(app).is_modified()).await;
    assert_eq!(read(&file), "hellox\n");
}

// LSP-01, LSP-02
#[tokio::test(flavor = "multi_thread")]
async fn save_is_lost_without_a_message_after_the_server_crashed() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({ "codeActionProvider": true }),
        json!({ "textDocument/didOpen": [[{ "exit": true }]] }),
    );
    let mut app = open_with(&file, &[&server], FIX_ON_SAVE, config()).await;
    wait_for_status(&mut app, "Language server exited").await;

    press(&mut app, "ihello<esc>:w<ret>").await;
    assert!(app.close().await.is_empty());
    // BUG: nothing is written, and nothing says so.
    assert_eq!(app.editor.get_status(), None);
    assert_eq!(read(&file), "x\n");
    assert!(focused(&app).is_modified());

    // BUG: `:wq!` even quits, so the edit is gone.
    assert!(!press(&mut app, ":wq!<ret>").await, "still running");
    assert_eq!(read(&file), "x\n");
}

// LSP-02
#[tokio::test(flavor = "multi_thread")]
async fn crashed_server_stays_attached_to_its_open_documents() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "word\n");
    let mut server = Server::new(
        &dir,
        "a",
        json!({ "renameProvider": true, "colorProvider": true }),
        json!({
            "textDocument/didOpen": [
                [publish("old"), { "wait": "crash" }, { "exit": true }],
            ],
            "textDocument/documentColor": [[{ "result": [{
                "range": diagnostic("")["range"],
                "color": { "red": 1, "green": 0, "blue": 0, "alpha": 1 },
            }] }]],
        }),
    );
    server.timeout = 1;
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "diagnostics and colors", |app| {
        focused(app).diagnostics().len() == 1 && focused(app).color_swatches.is_some()
    })
    .await;
    let crashed = focused(&app).language_servers().next().unwrap().id();
    server.release("crash");
    wait_for_status(&mut app, "Language server exited").await;
    // An exit is cleaned up, compare `stopped_server_leaves_its_state_behind`.
    assert!(focused(&app).diagnostics().is_empty());
    assert!(focused(&app).color_swatches.is_none());
    assert!(app.editor.diagnostics.is_empty());

    // BUG: the document still offers the server that is gone from the registry.
    assert!(app.editor.language_server_by_id(crashed).is_none());
    assert!(focused(&app).supports_language_server(crashed));

    // BUG: so the editor blocks until the request times out.
    let start = Instant::now();
    press(&mut app, "<space>rs<ret>").await;
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert_eq!(focused(&app).text(), "word\n");

    // Files opened later get a new server, the old one keeps the dead one.
    let other = write(&dir, "other.lsptest", "");
    press(&mut app, &format!(":o {}<ret>", typed(&other))).await;
    wait_for(&mut app, "a new server", |app| {
        focused(app).language_servers().count() == 1
    })
    .await;
    assert!(!focused(&app).supports_language_server(crashed));
    let old = app.editor.document_by_path(&file).unwrap();
    assert!(old.supports_language_server(crashed));
}

fn is_pulling_diagnostics(app: &Application) -> bool {
    let mut controllers = focused(app).pull_diagnostic_controllers.values();
    controllers.any(|controller| controller.is_running())
}

// LSP-03
#[tokio::test(flavor = "multi_thread")]
async fn slow_pull_diagnostics_are_shown_after_an_edit() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        pull_diagnostics(false),
        json!({ "textDocument/diagnostic": [
            [report("before")],
            [{ "wait": "slow" }, report("after"), show_message("answered")],
        ] }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "the first diagnostics", |app| {
        focused(app).diagnostics().len() == 1
    })
    .await;

    press(&mut app, "ia<esc>").await;
    wait_for(&mut app, "the request after the edit", |_| {
        server.received("textDocument/diagnostic").len() == 2
    })
    .await;
    assert!(is_pulling_diagnostics(&app));
    // One second after the edit, servers with `interFileDependencies` are asked again. This one
    // is not, so its request has to go on.
    let sent = Instant::now();
    wait_for(&mut app, "the second round of requests", |_| {
        sent.elapsed() > Duration::from_millis(1500)
    })
    .await;
    assert!(is_pulling_diagnostics(&app));
    server.release("slow");
    wait_for_status(&mut app, "answered").await;
    wait_for(&mut app, "diagnostics", |app| !is_pulling_diagnostics(app)).await;
    assert_eq!(server.received("textDocument/diagnostic").len(), 2);
    assert_eq!(focused(&app).diagnostics().len(), 1);
    assert_eq!(focused(&app).diagnostics()[0].message, "after");
}

// LSP-03
#[tokio::test(flavor = "multi_thread")]
async fn asking_one_server_for_diagnostics_does_not_cancel_the_other() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let inter_file = Server::new(
        &dir,
        "inter",
        pull_diagnostics(true),
        json!({ "textDocument/diagnostic": [[report("inter")]] }),
    );
    let slow = Server::new(
        &dir,
        "slow",
        pull_diagnostics(false),
        json!({ "textDocument/diagnostic": [
            [{ "wait": "slow" }, report("slow"), show_message("answered")],
        ] }),
    );
    let mut app = open(&file, &[&inter_file, &slow]).await;

    press(&mut app, "ia<esc>").await;
    let requests_after_edit = |server: &Server| {
        let log = server.log();
        let edit = log
            .iter()
            .position(|entry| entry["method"] == "textDocument/didChange")
            .unwrap_or(log.len());
        log[edit..]
            .iter()
            .filter(|entry| entry["method"] == "textDocument/diagnostic" && entry["note"].is_null())
            .count()
    };
    wait_for(&mut app, "the second request to one server", |_| {
        requests_after_edit(&inter_file) == 2
    })
    .await;
    // Only this server is asked again.
    assert_eq!(requests_after_edit(&slow), 1);
    slow.release("slow");
    wait_for_status(&mut app, "answered").await;
    wait_for(&mut app, "diagnostics", |app| !is_pulling_diagnostics(app)).await;
    let mut messages: Vec<_> = focused(&app)
        .diagnostics()
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    messages.sort_unstable();
    assert_eq!(messages, ["inter", "slow"]);
}

// LSP-03
#[tokio::test(flavor = "multi_thread")]
async fn diagnostics_are_requested_again_if_the_server_asks_for_it() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let cancelled = json!({
        "code": -32802, "message": "cancelled", "data": { "retriggerRequest": true }
    });
    let server = Server::new(
        &dir,
        "a",
        pull_diagnostics(false),
        json!({ "textDocument/diagnostic": [[{ "error": cancelled }], [report("retried")]] }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "diagnostics", |app| {
        focused(app).diagnostics().len() == 1
    })
    .await;
    assert_eq!(focused(&app).diagnostics()[0].message, "retried");
}

/// Returns whether a versioned edit was applied and how many diagnostics are shown.
async fn versioned_messages_after(keys: &[&str]) -> (bool, usize) {
    let dir = tempdir();
    write(&dir, "alpha.txt", "");
    let file = write(&dir, "file.lsptest", "./al\n");
    let edit = json!({ "documentChanges": [{
        "textDocument": { "uri": "$uri", "version": "$version" },
        "edits": [{ "range": diagnostic("")["range"], "newText": "," }],
    }] });
    let server = Server::new(
        &dir,
        "a",
        json!({ "textDocumentSync": 2 }),
        json!({ "textDocument/didOpen": [[
            { "wait": "send" },
            { "notify": ["textDocument/publishDiagnostics", {
                "uri": "$uri", "version": "$version", "diagnostics": [diagnostic("error")],
            }] },
            { "request": ["workspace/applyEdit", { "edit": edit }] },
        ]] }),
    );
    let mut app = open(&file, &[&server]).await;
    press(&mut app, "4li").await;
    for keys in keys {
        press(&mut app, keys).await;
        wait_for(&mut app, "the completion", |app| {
            app.editor.last_completion.is_some() || *keys == "<C-c>"
        })
        .await;
    }
    assert_eq!(focused(&app).text(), "./al\n");
    assert!(server.received("textDocument/didChange").is_empty());

    server.release("send");
    wait_for(&mut app, "the answer", |_| {
        !server.notes("editor answered").is_empty()
    })
    .await;
    let applied = &server.notes("editor answered")[0]["result"]["applied"];
    (
        applied.as_bool().unwrap(),
        focused(&app).diagnostics().len(),
    )
}

// LSP-05
#[test]
fn cancelled_completion_preview_makes_the_server_version_outdated() {
    assert_eq!(run(versioned_messages_after(&[])), (true, 1));
    // BUG: the text is what the server knows, yet its edits and diagnostics are rejected.
    assert_eq!(
        run(versioned_messages_after(&["<C-x>", "<C-n>", "<C-c>"])),
        (false, 0)
    );
}

// LSP-06
#[tokio::test(flavor = "multi_thread")]
async fn config_reload_drops_a_server_without_closing_the_document() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(&dir, "a", json!({ "textDocumentSync": 2 }), json!({}));
    let mut app = open(&file, &[&server]).await;
    let languages_toml = workspace().join("config/helix/languages.toml");

    std::fs::write(&languages_toml, languages(&[], "")).unwrap();
    press(&mut app, ":config-reload<ret>").await;
    wait_for_status(&mut app, "Config refreshed").await;
    press(&mut app, "ia<esc>").await;
    std::fs::write(&languages_toml, languages(&[&server], "")).unwrap();
    press(&mut app, ":config-reload<ret>").await;
    wait_for_status(&mut app, "Config refreshed").await;
    std::fs::remove_file(&languages_toml).unwrap();
    press(&mut app, "glib<esc>").await;
    wait_for(&mut app, "the second edit", |_| {
        !server.received("textDocument/didChange").is_empty()
    })
    .await;

    // BUG: the server never hears of the first edit, so the position of the second one is wrong:
    // it is past the end of the line `x` that the server has.
    assert_eq!(focused(&app).text(), "abx\n");
    assert!(server.received("textDocument/didClose").is_empty());
    assert_eq!(server.received("textDocument/didOpen").len(), 1);
    let changes = server.received("textDocument/didChange");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["params"]["contentChanges"][0]["text"], "b");
}

// LSP-06
#[tokio::test(flavor = "multi_thread")]
async fn config_reload_undoes_set_language() {
    let dir = tempdir();
    let file = write(&dir, "file.unknown-type", "x\n");
    // Don't start the real server.
    let mut config = config();
    config.editor.lsp.enable = false;
    let mut app = start_with(&file, &[], "", config);
    press(&mut app, ":set-language rust<ret>").await;
    assert_eq!(focused(&app).language_name(), Some("rust"));
    press(&mut app, ":config-reload<ret>").await;
    wait_for_status(&mut app, "Config refreshed").await;
    assert_eq!(focused(&app).language_name(), None);
}

// LSP-07
#[tokio::test(flavor = "multi_thread")]
async fn restarted_server_shows_diagnostics_twice() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({}),
        json!({ "textDocument/didOpen": [[publish("error")]] }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "diagnostics", |app| {
        focused(app).diagnostics().len() == 1
    })
    .await;
    let old = focused(&app).language_servers().next().unwrap().id();

    press(&mut app, ":lsp-restart<ret>").await;
    wait_for(&mut app, "diagnostics of the new server", |app| {
        focused(app)
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.provider.language_server_id() != Some(old))
    })
    .await;
    // BUG: the diagnostic of the old server is still there.
    assert_eq!(focused(&app).diagnostics().len(), 2);
}

// LSP-07
#[tokio::test(flavor = "multi_thread")]
async fn stopped_server_leaves_its_state_behind() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({ "colorProvider": true }),
        json!({
            "textDocument/didOpen": [[publish("error")]],
            "textDocument/documentColor": [[{ "result": [{
                "range": diagnostic("")["range"],
                "color": { "red": 1, "green": 0, "blue": 0, "alpha": 1 },
            }] }]],
        }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "diagnostics and colors", |app| {
        focused(app).diagnostics().len() == 1 && focused(app).color_swatches.is_some()
    })
    .await;

    press(&mut app, ":lsp-stop<ret>").await;
    wait_for(&mut app, "the last message of the server", |app| {
        app.editor.language_servers.incoming.is_empty()
    })
    .await;
    assert_eq!(focused(&app).language_servers().count(), 0);
    assert!(focused(&app).diagnostics().is_empty());
    // BUG: only an exit that nobody asked for clears these.
    assert!(focused(&app).color_swatches.is_some());
    assert_eq!(app.editor.diagnostics.len(), 1);
}

// LSP-08
#[tokio::test(flavor = "multi_thread")]
async fn late_completions_replace_the_previewed_item() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "al\n");
    let capabilities = json!({ "completionProvider": {} });
    let slow = Server::new(
        &dir,
        "slow",
        capabilities.clone(),
        json!({ "textDocument/completion": [
            [{ "wait": "slow" }, { "result": [{ "label": "alpha_slow" }] }],
        ] }),
    );
    let fast = Server::new(
        &dir,
        "fast",
        capabilities,
        json!({ "textDocument/completion": [[{ "result": [{ "label": "alpha_fast" }] }]] }),
    );
    let mut app = open(&file, &[&slow, &fast]).await;
    press(&mut app, "A<C-x>").await;
    wait_for(&mut app, "completions", |app| {
        app.editor.last_completion.is_some()
    })
    .await;
    press(&mut app, "<C-n>").await;
    assert_eq!(focused(&app).text(), "alpha_fast\n");
    slow.release("slow");
    wait_for(&mut app, "more completions", |app| {
        app.editor.handlers.completions.active_completions.len() == 2
    })
    .await;
    assert_eq!(focused(&app).text(), "alpha_fast\n");
    press(&mut app, "<C-y>").await;
    // BUG: the accepted item is not the one that was shown in the text.
    assert_eq!(focused(&app).text(), "alpha_slow\n");
}

/// Types `foo` with an incomplete completion list that is requested again after `fo`.
async fn incomplete_completion(dir: &TempDir, item: Value) -> Application {
    let file = write(dir, "file.lsptest", "\nwxyz\n");
    let server = Server::new(
        dir,
        "a",
        json!({ "completionProvider": {} }),
        json!({ "textDocument/completion": [
            [{ "result": { "isIncomplete": true, "items": [item] } }],
        ] }),
    );
    let mut app = open(&file, &[&server]).await;
    let savepoint = |app: &Application| {
        let completions = &app.editor.handlers.completions.active_completions;
        let context = completions.values().next()?;
        Some(Arc::as_ptr(&context.savepoint) as usize)
    };
    press(&mut app, "ifo<C-x>").await;
    wait_for(&mut app, "completions", |app| savepoint(app).is_some()).await;
    let first = savepoint(&app);
    press(&mut app, "o").await;
    wait_for(&mut app, "the new list", |app| {
        savepoint(app).is_some_and(|new| Some(new) != first)
    })
    .await;
    app
}

// LSP-09
#[tokio::test(flavor = "multi_thread")]
async fn repeating_a_completion_from_a_refreshed_list_deletes_text() {
    let dir = tempdir();
    let edit = json!({ "range": "$line_to_cursor", "newText": "foobar" });
    let item = json!({ "label": "foobar", "textEdit": edit });
    let mut app = incomplete_completion(&dir, item).await;
    press(&mut app, "<C-n><C-y><esc>").await;
    assert_eq!(focused(&app).text(), "foobar\nwxyz\n");
    press(&mut app, "jgh.").await;
    // BUG: the `w` after the cursor is gone.
    assert_eq!(focused(&app).text(), "foobar\nfoobarxyz\n");
}

// LSP-09
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "primary_cursor == trigger_offset")
)]
async fn completion_from_a_refreshed_list_breaks_the_trigger_offset_assertion() {
    let dir = tempdir();
    // BUG: this panics in debug builds.
    let mut app = incomplete_completion(&dir, json!({ "label": "foobar" })).await;
    press(&mut app, "<C-n>").await;
}

// LSP-10
#[tokio::test(flavor = "multi_thread")]
async fn workspace_folder_added_during_startup_is_never_announced() {
    let dir = tempdir();
    let [a, b, c] = ["a", "b", "c"].map(|root| {
        write(&dir, &format!("{root}/root.marker"), "");
        write(&dir, &format!("{root}/file.lsptest"), "")
    });
    let folders = json!({ "supported": true, "changeNotifications": true });
    let capabilities = json!({ "workspace": { "workspaceFolders": folders } });
    let server = Server::new(
        &dir,
        "server",
        json!({}),
        json!({ "initialize": [
            [{ "wait": "start" }, { "result": { "capabilities": capabilities } }],
        ] }),
    );
    let mut app = start_with(&a, &[&server], "", config());
    press(&mut app, &format!(":o {}<ret>", typed(&b))).await;
    server.release("start");
    wait_for(&mut app, "both files to open", |_| {
        server.received("textDocument/didOpen").len() == 2
    })
    .await;
    press(&mut app, &format!(":o {}<ret>", typed(&c))).await;
    wait_for(&mut app, "the third file", |_| {
        server.received("textDocument/didOpen").len() == 3
    })
    .await;

    assert_eq!(server.received("initialize").len(), 1);
    let started_with = &server.received("initialize")[0]["params"]["workspaceFolders"];
    assert_eq!(started_with.as_array().unwrap().len(), 1);
    assert_eq!(started_with[0]["uri"], uri(a.parent().unwrap()));
    // BUG: only the root that was added after the start is announced.
    let added: Vec<_> = server
        .received("workspace/didChangeWorkspaceFolders")
        .iter()
        .map(|message| message["params"]["event"]["added"][0]["uri"].clone())
        .collect();
    assert_eq!(added, [uri(c.parent().unwrap())]);
}

// LSP-11
#[tokio::test(flavor = "multi_thread")]
async fn relative_watch_patterns_are_ignored() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let register = |id: &str, pattern: Value| {
        json!({ "request": ["client/registerCapability", { "registrations": [{
            "id": id,
            "method": "workspace/didChangeWatchedFiles",
            "registerOptions": { "watchers": [{ "globPattern": pattern }] },
        }] }] })
    };
    let relative = json!({ "baseUri": uri(dir.path()), "pattern": "**/*.lsptest" });
    let server = Server::new(
        &dir,
        "a",
        json!({ "textDocumentSync": { "openClose": true, "change": 2, "save": true } }),
        json!({ "initialized": [[
            register("relative", relative),
            { "wait": "string" },
            register("string", json!("**/*.lsptest")),
        ]] }),
    );
    let mut app = open(&file, &[&server]).await;
    let capabilities = &server.received("initialize")[0]["params"]["capabilities"];
    assert_eq!(
        capabilities["workspace"]["didChangeWatchedFiles"]["relativePatternSupport"],
        true
    );
    for (i, gate) in ["string", "end"].into_iter().enumerate() {
        wait_for(&mut app, "the registration", |_| {
            server.notes("editor answered").len() == i + 1
        })
        .await;
        press(&mut app, "ia<esc>:w<ret>").await;
        wait_for(&mut app, "the save", |_| {
            server.received("textDocument/didSave").len() == i + 1
        })
        .await;
        server.release(gate);
    }
    wait_for(&mut app, "a file event", |_| {
        !server
            .received("workspace/didChangeWatchedFiles")
            .is_empty()
    })
    .await;
    // BUG: the save with only the relative pattern sent nothing.
    assert_eq!(server.received("workspace/didChangeWatchedFiles").len(), 1);
}

/// Ends a progress while `keys` are pressed, then runs another one. Returns how many times the
/// diagnostics were pulled again.
async fn pulls_after_progress(keys: &str) -> usize {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let create =
        |token: &str| json!({ "request": ["window/workDoneProgress/create", { "token": token }] });
    let progress = |token: &str, value: Value| json!({ "notify": ["$/progress", { "token": token, "value": value }] });
    let begin = json!({ "kind": "begin", "title": "indexing" });
    let end = json!({ "kind": "end" });
    let server = Server::new(
        &dir,
        "a",
        pull_diagnostics(false),
        json!({ "textDocument/didOpen": [[
            create("1"),
            progress("1", begin.clone()),
            show_message("started"),
            { "wait": "end" },
            progress("1", end.clone()),
            show_message("ended"),
            { "wait": "again" },
            create("2"),
            progress("2", begin),
            progress("2", end),
            show_message("ended again"),
        ]] }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for_status(&mut app, "started").await;
    wait_for(&mut app, "the first pull", |_| {
        !server.received("textDocument/diagnostic").is_empty()
    })
    .await;
    let before = server.received("textDocument/diagnostic").len();
    press(&mut app, keys).await;
    server.release("end");
    wait_for_status(&mut app, "ended").await;
    press(&mut app, "<esc>").await;
    server.release("again");
    wait_for_status(&mut app, "ended again").await;
    // The requests are in order, so everything sent until now arrives before this edit.
    press(&mut app, "ia<esc>").await;
    wait_for(&mut app, "the edit", |_| {
        !server.received("textDocument/didChange").is_empty()
    })
    .await;
    let log = server.log();
    log.iter()
        .take_while(|entry| entry["method"] != "textDocument/didChange")
        .filter(|entry| entry["method"] == "textDocument/diagnostic" && entry["note"].is_null())
        .count()
        - before
}

// LSP-12
#[test]
fn progress_that_ends_while_a_prompt_is_open_never_ends() {
    assert_eq!(run(pulls_after_progress("")), 2);
    // BUG: the first progress is still active, so the end of the second changes nothing either.
    assert_eq!(run(pulls_after_progress(":")), 0);
}

// LSP-12
#[tokio::test(flavor = "multi_thread")]
async fn end_of_progress_clears_an_unrelated_error() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        pull_diagnostics(false),
        json!({ "textDocument/didOpen": [[
            { "wait": "end" },
            { "notify": ["$/progress", { "token": "1", "value": { "kind": "end" } }] },
        ]] }),
    );
    let mut app = open(&file, &[&server]).await;
    wait_for(&mut app, "the first pull", |_| {
        !server.received("textDocument/diagnostic").is_empty()
    })
    .await;
    press(&mut app, ":no-such-command<ret>").await;
    assert!(app.editor.is_err());
    let before = server.received("textDocument/diagnostic").len();
    server.release("end");
    wait_for(&mut app, "the pull after the progress", |_| {
        server.received("textDocument/diagnostic").len() > before
    })
    .await;
    // BUG: the user may not have read the error yet.
    assert_eq!(app.editor.get_status(), None);
}

// LSP-13
#[tokio::test(flavor = "multi_thread")]
async fn late_inlay_hints_are_kept_at_outdated_positions() {
    let dir = tempdir();
    // Long enough that the requested line range doesn't change.
    let file = write(&dir, "file.lsptest", &"x = 1\n".repeat(1000));
    let hint = json!({ "position": { "line": 0, "character": 1 }, "label": ": int" });
    let server = Server::new(
        &dir,
        "a",
        json!({ "textDocumentSync": 2, "inlayHintProvider": true }),
        json!({ "textDocument/inlayHint": [[{ "wait": "slow" }, { "result": [hint] }]] }),
    );
    let mut config = config();
    config.editor.lsp.display_inlay_hints = true;
    // The answer has to be handled before the editor is idle.
    config.editor.idle_timeout = Duration::from_secs(2);
    let mut app = open_with(&file, &[&server], "", config).await;
    wait_for(&mut app, "the request", |_| {
        !server.received("textDocument/inlayHint").is_empty()
    })
    .await;
    let requests = server.received("textDocument/inlayHint").len();

    server.release("slow");
    while server
        .notes("answered")
        .iter()
        .all(|note| note["method"] != "textDocument/inlayHint")
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Keys are handled before the answer.
    press(&mut app, "iab<esc>").await;
    press(&mut app, "").await;
    let doc = focused(&app);
    let hints = doc.inlay_hints(view!(app.editor).id).unwrap();
    assert_eq!(doc.text().line(0), "abx = 1\n");
    // BUG: the hint belongs after the `x` at 3, and the editor doesn't ask for new hints.
    assert_eq!(hints.other_inlay_hints[0].char_idx, 1);
    assert!(!doc.inlay_hints_oudated);
    assert_eq!(server.received("textDocument/inlayHint").len(), requests);
}

// LSP-14
#[tokio::test(flavor = "multi_thread")]
async fn document_attached_to_a_running_server_gets_no_diagnostics_until_an_edit() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let new = dir.path().join("new.lsptest");
    let server = Server::new(&dir, "a", pull_diagnostics(false), json!({}));
    let mut app = open(&file, &[&server]).await;
    press(&mut app, ":new<ret>ihey<esc>").await;
    press(&mut app, &format!(":w {}<ret>", typed(&new))).await;
    let new = uri(&new);
    wait_for(&mut app, "the new file", |_| {
        server.position("textDocument/didOpen", &new).is_some()
    })
    .await;
    press(&mut app, "ix<esc>").await;
    wait_for(&mut app, "a request for diagnostics", |_| {
        server.position("textDocument/diagnostic", &new).is_some()
    })
    .await;
    // BUG: the request belongs right after `didOpen`.
    assert!(
        server.position("textDocument/diagnostic", &new)
            > server.position("textDocument/didChange", &new)
    );
}

// LSP-15
#[tokio::test(flavor = "multi_thread")]
async fn server_that_failed_to_start_stays_registered_and_is_not_started_again() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let other = write(&dir, "other.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({}),
        json!({ "initialize": [[{ "error": { "code": -32603, "message": "broken" } }]] }),
    );
    let mut app = start_with(&file, &[&server], "", config());
    wait_for(&mut app, "the failure", |_| {
        !server.notes("answered").is_empty()
    })
    .await;
    press(&mut app, &format!(":o {}<ret>", typed(&other))).await;
    // BUG: only `:lsp-restart` helps.
    assert_eq!(app.editor.language_servers.iter_clients().count(), 1);
    assert_eq!(focused(&app).language_servers().count(), 0);
    press(&mut app, ":lsp-restart<ret>").await;
    wait_for(&mut app, "the restart", |_| {
        server.received("initialize").len() == 2
    })
    .await;
}

/// Returns how long it takes to quit when the server gives this answer to `initialize`.
async fn time_to_quit(answer: Value) -> Duration {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let started = answer != json!([]);
    let server = Server::new(&dir, "a", json!({}), json!({ "initialize": [answer] }));
    let mut app = start_with(&file, &[&server], "", config());
    wait_for(&mut app, "the start", |app| {
        !server.received("initialize").is_empty()
            && focused(app).language_servers().count() == usize::from(started)
    })
    .await;
    let start = Instant::now();
    app.close().await;
    start.elapsed()
}

// LSP-15
#[test]
fn quitting_waits_a_second_for_a_server_that_is_still_starting() {
    let ready = run(time_to_quit(json!([{ "result": { "capabilities": {} } }])));
    assert!(ready < Duration::from_secs(1));
    // BUG: there is nothing to wait for.
    assert!(run(time_to_quit(json!([]))) >= Duration::from_secs(1));
}

// LSP-16
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "language server not yet initialized!")]
async fn show_document_before_initialization_panics() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        json!({}),
        json!({ "initialize": [
            [{ "request": ["window/showDocument", { "uri": "https://example.com", "external": true }] }],
        ] }),
    );
    let mut app = start_with(&file, &[&server], "", config());
    // BUG: this should answer with an error, as `workspace/applyEdit` does.
    wait_for(&mut app, "the answer", |_| {
        !server.notes("editor answered").is_empty()
    })
    .await;
}

// LSP-17
#[tokio::test(flavor = "multi_thread")]
async fn answers_to_the_server_are_held_back_until_it_is_initialized() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let question = json!({ "type": 3, "message": "Starting" });
    let server = Server::new(
        &dir,
        "a",
        json!({}),
        json!({ "initialize": [[
            // The specification allows this request during initialization.
            { "request": ["window/showMessageRequest", question], "timeout": 1 },
            { "result": { "capabilities": {} } },
        ]] }),
    );
    let mut app = start_with(&file, &[&server], "", config());
    wait_for_status(&mut app, "Starting").await;
    wait_for(&mut app, "the answer", |_| {
        !server.notes("editor answered").is_empty()
    })
    .await;
    // BUG: a server without a timeout would never finish its initialization.
    let notes: Vec<_> = server
        .log()
        .into_iter()
        .filter_map(|entry| Some(entry["note"].as_str()?.to_owned()))
        .collect();
    assert_eq!(notes, ["timeout", "answered", "editor answered"]);
}

// LSP-18
#[tokio::test(flavor = "multi_thread")]
async fn rename_blocks_the_answers_that_the_server_needs_for_it() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "word\n");
    let range = json!({
        "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 4 },
    });
    let server = Server::new(
        &dir,
        "a",
        json!({ "renameProvider": true }),
        json!({ "textDocument/rename": [[
            { "request": ["workspace/configuration", { "items": [{}] }], "timeout": 1 },
            { "result": { "changes": { "$uri": [{ "range": range, "newText": "words" }] } } },
        ]] }),
    );
    let mut app = open(&file, &[&server]).await;
    press(&mut app, "<space>rs<ret>").await;
    // BUG: the server gave up before the editor answered, which it could only do after the rename.
    assert_eq!(focused(&app).text(), "words\n");
    assert_eq!(server.notes("timeout").len(), 1);
    wait_for(&mut app, "the answer", |_| {
        !server.notes("editor answered").is_empty()
    })
    .await;
}

// LSP-18
#[test]
fn block_on_never_finishes_once_the_task_budget_is_spent() {
    use futures_util::FutureExt;
    use std::{
        future::{poll_fn, Future},
        pin::pin,
        task::Poll,
    };

    #[derive(PartialEq)]
    enum Mode {
        Plain,
        Unconstrained,
        BlockInPlace,
    }
    let receive = |mode: Mode| async move {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.send(()).await.unwrap();
        while tokio::task::consume_budget().now_or_never().is_some() {}
        let response = tokio::time::timeout(Duration::from_millis(1), rx.recv());
        // Both the message and the timeout are ready.
        std::thread::sleep(Duration::from_millis(50));
        let mut response = pin!(if mode == Mode::Unconstrained {
            tokio::task::unconstrained(response).boxed()
        } else {
            response.boxed()
        });
        let mut polls = 0;
        // Give up at some point, a real request can't.
        let response = poll_fn(|cx| {
            polls += 1;
            if polls > 10_000 {
                return Poll::Ready(false);
            }
            cx.waker().wake_by_ref();
            response.as_mut().poll(cx).map(|_| true)
        });
        if mode == Mode::BlockInPlace {
            tokio::task::block_in_place(|| helix_lsp::block_on(response))
        } else {
            helix_lsp::block_on(response)
        }
    };
    assert!(!run(receive(Mode::Plain)));
    assert!(run(receive(Mode::Unconstrained)));
    assert!(run(receive(Mode::BlockInPlace)));
}

// LSP-19
#[tokio::test(flavor = "multi_thread")]
async fn document_is_opened_before_anything_is_requested_for_it() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let mut capabilities = pull_diagnostics(true);
    for provider in ["color", "documentLink", "documentHighlight", "codeAction"] {
        capabilities[format!("{provider}Provider")] = if provider == "documentLink" {
            json!({})
        } else {
            json!(true)
        };
    }
    let server = Server::new(&dir, "a", capabilities, json!({}));
    let mut config = config();
    config.editor.lsp.auto_document_highlight = true;
    let mut app = open_with(&file, &[&server], "", config).await;
    let requests = [
        "diagnostic",
        "documentColor",
        "documentLink",
        "documentHighlight",
    ];
    wait_for(&mut app, "the requests", |_| {
        requests
            .iter()
            .all(|name| !server.received(&format!("textDocument/{name}")).is_empty())
    })
    .await;
    let first = server.log().into_iter().find(|entry| {
        let method = entry["method"].as_str().unwrap_or_default();
        method.starts_with("textDocument/")
    });
    assert_eq!(first.unwrap()["method"], "textDocument/didOpen");
}

// LSP-21
#[tokio::test(flavor = "multi_thread")]
async fn late_goto_result_replaces_the_document_that_is_focused_by_then() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let target = write(&dir, "target.lsptest", "target\n");
    let other = write(&dir, "other.txt", "other\n");
    let location = json!({ "uri": uri(&target), "range": diagnostic("")["range"] });
    let server = Server::new(
        &dir,
        "a",
        json!({ "definitionProvider": true }),
        json!({ "textDocument/definition": [[{ "wait": "slow" }, { "result": location }]] }),
    );
    let mut app = open(&file, &[&server]).await;
    press(&mut app, "gd").await;
    press(&mut app, &format!(":vsplit {}<ret>i", typed(&other))).await;
    assert_eq!(focused(&app).path(), Some(other.as_path()));
    assert_eq!(app.editor.mode(), Mode::Insert);
    server.release("slow");
    // BUG: neither the view nor the document of the request is checked.
    wait_for(&mut app, "the jump", |app| {
        focused(app).path() == Some(target.as_path())
    })
    .await;
    // BUG: this also leaves insert mode, so what is typed next are commands: `d` deletes.
    assert_eq!(app.editor.mode(), Mode::Normal);
    press(&mut app, "d").await;
    assert_eq!(focused(&app).text(), "arget\n");
}

// LSP-22
#[test]
fn lsp_root_without_a_marker_is_not_what_the_doc_comment_says() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = helix_stdx::path::canonicalize(dir.path());
    let sub = workspace.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let root = |root_dirs: &[PathBuf], workspace_is_cwd| {
        let file = sub.to_str().unwrap();
        let markers = Default::default();
        helix_lsp::find_lsp_workspace(file, &markers, root_dirs, &workspace, workspace_is_cwd)
    };
    // The comment says `None` and `Some(workspace)`.
    assert_eq!(root(&[], false), Some(workspace.clone()));
    assert_eq!(root(&[], true), None);
    // The comment says `Some(sub)`.
    assert_eq!(root(&["sub".into()], false), Some(workspace.clone()));
}

// LSP-24
#[tokio::test(flavor = "multi_thread")]
async fn related_documents_of_pulled_diagnostics_are_ignored() {
    let dir = tempdir();
    let file = write(&dir, "file.lsptest", "x\n");
    let related = write(&dir, "related.lsptest", "x\n");
    let server = Server::new(
        &dir,
        "a",
        pull_diagnostics(false),
        json!({ "textDocument/diagnostic": [[{ "result": {
            "kind": "full",
            "items": [diagnostic("main")],
            "relatedDocuments": {
                uri(&related): { "kind": "full", "items": [diagnostic("related")] },
            },
        } }]] }),
    );
    let mut app = open(&file, &[&server]).await;
    let capabilities = &server.received("initialize")[0]["params"]["capabilities"];
    assert_eq!(
        capabilities["textDocument"]["diagnostic"]["relatedDocumentSupport"],
        true
    );
    wait_for(&mut app, "diagnostics", |app| {
        focused(app).diagnostics().len() == 1
    })
    .await;
    // BUG: the diagnostics of the related file are dropped.
    let files: Vec<_> = app.editor.diagnostics.keys().cloned().collect();
    assert_eq!(files, [helix_core::Uri::from(file.as_path())]);
}

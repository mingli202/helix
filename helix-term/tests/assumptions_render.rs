#![cfg(feature = "integration")]
//! Hidden assumptions about rendering, themes and config. See docs/assumptions/render.md.

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, LazyLock,
    },
};

use helix_core::{
    diagnostic::{DiagnosticProvider, LanguageServerId, NumberOrString, Range, Severity},
    Diagnostic, Position, Selection,
};
use helix_term::{
    application::Application,
    compositor::{self, Component, EventResult},
    config::{Config, ConfigLoadError},
    job::Jobs,
    keymap::Keymaps,
    ui::{menu, EditorView, Menu},
};
use helix_view::{
    current, current_ref, doc,
    editor::{ConfigEvent, GutterType, StatusLineElement},
    events::ConfigDidChange,
    graphics::{Rect, Style},
    input::{parse_macro, Event, MouseButton, MouseEvent, MouseEventKind},
    keyboard::KeyModifiers,
    theme::{self, Theme},
    view,
    view::ViewPosition,
    Editor,
};
use tempfile::{NamedTempFile, TempDir};
use tokio::sync::{Mutex, MutexGuard};
use tui::{buffer::Buffer, widgets::Row};

use helpers::{test_config, AppBuilder};

/// Points Helix at an empty config directory instead of the one of whoever runs the tests.
struct Env(TempDir);

static ENV: LazyLock<Env> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    for var in ["CONFIG", "DATA", "CACHE", "STATE"] {
        std::env::set_var(
            format!("XDG_{var}_HOME"),
            dir.path().join(var.to_lowercase()),
        );
    }
    std::env::set_var("COLORTERM", "truecolor");
    let env = Env(dir);
    helix_loader::initialize_config_file(Some(env.config_file()));

    let themes = helix_loader::config_dir().join("themes");
    assert!(themes.starts_with(env.0.path()));
    std::fs::create_dir_all(&themes).unwrap();
    std::fs::write(themes.join("no-selection.toml"), "keyword = 'blue'\n").unwrap();
    env
});

/// Tests that read the config file or depend on the working directory take turns.
static CONFIG_FILE: Mutex<()> = Mutex::const_new(());

impl Env {
    fn config_file(&self) -> std::path::PathBuf {
        self.0.path().join("config.toml")
    }

    /// Writes the global config file. `editor` goes into the `[editor]` table.
    fn write_config(&self, top_level: &str, editor: &str) {
        let config = format!(
            "{top_level}\n[editor]\nlsp.enable = false\nword-completion.enable = false\n\
             workspace-trust.level = 'insecure'\n{editor}\n"
        );
        std::fs::write(self.config_file(), config).unwrap();
    }

    async fn lock(&self) -> MutexGuard<'static, ()> {
        CONFIG_FILE.lock().await
    }
}

fn config(edit: impl FnOnce(&mut helix_view::editor::Config)) -> Config {
    LazyLock::force(&ENV);
    let mut config = test_config();
    edit(&mut config.editor);
    config
}

fn rust_file(source: &str) -> NamedTempFile {
    let file = tempfile::Builder::new().suffix(".rs").tempfile().unwrap();
    std::fs::write(file.path(), source).unwrap();
    file
}

fn app(config: Config, file: Option<&Path>) -> Application {
    let mut builder = AppBuilder::new().with_config(config);
    if let Some(file) = file {
        builder = builder.with_file(file, None);
    }
    builder.build().unwrap()
}

async fn keys(app: &mut Application, keys: &str) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    for key in parse_macro(keys).unwrap() {
        tx.send(Ok(termina::Event::Key(key.into()))).unwrap();
    }
    let mut events = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
    assert!(app.event_loop_until_idle(&mut events).await);
}

/// Scrolls to `top` and puts the cursor on `cursor`. Lines are 1-based like in the gutter.
fn scroll_to(editor: &mut Editor, top: usize, cursor: usize) {
    let (view, doc) = current!(editor);
    let cursor = doc.text().line_to_char(cursor - 1);
    doc.set_selection(view.id, Selection::point(cursor));
    let anchor = doc.text().line_to_char(top - 1);
    doc.set_view_offset(
        view.id,
        ViewPosition {
            anchor,
            horizontal_offset: 0,
            vertical_offset: 0,
        },
    );
}

fn cursor_line(editor: &Editor) -> usize {
    let (view, doc) = current_ref!(editor);
    let text = doc.text().slice(..);
    doc.selection(view.id).primary().cursor_line(text) + 1
}

fn breakpoint_lines(editor: &Editor) -> Vec<usize> {
    let breakpoints = editor.breakpoints.values().flatten();
    breakpoints.map(|breakpoint| breakpoint.line + 1).collect()
}

fn render(editor: &Editor) -> Buffer {
    let (view, doc) = current_ref!(editor);
    let mut buffer = Buffer::empty(view.area);
    EditorView::new(Keymaps::default()).render_view(
        editor,
        doc,
        view,
        view.area,
        &mut buffer,
        true,
    );
    buffer
}

fn row(buffer: &Buffer, y: u16) -> String {
    let cells = (0..buffer.area.width).map(|x| buffer[(x, y)].symbol.as_str());
    let row: String = cells.collect();
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn click(editor: &mut Editor, column: u16, row: u16) {
    let mut cx = compositor::Context {
        editor,
        scroll: None,
        jobs: &mut Jobs::new(),
    };
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::empty(),
    };
    EditorView::new(Keymaps::default()).handle_event(&Event::Mouse(event), &mut cx);
}

/// `depth` nested modules on the first lines, followed by `body` plain lines.
fn nested(depth: usize, body: usize) -> String {
    let headers = (0..depth).map(|i| format!("mod m{i} {{\n"));
    let body = (0..body).map(|i| format!("const C{i}: u8 = 0;\n"));
    headers
        .chain(body)
        .chain(std::iter::once("}\n".repeat(depth)))
        .collect()
}

// RENDER-01
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn sigusr1_only_does_half_of_a_config_reload() {
    let _guard = ENV.lock().await;
    let mut app = app(config(|_| ()), None);
    let default_gutters = view!(app.editor).gutters().to_vec();

    let events = Arc::new(AtomicUsize::new(0));
    let counter = events.clone();
    helix_event::register_hook!(move |_event: &mut ConfigDidChange<'_>| {
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });

    ENV.write_config("", "auto-pairs = false\ngutters = ['line-numbers']");
    app.handle_signals(signal_hook::consts::SIGUSR1).await;

    assert_eq!(app.editor.get_status().unwrap().0, "Config refreshed");
    let layout = [GutterType::LineNumbers];
    assert_eq!(app.editor.config().gutters.layout, layout);
    // BUG: the message says that the config is refreshed, but these still have the old values
    assert_eq!(view!(app.editor).gutters(), default_gutters);
    assert!(app.editor.auto_pairs.is_some());
    assert_eq!(events.load(Ordering::Relaxed), 0);

    // `:config-reload`
    app.handle_config_events(ConfigEvent::Refresh);
    assert_eq!(view!(app.editor).gutters(), layout);
    assert!(app.editor.auto_pairs.is_none());
    assert_eq!(events.load(Ordering::Relaxed), 1);
}

// RENDER-02
#[tokio::test(flavor = "multi_thread")]
async fn theme_without_ui_selection_silently_disables_highlighting() {
    let _guard = ENV.lock().await;
    let file = rust_file("fn main() {}\n");
    let keyword_is_highlighted = |editor: &Editor| {
        let (view, doc) = current_ref!(editor);
        let buffer = render(editor);
        let x = view.inner_area(doc).x;
        assert_eq!(buffer[(x, 0)].symbol.as_str(), "f");
        buffer[(x, 0)].fg != buffer[(x + "fn main".len() as u16, 0)].fg
    };

    let mut app_ = app(config(|_| ()), Some(file.path()));
    // the cursor is on the first cell and has its own style
    let end = doc!(app_.editor).text().len_chars();
    let (view, doc) = current!(app_.editor);
    doc.set_selection(view.id, Selection::point(end));
    assert!(keyword_is_highlighted(&app_.editor));

    // BUG: the theme is rejected, but nobody is told and all highlighting is gone
    ENV.write_config("theme = 'no-selection'", "");
    app_.handle_config_events(ConfigEvent::Refresh);
    assert_eq!(app_.editor.get_status().unwrap().0, "Config refreshed");
    assert_eq!(app_.editor.theme.name(), "default");
    assert!(app_.editor.syn_loader.load().scopes().is_empty());
    assert!(!keyword_is_highlighted(&app_.editor));

    // the same happens on startup
    let mut config = config(|_| ());
    config.theme = Some(theme::Config::Constant("no-selection".into()));
    let app = app(config, None);
    assert_eq!(app.editor.theme.name(), "default");
    assert!(app.editor.syn_loader.load().scopes().is_empty());
    assert!(!app.editor.is_err());
}

// RENDER-04
#[test]
fn workspace_config_lists_are_appended_to_the_global_ones() {
    let global = "
        [editor]
        shell = ['zsh', '-c']
        rulers = [120]
        gutters.layout = ['diff']
        statusline.left = ['mode', 'spinner']
    ";
    let local = "
        [editor]
        shell = ['bash', '-c']
        rulers = [80]
        gutters.layout = ['spacer']
        statusline.left = ['mode']
    ";
    let config = Config::load(Ok(&global.to_string()), Ok(local.to_string())).unwrap();

    // BUG: `:sh` runs `zsh -c bash -c <command>`
    assert_eq!(config.editor.shell, ["zsh", "-c", "bash", "-c"]);
    assert_eq!(config.editor.rulers, [120, 80]);
    let gutters = [GutterType::Diff, GutterType::Spacer];
    assert_eq!(config.editor.gutters.layout, gutters);
    let left = [
        StatusLineElement::Mode,
        StatusLineElement::Spinner,
        StatusLineElement::Mode,
    ];
    assert_eq!(config.editor.statusline.left, left);
}

// RENDER-05
#[tokio::test(flavor = "multi_thread")]
async fn clicking_the_statusline_sets_a_breakpoint_on_a_hidden_line() {
    let file = rust_file(&"x;\n".repeat(100));
    let mut app = app(config(|_| ()), Some(file.path()));
    let editor = &mut app.editor;
    editor.resize(Rect::new(0, 0, 60, 21));
    scroll_to(editor, 30, 40);

    assert_eq!(row(&render(editor), 19), "49 x;");
    // BUG: row 20 is the statusline, the documentation of `gutter_coords_at_screen_coords`
    // promises `None` for it
    click(editor, 30, 20);
    assert_eq!(breakpoint_lines(editor), [50]);
}

// RENDER-06
#[tokio::test(flavor = "multi_thread")]
async fn clicking_a_context_header_hits_the_line_hidden_under_it() {
    let file = rust_file(&nested(2, 60));
    let mut app = app(config(|_| ()), Some(file.path()));
    let editor = &mut app.editor;
    editor.resize(Rect::new(0, 0, 60, 21));
    scroll_to(editor, 30, 40);
    assert_eq!(row(&render(editor), 0), "1 mod m0 {");

    // BUG: both should act on line 1, that is what the row shows
    click(editor, 0, 0);
    assert_eq!(breakpoint_lines(editor), [30]);
    click(editor, 10, 0);
    assert_eq!(cursor_line(editor), 30);
}

// RENDER-06
#[tokio::test(flavor = "multi_thread")]
async fn jump_labels_are_given_to_lines_hidden_by_context_headers() {
    let file = rust_file(&nested(5, 300));
    let mut app = app(config(|_| ()), Some(file.path()));
    scroll_to(&mut app.editor, 30, 35);
    let buffer = render(&app.editor);
    assert_eq!(row(&buffer, 4), "5 mod m4 {");
    assert_eq!(row(&buffer, 5), "35 const C29: u8 = 0;");

    // The second label belongs to the last word before the cursor. BUG: it is on line 34, which
    // is covered by the last header.
    keys(&mut app, "gwab").await;
    assert_eq!(cursor_line(&app.editor), 34);
}

// RENDER-15
#[tokio::test(flavor = "multi_thread")]
async fn scrolling_up_keeps_the_cursor_below_the_context_headers() {
    let file = rust_file(&nested(20, 200));
    for scrolloff in [0, 1, 5, 999] {
        let config = config(|config| config.scrolloff = scrolloff);
        let mut app = app(config, Some(file.path()));
        let editor = &mut app.editor;
        editor.resize(Rect::new(0, 0, 60, 21));
        // the view has to scroll up to show the cursor, which puts it as high as possible
        scroll_to(editor, 150, 100);
        editor.ensure_cursor_in_view(view!(editor).id);

        let buffer = render(editor);
        let rows: Vec<_> = (0..20).map(|y| row(&buffer, y)).collect();
        let headers = rows.iter().filter(|row| row.contains("mod m")).count();
        assert_eq!(headers, scrolloff.min(9));
        assert!(rows[headers].starts_with("100 "), "{rows:#?}");
    }
}

// RENDER-08
#[test]
fn unknown_keys_are_ignored_in_some_editor_tables() {
    let parse = |config: &str| toml::from_str::<helix_view::editor::Config>(config);

    for typo in [
        "scrollof = 1",
        "soft-wrap.enabel = true",
        "statusline.lefft = []",
        "auto-save.after-delay.enabel = true",
    ] {
        assert!(parse(typo).is_err(), "{typo}");
    }

    // BUG: these should be errors like the ones above
    for typo in [
        "auto-save.focus_lost = true",
        "indent-guides.rendr = true",
        "whitespace.rendr = 'all'",
        "whitespace.characters.spce = 'x'",
        "buffer-picker = { start-position = 'current', strat-position = 'previous' }",
    ] {
        assert_eq!(parse(typo).unwrap(), Default::default(), "{typo}");
    }
    assert!(parse("whitespace.render.spce = 'all'").is_ok());
}

// RENDER-09
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_in_the_file_explorer_creates_a_file_instead_of_closing_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "").unwrap();
    let mut app = app(config(|_| ()), Some(&file));

    keys(&mut app, "<space>.").await;
    keys(&mut app, "<A-a>").await;
    keys(&mut app, "<C-c>").await;
    keys(&mut app, "new.txt<ret>").await;
    assert!(dir.path().join("new.txt").exists());
}

struct Item(&'static str);

impl menu::Item for Item {
    type Data = ();

    fn format(&self, _data: &Self::Data) -> Row<'_> {
        self.0.into()
    }
}

// RENDER-09
#[tokio::test(flavor = "multi_thread")]
async fn the_completion_menu_ignores_tab_and_enter() {
    for supersede_menu in [false, true] {
        let config = config(|config| {
            config.smart_tab.as_mut().unwrap().supersede_menu = supersede_menu;
        });
        let mut app = app(config, None);
        let mut cx = compositor::Context {
            editor: &mut app.editor,
            scroll: None,
            jobs: &mut Jobs::new(),
        };
        // built like the completion menu
        let mut menu =
            Menu::new(vec![Item("a"), Item("b")], (), |_, _, _| ()).use_enter_and_tab(false);

        for key in parse_macro("<tab><S-tab><ret>").unwrap() {
            let result = menu.handle_event(&Event::Key(key), &mut cx);
            assert!(matches!(result, EventResult::Ignored(None)), "{key}");
            assert!(menu.selection().is_none(), "{key}");
        }
        let key = parse_macro("<C-n>").unwrap()[0];
        menu.handle_event(&Event::Key(key), &mut cx);
        assert!(menu.selection().is_some());
    }
}

// RENDER-09
#[tokio::test(flavor = "multi_thread")]
async fn the_position_element_shows_no_column() {
    let file = rust_file("one\ntwo\nthree\n");
    let config = config(|config| {
        config.statusline.left = vec![StatusLineElement::Position];
        config.statusline.center.clear();
        config.statusline.right.clear();
    });
    let mut app = app(config, Some(file.path()));
    app.editor.resize(Rect::new(0, 0, 60, 21));
    let (view, doc) = current!(app.editor);
    let pos = doc.text().line_to_char(2) + 3;
    doc.set_selection(view.id, Selection::point(pos));
    assert_eq!(row(&render(&app.editor), 20), "3/4");
}

// RENDER-10
#[test]
fn one_bad_palette_entry_drops_the_whole_palette() {
    let dir = tempfile::tempdir().unwrap();
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    let theme = "'ui.text' = 'mine'\n'ui.selection' = {}\n[palette]\nmine = '#010203'\n";
    std::fs::write(themes.join("good.toml"), theme).unwrap();
    std::fs::write(themes.join("bad.toml"), format!("{theme}alias = 'red'\n")).unwrap();
    let loader = theme::Loader::new(&[dir.path().into()]);

    let (good, warnings) = loader.load_with_warnings("good").unwrap();
    assert_ne!(good.get("ui.text"), Style::default());
    assert_eq!(warnings, [""; 0]);

    // BUG: `mine` is a valid color, and the theme loads without an error
    let (bad, warnings) = loader.load_with_warnings("bad").unwrap();
    assert_eq!(bad.get("ui.text"), Style::default());
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("red"), "{warnings:?}");
    assert!(warnings[1].contains("ui.text"), "{warnings:?}");
}

// RENDER-11
#[tokio::test(flavor = "multi_thread")]
async fn workspace_config_is_ignored_without_a_global_one() {
    let _guard = ENV.lock().await;
    let local = "[editor]\nscrolloff = 1\n";
    // `Config::load` can handle a missing global config
    let config = Config::load(Err(ConfigLoadError::default()), Ok(local.into())).unwrap();
    assert_eq!(config.editor.scrolloff, 1);

    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join(".helix")).unwrap();
    std::fs::write(workspace.path().join(".helix/config.toml"), local).unwrap();
    let old_dir = std::env::current_dir().unwrap();
    helix_stdx::env::set_current_working_dir(workspace.path()).unwrap();

    // BUG: but `load_default` never gives it the chance
    let _ = std::fs::remove_file(ENV.config_file());
    let missing = Config::load_default();
    ENV.write_config("", "");
    let present = Config::load_default();

    helix_stdx::env::set_current_working_dir(old_dir).unwrap();
    assert!(matches!(
        missing,
        Err(ConfigLoadError::Error(err)) if err.kind() == std::io::ErrorKind::NotFound
    ));
    assert_eq!(present.unwrap().editor.scrolloff, 1);
}

/// Renders `code` with an inline diagnostic at the first character. The second line has to be
/// visible. Returns the rows between the first and the second line, and the row of the latter.
fn render_diagnostic(app: &mut Application, message: String) -> (Vec<String>, String) {
    let (view, doc) = current!(app.editor);
    let diagnostic = Diagnostic {
        range: Range { start: 0, end: 1 },
        ends_at_word: true,
        starts_at_word: true,
        zero_width: false,
        line: 0,
        message,
        severity: Some(Severity::Error),
        code: None::<NumberOrString>,
        provider: DiagnosticProvider::Lsp {
            server_id: LanguageServerId::default(),
            identifier: None,
        },
        tags: Vec::new(),
        source: None,
        data: None,
    };
    doc.replace_diagnostics([diagnostic], &[], None);
    view.diagnostics_handler
        .immediately_show_diagnostic(doc, view.id);

    let text = doc.text().slice(..);
    let second_line = view.screen_coords_at_pos(doc, text, text.line_to_char(1));
    let second_line = second_line.unwrap().row as u16;
    let buffer = render(&app.editor);
    let rows = (1..second_line).map(|y| row(&buffer, y)).collect();
    (rows, row(&buffer, second_line))
}

// RENDER-13
#[tokio::test(flavor = "multi_thread")]
async fn inline_diagnostics_reserve_and_draw_with_different_widths() {
    let file = rust_file("a\nb\n");
    let mut app = app(config(|_| ()), Some(file.path()));
    app.editor.resize(Rect::new(0, 0, 80, 21));
    let width = {
        let (view, doc) = current_ref!(app.editor);
        view.inner_width(doc) as usize
    };
    // `len` columns of text with a last word that is wrapped if it doesn't fit
    let message = |len: usize| format!("{} LAST", "x".repeat(len - " LAST".len()));

    // the helix-view side reserves as many rows as the helix-term side draws
    let (rows, second_line) = render_diagnostic(&mut app, message(width - 5));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].ends_with("LAST"), "{rows:?}");
    assert_eq!(second_line, "2 b");
    let (rows, second_line) = render_diagnostic(&mut app, message(width + 5));
    assert_eq!(rows.len(), 2);
    assert!(rows[1].ends_with("LAST"), "{rows:?}");
    assert_eq!(second_line, "2 b");

    // BUG: except in between. A message of this length fits into the reserved row, but it is
    // drawn with less space, so its end is wrapped onto the next line of code.
    let (rows, second_line) = render_diagnostic(&mut app, message(width - 2));
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].contains("LAST"), "{rows:?}");
    assert_eq!(second_line, "2 b LAST");
}

// RENDER-14
#[tokio::test(flavor = "multi_thread")]
async fn replacing_the_theme_without_set_theme_panics() {
    let theme = |toml: &str| Theme::from(toml::from_str::<toml::Value>(toml).unwrap());
    let file = rust_file("fn main() {}\n");
    let mut app = app(config(|_| ()), Some(file.path()));

    let small = theme("rainbow = []\n'ui.selection' = {}");
    app.editor.set_theme(small.clone()).unwrap();
    render(&app.editor);

    let big = theme("'ui.selection' = {}\nkeyword = 'red'\nfunction = 'red'");
    app.editor.set_theme(big).unwrap();
    render(&app.editor);

    app.editor.theme = small;
    let panic = catch_unwind(AssertUnwindSafe(|| render(&app.editor))).unwrap_err();
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("index out of bounds"), "{message}");
}

// RENDER-16
#[tokio::test(flavor = "multi_thread")]
async fn the_cursor_position_is_stale_until_the_cache_is_reset() {
    let file = rust_file(&"x;\n".repeat(100));
    let mut app = app(config(|_| ()), Some(file.path()));
    let editor = &mut app.editor;
    let row = |editor: &Editor| editor.cursor().0.map(|Position { row, .. }| row);
    scroll_to(editor, 30, 40);
    editor.cursor_cache.reset();
    assert_eq!(row(editor), Some(10));

    // reading does not clear the cache, and moving does not either
    scroll_to(editor, 30, 35);
    assert_eq!(row(editor), Some(10));
    // rendering updates it ...
    render(editor);
    assert_eq!(row(editor), Some(5));
    // ... unless the cursor is on the first visible row
    scroll_to(editor, 30, 30);
    render(editor);
    assert_eq!(row(editor), Some(5));

    editor.cursor_cache.reset();
    assert_eq!(row(editor), Some(0));
}

// RENDER-17
#[tokio::test(flavor = "multi_thread")]
async fn text_annotations_for_another_cursor_hide_the_cursor_line_diagnostic() {
    let file = rust_file("a\nb\n");
    let mut app = app(config(|_| ()), Some(file.path()));
    let (view, doc) = current!(app.editor);
    let handler = &view.diagnostics_handler;
    handler.immediately_show_diagnostic(doc, view.id);
    let _ = view.text_annotations(doc, None);
    assert!(handler.show_cursorline_diagnostics(doc, view.id));

    let selection = doc.selection(view.id).clone();
    doc.set_selection(view.id, Selection::point(2));
    let _ = view.text_annotations(doc, None);
    doc.set_selection(view.id, selection);
    assert!(!handler.show_cursorline_diagnostics(doc, view.id));
}

// RENDER-19
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_change_to_light_mode_is_forgotten_while_the_theme_is_not_adaptive() {
    use termina::escape::csi::{Csi, Mode, ThemeMode};
    let light_mode = || {
        Ok(termina::Event::Csi(Csi::Mode(Mode::ReportTheme(
            ThemeMode::Light,
        ))))
    };
    let adaptive = "theme = { light = 'gruvbox_light', dark = 'gruvbox' }";
    let _guard = ENV.lock().await;

    let mut app = app(config(|_| ()), None);
    app.handle_terminal_events(light_mode()).await;
    ENV.write_config(adaptive, "");
    app.handle_config_events(ConfigEvent::Refresh);
    // BUG: the terminal said that it is in light mode
    assert_eq!(app.editor.theme.name(), "gruvbox");

    // only a report that arrives while the theme is adaptive counts
    app.handle_terminal_events(light_mode()).await;
    assert_eq!(app.editor.theme.name(), "gruvbox_light");
    app.handle_config_events(ConfigEvent::Refresh);
    assert_eq!(app.editor.theme.name(), "gruvbox_light");
}

// RENDER-22
#[test]
fn both_ways_to_configure_gutters_know_every_name() {
    use GutterType::*;
    let all = [Diagnostics, LineNumbers, Spacer, Diff, CodeActionHint];
    for gutter in all {
        // does not compile if a variant is added: add it to `all` too
        match gutter {
            Diagnostics | LineNumbers | Spacer | Diff | CodeActionHint => (),
        }
        let name = serde_json::to_string(&gutter).unwrap();
        for config in [
            format!("gutters = [{name}]"),
            format!("gutters.layout = [{name}]"),
        ] {
            let parsed: helix_view::editor::Config = toml::from_str(&config).unwrap();
            assert_eq!(parsed.gutters.layout, [gutter], "{config}");
        }
    }
}

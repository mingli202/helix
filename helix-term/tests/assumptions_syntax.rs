//! Pins down hidden assumptions around languages, grammars and queries.
//! Explained in `docs/assumptions/syntax.md`.
#![cfg(feature = "integration")]

#[allow(dead_code)]
#[path = "test/helpers.rs"]
mod helpers;

use std::{
    fs,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    process::Command,
};

use helix_core::{syntax::HighlightEvent, Selection, Transaction};
use helix_term::{application::Application, health::TsFeature, keymap::Keymaps, ui::EditorView};
use helix_view::{current, doc, graphics::Rect, Theme};
use tui::buffer::Buffer;

use helpers::*;

fn app_with(suffix: &str, text: &str) -> anyhow::Result<(tempfile::NamedTempFile, AppBuilder)> {
    let file = tempfile::Builder::new().suffix(suffix).tempfile()?;
    fs::write(file.path(), text)?;
    let app = AppBuilder::new().with_file(file.path(), None);
    Ok((file, app))
}

fn theme(text: &str) -> Theme {
    Theme::from(toml::from_str::<toml::Value>(text).unwrap())
}

// SYNTAX-02
#[tokio::test(flavor = "multi_thread")]
async fn language_auto_pairs_false_falls_back_to_the_global_pairs() -> anyhow::Result<()> {
    let set = |value| Some(format!("[[language]]\nname = 'rust'\nauto-pairs = {value}"));
    // BUG: with `false`, nothing should be paired. Instead Rust even gets the pair for `'`, which
    // its built-in pairs leave out.
    for (language, expected) in [
        (None, "()'"),
        (set("{ '<' = '>' }"), "('"),
        (set("false"), "()''"),
    ] {
        let (_file, app) = app_with(".rs", "\n")?;
        let mut app = app.with_lang_loader(test_syntax_loader(language)).build()?;
        let check = |app: &Application| {
            let text = doc!(app.editor).text().to_string();
            assert_eq!(text.trim_end(), expected);
        };
        test_key_sequence(&mut app, Some("i(<esc>gla'<esc>"), Some(&check), false).await?;
    }
    Ok(())
}

// SYNTAX-09
#[test]
fn health_shows_a_tick_for_queries_which_do_not_compile() -> anyhow::Result<()> {
    let config = tempfile::tempdir()?;
    let queries = config.path().join("helix/runtime/queries/rust");
    fs::create_dir_all(&queries)?;
    for file in ["highlights.scm", "textobjects.scm", "context.scm"] {
        fs::write(queries.join(file), "(nope")?;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_hx"))
        .args(["--health", "rust"])
        .env("XDG_CONFIG_HOME", config.path())
        .env("XDG_CACHE_HOME", config.path())
        .env("XDG_DATA_HOME", config.path())
        .env_remove("CARGO_MANIFEST_DIR")
        .output()?;
    let output = String::from_utf8(output.stdout)?;
    // BUG: none of these three can be used
    for feature in ["Highlight", "Textobject", "Context"] {
        let line = output.lines().find(|line| line.starts_with(feature));
        assert!(line.is_some_and(|line| line.contains('✓')), "{output}");
    }
    Ok(())
}

// SYNTAX-14
#[tokio::test(flavor = "multi_thread")]
async fn rendering_rainbow_brackets_with_an_empty_rainbow_panics() -> anyhow::Result<()> {
    let empty = theme("rainbow = []\n'ui.selection' = {}");
    assert_eq!(empty.rainbow_length(), 0);

    let (_file, app) = app_with(".rs", "fn a() { (1) }\n")?;
    let mut config = test_config();
    config.editor.rainbow_brackets = true;
    let mut app = app.with_config(config).build()?;
    let area = Rect::new(0, 0, 40, 10);
    app.editor.resize(area);
    let mut render = |theme| {
        app.editor.set_theme(theme).unwrap();
        let (view, doc) = helix_view::current_ref!(app.editor);
        let editor_view = EditorView::new(Keymaps::default());
        let mut buffer = Buffer::empty(area);
        catch_unwind(AssertUnwindSafe(|| {
            editor_view.render_view(&app.editor, doc, view, area, &mut buffer, true)
        }))
    };
    assert!(render(theme("'ui.selection' = {}")).is_ok());
    // BUG: an empty list should mean no colors
    let panic = render(empty).unwrap_err();
    let message = panic.downcast_ref::<&str>().copied();
    let message = message.or_else(|| panic.downcast_ref::<String>().map(|s| s.as_str()));
    assert!(message.unwrap().contains("divisor of zero"));
    Ok(())
}

// SYNTAX-14
#[test]
fn rainbow_styles_are_the_first_highlights_of_a_theme() {
    let theme = theme("attribute = 'red'\n'ui.selection' = {}\nrainbow = ['blue', 'green']");
    // `Syntax::rainbow_highlights` uses `Highlight::new(0..rainbow_length)`
    assert_eq!(theme.rainbow_length(), 2);
    assert_eq!(theme.scopes()[..2], ["rainbow.0", "rainbow.1"]);
}

// SYNTAX-15
#[tokio::test(flavor = "multi_thread")]
async fn syntax_symbol_picker_misses_methods() -> anyhow::Result<()> {
    let source = "package a\n\ntype T struct{}\n\nfunc (t T) Moo() {}\n\nfunc Foo() {}\n";
    let (_file, app) = app_with(".go", source)?;
    let mut app = app.build()?;
    fn on_line(app: &Application, expected: usize) {
        let doc = doc!(app.editor);
        let selection = doc.selections().values().next().unwrap().primary();
        assert_eq!(doc.text().char_to_line(selection.from()), expected);
    }
    test_key_sequences(
        &mut app,
        vec![
            (Some("<space>s"), None),
            (Some("Foo"), None),
            (Some("<ret>"), Some(&|app| on_line(app, 6))),
            (Some("gg<space>s"), None),
            (Some("Moo"), None),
            // BUG: this should go to the method on line 4
            (Some("<ret>"), Some(&|app| on_line(app, 0))),
        ],
        false,
    )
    .await
}

// SYNTAX-18
#[tokio::test(flavor = "multi_thread")]
async fn syntax_stays_off_after_one_slow_parse() -> anyhow::Result<()> {
    let (_file, app) = app_with(".rs", "fn a() {}\n")?;
    let mut app = app.build()?;
    let (view, doc) = current!(app.editor);
    let insert = |doc: &helix_view::Document, text: String| {
        Transaction::insert(doc.text(), &Selection::point(0), text.into())
    };
    doc.apply(&insert(doc, "fn b() {}\n".into()), view.id);
    doc.append_changes_to_history(view);
    assert!(doc.syntax().is_some());

    // Far more than what can be parsed in half a second
    let large = "fn a() { b(1, [2, 3], c.d()); }\n".repeat(1_000_000);
    doc.apply(&insert(doc, large), view.id);
    assert!(doc.syntax().is_none());

    // The text is small again but nothing retries
    assert!(doc.undo(view));
    assert_eq!(doc.text(), "fn b() {}\nfn a() {}\n");
    doc.apply(&insert(doc, "fn c() {}\n".into()), view.id);
    assert!(doc.syntax().is_none());

    let loader = app.editor.syn_loader.load();
    doc.detect_language(&loader);
    assert!(doc.syntax().is_some());
    Ok(())
}

// SYNTAX-19
#[test]
fn language_support_table_in_the_book_is_outdated() -> anyhow::Result<()> {
    let path = "../book/src/generated/lang-support.md";
    let table = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))?;
    let header = table.lines().next().unwrap();
    // BUG: `cargo xtask docgen` was not run after adding this feature and the `asm` language
    let missing: Vec<_> = TsFeature::all()
        .iter()
        .map(|feature| feature.long_title())
        .filter(|title| !header.contains(title))
        .collect();
    assert_eq!(missing, ["Treesitter Context"]);

    let languages = helix_core::config::default_lang_config().language;
    let missing: Vec<_> = languages
        .iter()
        .map(|language| language.language_id.as_str())
        .filter(|name| !table.contains(&format!("\n| {name} |")))
        .collect();
    assert_eq!(missing, ["asm"]);
    Ok(())
}

// SYNTAX-21
#[tokio::test(flavor = "multi_thread")]
async fn changing_the_theme_does_not_update_highlights_of_locals() -> anyhow::Result<()> {
    let (_file, app) = app_with(".go", "package a\n\nfunc f(p int) {\n\tp = p\n}\n")?;
    let mut app = app.build()?;
    app.editor
        .set_theme(theme("'ui.selection' = {}\nkeyword = 'red'"))?;
    let loader = app.editor.syn_loader.load_full();
    let (_, doc) = current!(app.editor);
    doc.detect_language(&loader);

    app.editor
        .set_theme(theme("'ui.selection' = {}\n'variable.parameter' = 'red'"))?;
    let highlighted = |app: &Application| {
        let (doc, theme) = (doc!(app.editor), &app.editor.theme);
        let syntax = doc.syntax().unwrap();
        let mut highlighter = syntax.highlighter(doc.text().slice(..), &loader, ..);
        let mut count = 0;
        while highlighter.next_event_offset() != u32::MAX {
            let (event, mut highlights) = highlighter.advance();
            if event == HighlightEvent::Push {
                count += highlights.any(|h| theme.scope(h) == "variable.parameter") as usize;
            }
        }
        count
    };
    // BUG: only the parameter itself is highlighted, not its two uses
    assert_eq!(highlighted(&app), 1);

    let (_, doc) = current!(app.editor);
    doc.detect_language(&loader);
    assert_eq!(highlighted(&app), 3);
    Ok(())
}

use std::io::Write;

use super::*;

use helix_core::Rope;
use helix_term::{compositor, job::Jobs, keymap::Keymaps, ui::EditorView};
use helix_view::{
    editor::LineNumber,
    graphics::{Color, Rect},
    input::Event,
    view::ViewPosition,
    Theme,
};
use tui::buffer::Buffer;

/// Renders a single view of a Rust file to a buffer of exactly the view's size,
/// so drawing outside of the view panics.
struct Scene {
    source: String,
    /// 1-based, like the line numbers in the gutter
    cursor_line: usize,
    /// 1-based first visible line. Scrolls just far enough to show the cursor if `None`.
    top_line: Option<usize>,
    /// Number of visual rows of `top_line` scrolled out of view
    vertical_offset: usize,
    width: u16,
    /// Height of the text area, without the statusline
    height: u16,
    scrolloff: usize,
    soft_wrap: bool,
    line_number: LineNumber,
    terminal_focused: bool,
    theme: &'static str,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            source: String::new(),
            cursor_line: 1,
            top_line: None,
            vertical_offset: 0,
            width: 60,
            height: 20,
            scrolloff: 5,
            soft_wrap: false,
            line_number: LineNumber::Absolute,
            terminal_focused: true,
            theme: "",
        }
    }
}

impl Scene {
    fn render(&self) -> anyhow::Result<Buffer> {
        let mut file = tempfile::Builder::new().suffix(".rs").tempfile()?;
        file.write_all(self.source.as_bytes())?;
        file.flush()?;

        let mut config = test_config();
        config.editor.scrolloff = self.scrolloff;
        config.editor.soft_wrap.enable = Some(self.soft_wrap);
        config.editor.line_number = self.line_number;

        let mut app = AppBuilder::new()
            .with_config(config)
            .with_file(file.path(), None)
            .build()?;
        let editor = &mut app.editor;

        let theme = format!("\"ui.selection\" = {{}}\n{}", self.theme);
        editor.set_theme(Theme::from(toml::from_str::<toml::Value>(&theme)?))?;

        let area = Rect::new(0, 0, self.width, self.height + 1);
        editor.resize(area);

        let (view, doc) = helix_view::current!(editor);
        assert!(doc.syntax().is_some(), "the Rust grammar must be available");
        let cursor = doc.text().line_to_char(self.cursor_line - 1);
        doc.set_selection(view.id, Selection::point(cursor));
        if let Some(top_line) = self.top_line {
            let anchor = doc.text().line_to_char(top_line - 1);
            doc.set_view_offset(
                view.id,
                ViewPosition {
                    anchor,
                    horizontal_offset: 0,
                    vertical_offset: self.vertical_offset,
                },
            );
        } else {
            view.ensure_cursor_in_view(doc, self.scrolloff);
        }

        let mut editor_view = EditorView::new(Keymaps::default());
        if !self.terminal_focused {
            use compositor::Component;
            let mut cx = compositor::Context {
                editor: &mut *editor,
                scroll: None,
                jobs: &mut Jobs::new(),
            };
            editor_view.handle_event(&Event::FocusLost, &mut cx);
        }

        let (view, doc) = helix_view::current_ref!(editor);
        let mut buffer = Buffer::empty(area);
        editor_view.render_view(editor, doc, view, area, &mut buffer, true);
        Ok(buffer)
    }

    /// The text area's rows as `<line number> <text>` with whitespace collapsed.
    fn rows(&self) -> anyhow::Result<Vec<String>> {
        let buffer = self.render()?;
        Ok((0..self.height)
            .map(|y| {
                let row: String = (0..self.width)
                    .map(|x| buffer[(x, y)].symbol.as_str())
                    .collect();
                row.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect())
    }
}

/// `depth` nested modules on the first lines, followed by `body` plain lines.
fn nested(depth: usize, body: usize) -> String {
    let mut source = String::new();
    for i in 0..depth {
        source.push_str(&format!("mod m{i} {{\n"));
    }
    for i in 0..body {
        source.push_str(&format!("const C{i}: u8 = 0;\n"));
    }
    source.push_str(&"}\n".repeat(depth));
    source
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_enclosing_lines_that_are_scrolled_out() -> anyhow::Result<()> {
    let rows = Scene {
        source: nested(3, 60),
        cursor_line: 40,
        top_line: Some(30),
        ..Default::default()
    }
    .rows()?;

    assert_eq!(rows[..3], ["1 mod m0 {", "2 mod m1 {", "3 mod m2 {"]);
    // the rest of the view is left alone
    assert_eq!(rows[3], "33 const C29: u8 = 0;");
    assert_eq!(rows[19], "49 const C45: u8 = 0;");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_nothing_while_the_context_is_visible() -> anyhow::Result<()> {
    let rows = Scene {
        source: nested(3, 60),
        cursor_line: 10,
        top_line: Some(1),
        ..Default::default()
    }
    .rows()?;

    assert_eq!(
        rows[..4],
        [
            "1 mod m0 {",
            "2 mod m1 {",
            "3 mod m2 {",
            "4 const C0: u8 = 0;"
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_lines_that_are_covered_by_other_headers() -> anyhow::Result<()> {
    // `m1` is the first visible line, but the header for `m0` is drawn over it
    let rows = Scene {
        source: nested(3, 60),
        cursor_line: 12,
        top_line: Some(2),
        ..Default::default()
    }
    .rows()?;

    assert_eq!(
        rows[..4],
        [
            "1 mod m0 {",
            "2 mod m1 {",
            "3 mod m2 {",
            "5 const C1: u8 = 0;"
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_repeat_visible_lines() -> anyhow::Result<()> {
    let mut source = "mod a {\n".to_string();
    source.push_str(&"\n".repeat(9));
    source.push_str("fn b() {\n");
    source.push_str(&"x;\n".repeat(20));
    source.push_str("}\n}\n");

    let rows = Scene {
        source,
        cursor_line: 15,
        top_line: Some(8),
        ..Default::default()
    }
    .rows()?;

    assert_eq!(rows[..4], ["1 mod a {", "9", "10", "11 fn b() {"]);
    assert_eq!(rows.iter().filter(|row| row.contains("fn b")).count(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_the_context_after_non_ascii_text() -> anyhow::Result<()> {
    let body = "x;\n".repeat(30);
    let source = format!(
        "// {}\nfn wrong() {{\n{body}}}\nfn right() {{\n{body}}}\n",
        "漢".repeat(100)
    );
    let line = 1 + Rope::from(source.as_str())
        .lines()
        .position(|line| line == "fn right() {\n")
        .unwrap();

    let rows = Scene {
        source,
        cursor_line: line + 20,
        top_line: Some(line + 10),
        ..Default::default()
    }
    .rows()?;

    assert_eq!(rows[0], format!("{line} fn right() {{"));
    assert_eq!(rows[1], format!("{} x;", line + 11));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn never_covers_the_cursor() -> anyhow::Result<()> {
    // more contexts than rows in any of the views
    let cursor_line = 40;
    for height in 1..=12 {
        for scrolloff in [0, 1, 5, 999] {
            let rows = Scene {
                source: nested(20, 60),
                cursor_line,
                height,
                scrolloff,
                ..Default::default()
            }
            .rows()?;

            assert!(
                rows.iter()
                    .any(|row| row.starts_with(&format!("{cursor_line} "))),
                "cursor covered with height {height} and scrolloff {scrolloff}: {rows:#?}"
            );
            let headers = rows.iter().filter(|row| row.contains("mod m")).count();
            assert_eq!(headers, scrolloff.min((height as usize - 1) / 2));
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_the_outermost_lines_when_limited() -> anyhow::Result<()> {
    let rows = Scene {
        source: nested(8, 60),
        cursor_line: 40,
        top_line: Some(30),
        scrolloff: 2,
        ..Default::default()
    }
    .rows()?;

    assert_eq!(
        rows[..3],
        ["1 mod m0 {", "2 mod m1 {", "32 const C23: u8 = 0;"]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn soft_wrap_does_not_repeat_visible_lines() -> anyhow::Result<()> {
    // line 3 wraps over several rows, so `fn c` is visible well below the headers
    let source = format!(
        "mod a {{\nmod b {{\n// {}\nfn c() {{\n{}}}\n}}\n}}\n",
        "word ".repeat(40),
        "x;\n".repeat(30)
    );
    let rows = Scene {
        source,
        cursor_line: 8,
        top_line: Some(3),
        width: 40,
        soft_wrap: true,
        ..Default::default()
    }
    .rows()?;

    assert_eq!(rows[..2], ["1 mod a {", "2 mod b {"]);
    assert!(rows[2].contains("word"), "{rows:#?}");
    assert_eq!(
        rows.iter().filter(|row| row.contains("fn c")).count(),
        1,
        "{rows:#?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn soft_wrap_shows_partially_hidden_lines() -> anyhow::Result<()> {
    // the first rows of the wrapped signature are scrolled out of view
    let source = format!(
        "fn first({}) {{\n{}}}\n",
        "argument: u8, ".repeat(20),
        "x;\n".repeat(30)
    );
    let rows = Scene {
        source,
        cursor_line: 8,
        top_line: Some(1),
        vertical_offset: 2,
        width: 40,
        soft_wrap: true,
        ..Default::default()
    }
    .rows()?;

    assert!(rows[0].starts_with("1 fn first("), "{rows:#?}");
    assert!(!rows[1].contains("fn first("), "{rows:#?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn line_numbers_follow_the_terminal_focus() -> anyhow::Result<()> {
    let scene = Scene {
        source: nested(1, 60),
        cursor_line: 40,
        top_line: Some(30),
        line_number: LineNumber::Relative,
        ..Default::default()
    };
    let rows = scene.rows()?;
    assert_eq!(rows[..2], ["39 mod m0 {", "9 const C29: u8 = 0;"]);

    let rows = Scene {
        terminal_focused: false,
        ..scene
    }
    .rows()?;
    assert_eq!(rows[..2], ["1 mod m0 {", "31 const C29: u8 = 0;"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn background_style() -> anyhow::Result<()> {
    let background = Color::Rgb(1, 1, 1);
    let cursorline = Color::Rgb(2, 2, 2);
    let context = Color::Rgb(3, 3, 3);

    for (theme, expected) in [
        (r##""ui.background" = { bg = "#010101" }"##, background),
        (
            r##"
            "ui.background" = { bg = "#010101" }
            "ui.cursorline" = { bg = "#020202" }
            "##,
            cursorline,
        ),
        (
            r##"
            "ui.background" = { bg = "#010101" }
            "ui.cursorline" = { bg = "#020202" }
            "ui.tscontext" = { bg = "#030303" }
            "##,
            context,
        ),
        // a style without a background keeps the editor background
        (
            r##"
            "ui.background" = { bg = "#010101" }
            "ui.tscontext" = { modifiers = ["bold"] }
            "##,
            background,
        ),
    ] {
        let scene = Scene {
            source: nested(1, 60),
            cursor_line: 40,
            top_line: Some(30),
            theme,
            ..Default::default()
        };
        let buffer = scene.render()?;
        // gutter, text and the empty space after it
        for x in 0..scene.width {
            assert_eq!(buffer[(x, 0)].bg, expected, "column {x} with {theme}");
        }
        assert_ne!(buffer[(scene.width - 1, 1)].bg, context);
    }
    Ok(())
}

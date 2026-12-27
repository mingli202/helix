//! Hidden assumptions about `Buffer`. See docs/assumptions/render.md.

use helix_tui::{buffer::Buffer, text::Spans};
use helix_view::graphics::{Rect, Style};

const WIDTH: u16 = 10;

fn line() -> Buffer {
    Buffer::empty(Rect::new(0, 0, WIDTH, 1))
}

// RENDER-20
#[test]
fn plain_print_functions_accept_the_full_width() {
    let mut buffer = line();
    buffer.set_spans(0, 0, &Spans::from("abc"), WIDTH);
    buffer.set_string_truncated(
        0,
        0,
        "abc",
        WIDTH as usize,
        |_| Style::default(),
        true,
        false,
    );
    assert_eq!(buffer[(0, 0)].symbol.as_str(), "a");
}

// RENDER-20
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Trying to access position outside the buffer")]
fn set_spans_truncated_panics_up_to_the_right_edge() {
    line().set_spans_truncated(0, 0, &Spans::from("abc"), WIDTH);
}

// RENDER-20
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Trying to access position outside the buffer")]
fn truncating_the_start_panics_up_to_the_right_edge() {
    line().set_string_truncated(
        0,
        0,
        "abc",
        WIDTH as usize,
        |_| Style::default(),
        false,
        true,
    );
}

// RENDER-20
#[test]
fn set_string_anchored_without_truncate_end_writes_on_the_next_row() {
    let mut buffer = Buffer::empty(Rect::new(0, 0, WIDTH, 2));
    let text = "0123456789next";
    buffer.set_string_anchored(0, 0, false, false, text, WIDTH as usize, |_| {
        Style::default()
    });
    assert_eq!(buffer[(0, 1)].symbol.as_str(), "n");
}

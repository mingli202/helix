//! Pins down hidden assumptions of the text editing core. See `docs/assumptions/text.md`.
//! Tests with a `BUG:` comment assert today's wrong behaviour. Update them when fixing the bug.

use std::{
    cell::Cell,
    panic::{catch_unwind, AssertUnwindSafe},
    rc::Rc,
    sync::mpsc,
    thread,
    time::Duration,
};

use helix_core::{
    auto_pairs::AutoPairs,
    doc_formatter::{DocumentFormatter, FormattedGrapheme, TextFormat},
    fuzzy::{fuzzy_match, MATCHER},
    increment, smallvec,
    surround::{self, get_surround_pos},
    syntax::config::AutoPairConfig,
    text_annotations::{InlineAnnotation, LineAnnotation, Overlay, TextAnnotations},
    textobject::{textobject_pair_surround, TextObject},
    visual_offset_from_block, Assoc, Position, Range, Rope, Selection, Transaction,
};

fn panics<T>(f: impl FnOnce() -> T) -> bool {
    catch_unwind(AssertUnwindSafe(f)).is_err()
}

/// Every formatted grapheme as `(shown text, line_idx)`, without the EOF grapheme.
fn format(text: &str, annotations: &TextAnnotations) -> Vec<(String, usize)> {
    let text = Rope::from(text);
    let text_fmt = TextFormat::default();
    let mut out: Vec<_> =
        DocumentFormatter::new_at_prev_checkpoint(text.slice(..), &text_fmt, annotations, 0)
            .map(|g| (g.raw.to_string(), g.line_idx))
            .collect();
    out.pop();
    out
}

fn shown(text: &str, annotations: &TextAnnotations) -> String {
    format(text, annotations)
        .into_iter()
        .map(|(shown, _)| shown)
        .collect()
}

// TEXT-01
#[test]
#[should_panic(expected = "out of range for changeset len 3")]
fn mapping_a_position_past_the_end_panics() {
    let doc = Rope::from("abc");
    let edit = Transaction::change(&doc, [(0, 0, Some("x".into()))].into_iter());
    assert_eq!(edit.changes().map_pos(3, Assoc::After), 4);
    edit.changes().map_pos(4, Assoc::After);
}

// TEXT-02
#[test]
fn stale_transaction_of_equal_length_edits_the_wrong_text() {
    let edit = Transaction::change(
        &Rope::from("foo bar"),
        [(0, 3, Some("X".into()))].into_iter(),
    );
    let mut newer = Rope::from("bar foo");
    assert!(edit.apply(&mut newer));
    assert_eq!(newer, "X foo");

    let mut longer = Rope::from("foo bar!");
    assert!(!edit.apply(&mut longer));
}

// TEXT-04
#[test]
fn surround_on_the_last_character_of_the_text_finds_nothing() {
    let on_closing = Range::new(2, 3);
    let inside = |text: &str| {
        let text = Rope::from(text);
        let object = TextObject::Inside;
        textobject_pair_surround(None, text.slice(..), on_closing, object, '(', 1)
    };
    assert_eq!(inside("(a)\n"), Range::new(1, 2));
    // BUG: only the missing final newline makes this one fail.
    assert_eq!(inside("(a)"), on_closing);
    assert_eq!(
        get_surround_pos(
            None,
            Rope::from("(a)").slice(..),
            &on_closing.into(),
            Some('('),
            1
        ),
        Err(surround::Error::RangeExceedsText)
    );
}

// TEXT-05
#[test]
fn annotation_inside_a_grapheme_blocks_the_rest_of_its_layer() {
    let render = |first| {
        let hints = [
            InlineAnnotation::new(first, "<1>"),
            InlineAnnotation::new(4, "<2>"),
        ];
        let mut annotations = TextAnnotations::default();
        annotations.add_inline_annotations(&hints, None);
        shown("\r\nabcd", &annotations)
    };
    assert!(render(2).ends_with("<1>ab<2>cd"));
    // Position 1 is between `\r` and `\n`.
    if cfg!(debug_assertions) {
        assert!(panics(|| render(1)));
    } else {
        assert!(render(1).ends_with("abcd"));
    }
}

// TEXT-06
#[test]
fn decimal_increment_counts_separators_twice() {
    // BUG: should be `00_001`, like the hex result.
    assert_eq!(increment::integer("00_000", 1).as_deref(), Some("0_001"));
    assert_eq!(
        increment::integer("0x00_000", 1).as_deref(),
        Some("0x00_001")
    );
    // BUG: must not panic.
    assert!(panics(|| increment::integer("0___1", 1)));
}

// TEXT-08
#[test]
fn transform_iter_keeps_the_primary_index_by_number() {
    let selection = || {
        Selection::new(
            smallvec![Range::new(0, 3), Range::new(10, 13), Range::new(20, 23)],
            2,
        )
    };
    let split = selection().transform_iter(|r| (r.from()..r.to()).map(|i| Range::new(i, i + 1)));
    // BUG: the primary range was 20..23, the new primary comes from 0..3.
    assert_eq!(split.primary(), Range::new(2, 3));

    // Dropping a range leaves the index out of bounds.
    assert!(panics(|| {
        selection().transform_iter(|r| (r.from() != 20).then_some(r).into_iter())
    }));
    // Dropping all of them gives an empty selection.
    let empty = Selection::point(0).transform_iter(|_| std::iter::empty());
    assert_eq!(empty.len(), 0);
    assert!(panics(|| empty.primary()));
}

// TEXT-12
#[test]
fn unsorted_changes_are_only_caught_in_debug_builds() {
    let doc = Rope::from("abcdef");
    let sorted = [(1, 2, None), (4, 5, Some("XX".into()))];
    let mut unsorted = sorted.clone();
    unsorted.reverse();

    let mut text = doc.clone();
    assert!(Transaction::change(&doc, sorted.into_iter()).apply(&mut text));
    assert_eq!(text, "acdXXf");

    let unsorted = || Transaction::change(&doc, unsorted.clone().into_iter());
    if cfg!(debug_assertions) {
        assert!(panics(unsorted));
    } else {
        let mut text = doc.clone();
        assert!(unsorted().apply(&mut text));
        // `c` was deleted instead of `b`
        assert_eq!(text, "abdXXf");
    }
}

// TEXT-12
#[test]
fn surround_positions_of_nested_cursors_are_not_sorted() {
    let text = Rope::from("(a(b)c)");
    let cursors = Selection::new(smallvec![Range::new(1, 2), Range::new(3, 4)], 0);
    assert_eq!(
        get_surround_pos(None, text.slice(..), &cursors, Some('('), 1),
        Ok(vec![0, 6, 2, 4])
    );
}

// TEXT-13
#[test]
fn insert_at_eof_on_an_empty_transaction_inserts_at_the_start() {
    let doc = Rope::from("abc");
    let edit = Transaction::new(&doc).insert_at_eof("X".into());
    let mut text = doc.clone();
    assert!(edit.apply(&mut text));
    assert_eq!(text, "Xabc");
    // and it cannot be undone
    assert!(!edit.invert(&doc).apply(&mut text));
    assert_eq!(text, "Xabc");

    // It works once the operations reach the end of the document.
    let edit = Transaction::delete(&doc, [(2, 3)].into_iter()).insert_at_eof("X".into());
    let mut text = doc;
    assert!(edit.apply(&mut text));
    assert_eq!(text, "abX");
}

// TEXT-14
#[test]
fn line_annotation_that_returns_the_same_anchor_is_called_forever() {
    struct Stuck(Rc<Cell<usize>>);
    impl LineAnnotation for Stuck {
        fn reset_pos(&mut self, char_idx: usize) -> usize {
            char_idx
        }
        fn process_anchor(&mut self, grapheme: &FormattedGrapheme) -> usize {
            self.0.set(self.0.get() + 1);
            assert!(self.0.get() < 1000, "stuck");
            grapheme.char_idx
        }
        fn insert_virtual_lines(&mut self, _: usize, _: Position, _: usize) -> Position {
            Position::new(0, 0)
        }
    }
    let calls = Rc::new(Cell::new(0));
    let mut annotations = TextAnnotations::default();
    annotations.add_line_annotation(Box::new(Stuck(calls.clone())));
    assert!(panics(|| format("ab", &annotations)));
    assert_eq!(calls.get(), 1000);
}

// TEXT-15
#[test]
fn second_traversal_moves_the_annotation_cursor_of_the_first() {
    let text = Rope::from("abcdef");
    let hints = [
        InlineAnnotation::new(2, "<1>"),
        InlineAnnotation::new(4, "<2>"),
    ];
    let mut annotations = TextAnnotations::default();
    annotations.add_inline_annotations(&hints, None);
    assert_eq!(shown("abcdef", &annotations), "ab<1>cd<2>ef");

    let text_fmt = TextFormat::default();
    let mut outer =
        DocumentFormatter::new_at_prev_checkpoint(text.slice(..), &text_fmt, &annotations, 0);
    let mut seen = outer.next().unwrap().raw.to_string();
    visual_offset_from_block(text.slice(..), 0, 6, &text_fmt, &annotations);
    seen.extend(outer.map(|g| g.raw.to_string()));
    assert_eq!(seen.trim_end(), "abcdef");
}

// TEXT-16
#[test]
fn overlays_change_line_counting_and_must_not_be_empty() {
    let last_line = |overlay| {
        let overlays = [overlay];
        let mut annotations = TextAnnotations::default();
        annotations.add_overlay(&overlays, None);
        let graphemes = format("a\nb\nc", &annotations);
        graphemes.last().unwrap().1
    };
    assert_eq!(last_line(Overlay::new(0, "X")), 2);
    // Covering a line break loses a line, drawing one adds a line.
    assert_eq!(last_line(Overlay::new(1, "X")), 1);
    assert_eq!(last_line(Overlay::new(2, "\n")), 3);
    assert!(panics(|| last_line(Overlay::new(1, ""))));

    // An empty inline annotation is fine.
    let hints = [InlineAnnotation::new(1, "")];
    let mut annotations = TextAnnotations::default();
    annotations.add_inline_annotations(&hints, None);
    assert_eq!(shown("ab", &annotations), "ab");
}

// TEXT-17. The only test that may use the matcher: its thread never releases the lock.
#[test]
fn fuzzy_matcher_keeps_its_config_and_deadlocks_when_nested() {
    MATCHER.lock().config.prefer_prefix = true;
    assert!(MATCHER.lock().config.prefer_prefix);

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let items = ["a"].into_iter().inspect(|_| {
            tx.send("entered").unwrap();
            fuzzy_match("a", ["a"], false);
            tx.send("nested call returned").unwrap();
        });
        fuzzy_match("a", items, false);
    });
    assert_eq!(rx.recv(), Ok("entered"));
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
}

// TEXT-18
#[test]
fn overlapping_auto_pairs_depend_on_map_order() {
    let opens = |pairs: &AutoPairs| pairs.get('“').unwrap().open == '“';
    assert!(opens(&AutoPairs::new([('„', '“'), ('“', '”')].iter())));
    assert!(!opens(&AutoPairs::new([('“', '”'), ('„', '“')].iter())));

    // BUG: a user's table goes through a `HashMap`, so the same config gives both results.
    let from_config = || {
        let config = AutoPairConfig::Pairs([('„', '“'), ('“', '”')].into_iter().collect());
        opens(&Option::<AutoPairs>::from(config).unwrap())
    };
    let results: Vec<_> = (0..200).map(|_| from_config()).collect();
    assert!(results.contains(&true) && results.contains(&false));
}

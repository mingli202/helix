# Text editing core

Hidden assumptions in `helix-core` (positions, transactions, selections, text objects, annotations) and in the path
helpers of `helix-stdx`. None of them is specific to this fork. Tests with a `BUG:` comment assert today's
wrong behaviour, so a fix must update them.

## Every stored position must be inside the document at the next edit, or that edit crashes the editor

`ChangeSet::update_positions` and `map_pos` in `helix-core/src/transaction.rs` panic with "Positions [..] are out of
range for changeset len N" when a position is past the end of the old text. `Document::apply_impl` in
`helix-view/src/document.rs` maps scroll anchors, diagnostics, inlay hints and document highlights through every edit.
Hooks do the same for links (`helix-term/src/handlers/document_links.rs`, `register_hooks`) and color swatches
(`document_colors.rs`, `register_hooks`).

No setter checks bounds. `Document::set_document_highlights` accepts anything, and the crash comes later, on an unrelated
key press. Server results for links, swatches and highlights are converted against the text at request time and stored by
a later callback that does not check the document version. A large deletion handled in between can leave such a position
past the end. That race was not reproduced here.

When you store positions, compute them on the current text or compare `doc.version()` first. When you add a new list of
positions to `Document`, map it in `apply_impl` or in a `DocumentDidChange` hook.

**Confirmed by:** test `highlight_past_the_end_panics_on_the_next_key` in `helix-term/tests/assumptions_text.rs`, test
`mapping_a_position_past_the_end_panics` in `helix-core/tests/assumptions_text.rs`

## A stale transaction is not refused: it panics or edits the wrong place

`Document::apply` returns a `bool`, which looks like a safe refusal. `ChangeSet::apply` only compares the text length.
If the length differs, it returns `false`, but `Document::apply_inner` ignores that and calls `ChangeSet::compose`, which
asserts equal lengths and panics. If the length is the same, the edit lands at the old offsets and returns `true`.

Any code that builds a transaction and applies it later must remember `doc.version()` and compare it before applying.
`make_format_callback` in `helix-term/src/commands.rs` shows how. No unguarded caller was found.

**Confirmed by:** test `applying_a_stale_transaction_panics_or_edits_the_wrong_place` in
`helix-view/tests/assumptions_text.rs`, test `stale_transaction_of_equal_length_edits_the_wrong_text` in
`helix-core/tests/assumptions_text.rs`

## The `.editorconfig` parser assumes that section headers with brackets are ASCII

**Known bug:** `is_glob_relative` in `helix-core/src/editor_config.rs` finds `]` relative to `open`, but adds the result to
`idx`. With non-ASCII text before the bracket the next slice can start inside a character, which panics. Every section
header goes through this function while the file is parsed.

Steps: put `[naïve[ab].txt]` in an `.editorconfig`, then open any file in that folder or below. The editor crashes, unless
a closer `.editorconfig` with `root = true` stops the search. The offset should be `open + close`.

**Confirmed by:** test `non_ascii_editorconfig_section_panics_on_open` in `helix-term/tests/assumptions_text.rs`

## Decimal increment assumes the separators are still in the number

**Known bug:** in `increment` in `helix-core/src/increment/integer.rs`, the decimal branch measures `word`, which already
has its underscores removed, and then subtracts the number of underscores again. The branch for hex, octal and binary
starts from the original text and is right.

Steps: select `00_000` and press `Ctrl-a`. You get `0_001` instead of `00_001`. Select `0___1` and press `Ctrl-a`: the
editor crashes, in debug and release builds. Remove the subtraction from the decimal branch only.

**Confirmed by:** test `decimal_increment_counts_separators_twice` in `helix-core/tests/assumptions_text.rs`

## Annotations must sit exactly on a grapheme start

**Known bug:** `Layer::consume` in `helix-core/src/text_annotations.rs` moves on only when the formatter asks for exactly
the annotation's position. The formatter asks only for positions where a grapheme starts. An annotation inside a grapheme
(between `\r` and `\n`, or inside a combining sequence) panics in a debug build. In a release build it blocks its layer,
so every later annotation of that layer is not drawn.

Jump labels already do this. `jump_to_word` in `helix-term/src/commands.rs` uses word motions, which can stop inside a
grapheme in some scripts.

Steps: in the line `न्दीमा hello world foo bar`, put the cursor on `bar` and press `gw`. A debug build crashes. A release
build shows no labels on `hello world foo`.

Align positions with `ensure_grapheme_boundary_prev` before you create an `InlineAnnotation` or `Overlay`. This also
applies to positions that come from a language server.

**Confirmed by:** test `jump_label_inside_a_grapheme_breaks_the_labels_after_it` in
`helix-term/tests/assumptions_text.rs`, test `annotation_inside_a_grapheme_blocks_the_rest_of_its_layer` in
`helix-core/tests/assumptions_text.rs` (both run with and without debug assertions)

## Edits passed to `Transaction::change` must be sorted, and only debug builds check

`ChangeSet::from_changes` in `helix-core/src/transaction.rs` uses `debug_assert!` for order and overlap. In a release build
the subtraction wraps around and the wrong text can be deleted, without any error. For "abcdef", deleting `b` and
replacing `e` with `XX` in the wrong order deletes `c` instead.

`surround::get_surround_pos` in `helix-core/src/surround.rs` is an easy trap. For nested cursors its result is not sorted,
and its doc comment does not say so. `surround_replace` and `surround_delete` in `helix-term/src/commands.rs` sort it
first. Sort any list of edits you did not produce in order.

**Confirmed by:** tests `unsorted_changes_are_only_caught_in_debug_builds` (run with and without debug assertions) and
`surround_positions_of_nested_cursors_are_not_sorted` in `helix-core/tests/assumptions_text.rs`

## `insert_at_eof` works only if the transaction already reaches the end

`Transaction::insert_at_eof` in `helix-core/src/transaction.rs` just appends an insert after the existing operations.
`Transaction::new` stores no operations at all, only the length, so `Transaction::new(&doc).insert_at_eof("X")` on "abc"
gives "Xabc". The result also cannot be inverted correctly. In a `Document` it panics, because even the cursor is outside
of the empty changeset.

The only caller, `delete_by_selection_insert_mode` in `helix-term/src/commands.rs`, is safe because
`Transaction::delete_by_selection` covers the whole text. For a new use, build the insert with `Transaction::insert` or
`Transaction::change` at `len_chars()`.

**Confirmed by:** test `insert_at_eof_on_an_empty_transaction_inserts_at_the_start` in
`helix-core/tests/assumptions_text.rs`, test `insert_at_eof_on_an_empty_transaction_panics_in_a_document` in
`helix-view/tests/assumptions_text.rs`

## The fuzzy matcher is one global lock, held while the caller's code runs

`fuzzy_match` in `helix-core/src/fuzzy.rs` locks `MATCHER` and then pulls items from the caller's iterator.
`Picker::render_picker` in `helix-term/src/ui/picker.rs` holds the lock while it calls each column's `format`. The lock is
not re-entrant. If an iterator or a column formatter calls `fuzzy_match`, the editor freezes for good.

The matcher also keeps the last user's settings. `Completion::score` in `helix-term/src/ui/completion.rs` turns on
`prefer_prefix`. If you lock `MATCHER` yourself, set `config` first, as all current users do.

**Confirmed by:** test `fuzzy_matcher_keeps_its_config_and_deadlocks_when_nested` in
`helix-core/tests/assumptions_text.rs`

## A `LineAnnotation` must return an anchor after the current grapheme

`TextAnnotations::process_virtual_text_anchors` in `helix-core/src/text_annotations.rs` loops until the next anchor is past
the current grapheme. If `process_anchor` returns the same position again, for example because two items share it, the
editor hangs while drawing. The doc of `skip_concealed_anchors` mentions the rule, the doc of `process_anchor` does not.
Handle all items at a position in one call, then return a later one or `usize::MAX`.

The only implementation, `InlineDiagnostics` in `helix-view/src/annotations/diagnostics.rs`, does this. It also needs
`Document::diagnostics` sorted by range, because it uses binary search. Unsorted diagnostics do not hang it, but some are
not drawn. `replace_diagnostics` and `apply_impl` in `helix-view/src/document.rs` keep them sorted.

**Confirmed by:** test `line_annotation_that_returns_the_same_anchor_is_called_forever` in
`helix-core/tests/assumptions_text.rs`. The part about sorted diagnostics is a code trace, because the field is private to
`helix-view` and its setter always sorts.

## One `TextAnnotations` cannot serve two traversals at once

`&TextAnnotations` looks read-only, but its layers hold a cursor in a `Cell`. `DocumentFormatter::new_at_prev_checkpoint`,
`collect_overlay_highlights` and the position helpers in `helix-core/src/position.rs`, such as `visual_offset_from_block`,
reset it. If you call one of them inside a formatter loop with the same annotations, the outer loop loses its remaining
hints, or a debug build panics. Finish one traversal first, or build a second `TextAnnotations`.

**Confirmed by:** test `second_traversal_moves_the_annotation_cursor_of_the_first` in
`helix-core/tests/assumptions_text.rs`

## An overlay must not cover a line break, add one, or be empty

`DocumentFormatter` in `helix-core/src/doc_formatter.rs` swaps in the overlay before it decides whether a line ended. Line
numbers therefore follow the text shown, not the document. An overlay on a newline makes every later `line_idx` one too
small. An overlay with "\n" makes it one too large. Gutters and line decorations then use the wrong line. An empty overlay
panics in `grapheme_width` in `helix-core/src/graphemes.rs`, although an empty `InlineAnnotation` is fine.

This matters if you use overlays to fold or conceal text. Nothing does so today.

**Confirmed by:** test `overlays_change_line_counting_and_must_not_be_empty` in `helix-core/tests/assumptions_text.rs`

## Text objects assume that the file ends with a newline

**Known bug:** several checks treat an end equal to the text length as out of range, although ends are exclusive. The
command then does nothing.

- `find_nth_pairs_pos` in `helix-core/src/surround.rs` fails if the selection includes the last character. In `(ab)`
  without a final newline, `mi(` on the `)` does nothing. `get_surround_pos` returns an error for the same case, so `md(`
  and `mr(` fail too.
- `textobject_treesitter` in `helix-core/src/textobject.rs` and `goto_treesitter_object` in
  `helix-core/src/movement.rs` fail if the object itself ends at the end of the file.

Steps: in a Rust buffer with `fn a() {}`, newline, `fn b() {}` and no final newline, press `]f` on the first line or `maf` on
`b`. The selection does not change. With a final newline both work.

**Confirmed by:** test `next_function_is_unreachable_without_a_final_newline` in
`helix-term/tests/assumptions_text.rs`, test `surround_on_the_last_character_of_the_text_finds_nothing` in
`helix-core/tests/assumptions_text.rs`

## `transform_iter` keeps the primary selection by number, so it must return one range per input

**Known bug:** `Selection::transform_iter` in `helix-core/src/selection.rs` leaves `primary_index` unchanged. If ranges are
split, the index points at a piece of an earlier selection. `select_all_children` and `select_all_siblings` in
`helix-core/src/object.rs` split ranges. If the closure returns fewer ranges, `normalize` can panic, or the result is an
empty `Selection`, whose `primary` panics.

Steps: in a JSON buffer, select `[1,2,3]` and `[4,5,6]` on two lines, with the second one primary. Press `Alt-I`. The primary
selection is now `2`, and the view follows it. To fix it, compute the new index from the number of ranges returned for the
selections before the primary one.

**Confirmed by:** test `selecting_all_children_moves_the_primary_to_another_selection` in
`helix-term/tests/assumptions_text.rs`, test `transform_iter_keeps_the_primary_index_by_number` in
`helix-core/tests/assumptions_text.rs`

## Comparing two ranges also compares the remembered column

**Known bug:** `Range` in `helix-core/src/selection.rs` derives `PartialEq`, which includes `old_visual_position`. Vertical
moves set that field. Two ranges with the same anchor and head can therefore be unequal. `JumpList::push_impl` and
`JumpList::backward` in `helix-view/src/view.rs` use `==` to skip duplicates and the current position.

Steps: in a file with six lines, type `5gg`, `Ctrl-s`, `j`, `k`, `Ctrl-o`. The cursor stays on line 5 and needs a second
`Ctrl-o`. Without `jk` the first one works. To ask "is this the same place", compare `anchor` and `head`.

**Confirmed by:** test `jump_back_does_nothing_after_a_vertical_move` in `helix-term/tests/assumptions_text.rs`

## `path::normalize` needs an absolute path without symlinks

**Known bug:** `normalize` in `helix-stdx/src/path.rs` drops a leading `..` on Unix, so `../helix/runtime` becomes
`helix/runtime`. `prioritize_runtime_dirs` in `helix-loader/src/lib.rs` passes `HELIX_RUNTIME` to it without making it
absolute. With `HELIX_RUNTIME=../helix/runtime` the wrong folder is searched, and the other runtime folders are used without
a message. Use `path::canonicalize` for a path that may be relative.

`path::canonicalize` in the same file does not resolve symlinks either, unlike the function of that name in `std`.
`Editor::document_by_path` in `helix-view/src/editor.rs` compares plain paths. A file opened through a symlink and directly
gives two buffers. The second one to save is refused with "file modified by an external process", and `:w!` then
overwrites the first one's changes.

**Confirmed by:** test `relative_helix_runtime_loses_its_leading_parent_component` in
`helix-loader/tests/assumptions_text.rs`, test `normalize_drops_a_leading_parent_component` in
`helix-stdx/tests/assumptions_text.rs`, test `a_symlink_and_its_target_are_separate_buffers` in
`helix-term/tests/assumptions_text.rs`

## Each place picks its own meaning for a diagnostic without severity

**Known bug:** the severity field is optional in LSP, and `Document::lsp_diagnostic_to_diagnostic` also turns unknown values
into `None`. Every reader then has its own default:

- `Diagnostic::severity` in `helix-core/src/diagnostic.rs` says warning. Inline diagnostics use this.
- `Severity::default` in the same file says hint.
- The gutter (`diagnostic` in `helix-view/src/gutter.rs`) paints it as a warning, but ranks it below a hint.
- The status line (`render_diagnostics` in `helix-term/src/ui/statusline.rs`) counts it as a hint. Hints are not shown there
  by default, so it is not counted anywhere visible.
- The diagnostics picker (`helix-term/src/commands/lsp.rs`) sorts it as a hint and shows no label.
- The text underline (`helix-term/src/ui/editor.rs`) uses the plain `diagnostic` style.
- The `diagnostic-severity` language setting does not filter it out, even when set to `error`.

If a server omits the severity, you see a warning in the gutter that the status line does not count. In new code use
`Diagnostic::severity()`, not the raw field.

**Confirmed by:** test `diagnostic_severity_filter_lets_a_missing_severity_through` in
`helix-view/tests/assumptions_text.rs`, test `statusline_counts_a_missing_severity_as_hint` in
`helix-term/tests/assumptions_text.rs`. The gutter, picker and underline are a code trace, because the gutter and the picker
need a running language server.

## An auto-pair character must belong to one pair only

**Known bug (only with such a config):** `AutoPairs::new` in `helix-core/src/auto_pairs.rs` stores each pair under both of its
characters, and the last one wins. The user's table (`AutoPairConfig::Pairs` in `helix-core/src/syntax/config.rs`) is a
`HashMap` with a random order. With `'„' = '“'` and `'“' = '”'`, typing `“` opens a pair or only closes the German one. The
result can change each time the config is loaded. There is no warning about the overlap.

**Confirmed by:** test `overlapping_auto_pairs_depend_on_map_order` in `helix-core/tests/assumptions_text.rs`

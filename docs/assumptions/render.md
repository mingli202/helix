# Rendering, themes and config

What the drawing code, the theme loader and the config loader silently rely on. Unless noted otherwise, the behaviour comes from upstream Helix.

## `:set mouse false` does not release the mouse, and other terminal options are ignored until a restart

**Known bug:** `TerminaBackend::reconfigure` in `helix-tui/src/backend/termina.rs` first swaps in the new config and then calls `disable_mouse_capture`. That function only acts if the config says that the mouse is on, and it now says off. So nothing is sent to the terminal. The same check runs again on exit (`restore`), so the shell is left with mouse reporting on. Steps: start `hx`, run `:set mouse false`, quit, click in the terminal.

Two more options have no effect at runtime, without an error: `kitty-keyboard-protocol` is only read in `TerminaBackend::new`, and `undercurl` can be turned on but not off.

A new field in `terminal::Config` (`helix-tui/src/terminal.rs`) compiles without being applied on reload. Handle it in `reconfigure` of every backend. The test backend's `reconfigure` does nothing, so integration tests will not notice.

**Confirmed by:** command: ran the real `hx` in a pseudo-terminal and recorded its output. After `:set mouse true` it sends `CSI ? 1000 h`. After `:set mouse false`, and on quit, it never sends `CSI ? 1000 l`. If the option is left alone, it does so on quit. After `:set kitty-keyboard-protocol disabled` the keyboard flags are not popped until quit. After `:set undercurl false` new curly underlines are still drawn.

## A theme without `ui.selection` turns off all syntax highlighting, and nobody is told

**Known bug:** Highlighting only works after `Loader::set_scopes` (`helix-core/src/syntax.rs`) was called. Its only caller is `Editor::set_theme_impl` (`helix-view/src/editor.rs`), which returns an error first if the theme has no `ui.selection` key. `load_configured_theme` in `helix-term/src/application.rs` drops that error, without even a log line. On `:config-reload`, `refresh_config` has already installed a new language loader by then, and it has no scopes.

Steps: put a theme with only `keyword = "blue"` in your `themes` directory and select it in `config.toml`. At startup or after `:config-reload` you get the default interface colors, plain uncolored code, and at most "Config refreshed". `:theme <name>` does show the error.

Any code that stores a new loader in `Editor::syn_loader` has to call `set_theme` afterwards and handle its error.

**Confirmed by:** test `theme_without_ui_selection_silently_disables_highlighting` in `helix-term/tests/assumptions_render.rs`

## Reloading with SIGUSR1 only does half of a reload

**Known bug:** There are two functions called `refresh_config`. The one in `Application` (`helix-term/src/application.rs`) stores the new config. The one in `Editor` (`helix-view/src/editor.rs`) updates everything that was copied out of the config: auto pairs, the gutters of each view, inlay hints, the idle timer, and the hooks on `ConfigDidChange` (word index, document highlights, code action hints). `handle_config_events` calls both, `handle_signals` only the first.

Steps: set `gutters = ["line-numbers"]` and `auto-pairs = false`, then run `pkill -USR1 hx`. The status says "Config refreshed", but both keep their old value. Options that are read directly from the config do change. The book says that the signal and `:config-reload` are equivalent.

Go through `handle_config_events(ConfigEvent::Refresh)` instead of calling `Application::refresh_config`. If you cache another value from the config, update it in `Editor::refresh_config`.

**Confirmed by:** test `sigusr1_only_does_half_of_a_config_reload` in `helix-term/tests/assumptions_render.rs`

## Lists in a workspace config are added to the global ones instead of replacing them

**Known bug:** `Config::load` (`helix-term/src/config.rs`) merges the `[editor]` tables with `merge_toml_values` (`helix-loader/src/lib.rs`). Its list branch was made for `[[language]]` entries, which are matched by `name`. Items without a name are always appended.

With `shell = ["zsh", "-c"]` in the global file and `shell = ["bash", "-c"]` in `.helix/config.toml`, `:sh` runs `zsh -c bash -c ...`. `rulers`, `gutters` and the statusline lists behave the same, so a workspace can add elements but never remove one. Only trusted workspaces are affected.

If you change the merge, keep it for `languages.toml`, which uses the same function.

**Confirmed by:** test `workspace_config_lists_are_appended_to_the_global_ones` in `helix-term/tests/assumptions_render.rs`

## Without a global config file the workspace config is never read

**Known bug:** `Config::load` can handle a missing global file, but `Config::load_default` (`helix-term/src/config.rs`) returns the "not found" error before it uses the workspace file. `main` turns that error into the default config.

Steps: on a machine without `config.toml`, open a trusted project that has a `.helix/config.toml`. Its settings are ignored without a message. `:config-reload` then fails with "Failed to load config: No such file or directory", which looks as if the workspace file were missing. An empty global file fixes it.

**Confirmed by:** test `workspace_config_is_ignored_without_a_global_one` in `helix-term/tests/assumptions_render.rs`

## Context headers are only paint: clicks and jump labels still use the lines hidden under them

**Known bug**, specific to this fork: `EditorView::render_view` (`helix-term/src/ui/editor.rs`) draws the headers over rows that already show other lines. Everything that maps a row to a line does not know this: `pos_at_screen_coords` and `pos_at_visual_coords` in `helix-view/src/view.rs`, `handle_mouse_event` in `helix-term/src/ui/editor.rs`, and `jump_to_word` in `helix-term/src/commands.rs`.

Steps: scroll into a long function until its first line is pinned to the top. Clicking the pinned text moves the cursor to the hidden line below it. Clicking its line number sets a breakpoint on that hidden line. `gw` gives labels to words on hidden lines, where nobody can see them.

New code that turns rows into lines, or that draws on the top rows before the headers, has the same problem.

**Confirmed by:** tests `clicking_a_context_header_hits_the_line_hidden_under_it` and `jump_labels_are_given_to_lines_hidden_by_context_headers` in `helix-term/tests/assumptions_render.rs`

## `gutter_coords_at_screen_coords` accepts the whole view, not just the gutter

**Known bug:** The doc comment of `View::gutter_coords_at_screen_coords` (`helix-view/src/view.rs`) promises `None` outside the gutter. It only checks that the cell is inside the view, including the statusline.

Steps: left-click the statusline of a file. A breakpoint appears on the line just below the last visible one. A right-click there moves the cursor to that line, and asks for a condition if the line has a breakpoint.

Text clicks only work because `handle_mouse_event` (`helix-term/src/ui/editor.rs`) tries `pos_and_view` first. If you swap the two checks for the left button, every click in the text toggles a breakpoint.

**Confirmed by:** test `clicking_the_statusline_sets_a_breakpoint_on_a_hidden_line` in `helix-term/tests/assumptions_render.rs`; code trace for the order of the checks and the right button

## The rows for inline diagnostics are reserved in one crate and drawn in another

`InlineDiagnostics::insert_virtual_lines` (`helix-view/src/annotations/diagnostics.rs`) reserves the rows. `draw_diagnostic` and `draw_multi_diagnostics` (`helix-term/src/ui/text_decorations/diagnostics.rs`) fill them. Both wrap the message on their own, so text, width and config have to be the same. Nothing checks that. If drawing needs more rows, the diagnostic runs into the next line of code. That would happen, for example, if you added the source to the drawn message only.

**Known bug:** The widths already differ. The first side passes the column of the diagnostic to `text_fmt`, the second one passes the column where the text starts, which is `prefix-len + 1` further right. If the end of a message fits into the wider space but not into the narrower one, its last word is drawn on the next line of code.

Change both sides together. Also note that `max_diagnostic_start` subtracts without a check, so it needs a config that went through `prepare` with the same width.

**Confirmed by:** test `inline_diagnostics_reserve_and_draw_with_different_widths` in `helix-term/tests/assumptions_render.rs`

## A `Highlight` is only valid for the theme that was last passed to `set_theme`

A `Highlight` is an index into the theme's list of styles. The syntax loader hands out indices for the scopes it got in `Editor::set_theme_impl` (`helix-view/src/editor.rs`). `Theme::highlight` (`helix-view/src/theme.rs`) uses them without a check.

`Editor::theme` is a public field, and drawing functions accept any theme. If you assign the field directly, draw code with an old copy of a theme, or keep a `Highlight` after a theme change, you get wrong colors. If the theme has fewer entries, the editor panics. Always use `set_theme` or `set_theme_preview`.

**Confirmed by:** test `replacing_the_theme_without_set_theme_panics` in `helix-term/tests/assumptions_render.rs`

## `scrolloff` controls the context headers, and one formula in two files keeps them off the cursor

Specific to this fork. `EditorView::render_view` (`helix-term/src/ui/editor.rs`) draws at most `count_limit` headers. This has to equal `scrolloff_top` in `View::offset_coords_to_in_view_center` (`helix-view/src/view.rs`), the number of rows the cursor is kept out of. If the one in `view.rs` gets smaller, for example in an upstream merge, the headers cover the cursor line.

There is no other option for headers. `scrolloff = 0` turns them off, and `scrolloff = 2` shows only the two outermost lines, not the function you are in. The book does not say so.

The older test `never_covers_the_cursor` does not notice a change in `view.rs`, because its cursor is always near the bottom.

**Confirmed by:** test `scrolling_up_keeps_the_cursor_below_the_context_headers` in `helix-term/tests/assumptions_render.rs`. It fails when `scrolloff_top` is set to 0 in a copy of the repo.

## One bad palette entry throws away the whole palette

**Known bug:** `ThemePalette::try_from` (`helix-view/src/theme.rs`) stops at the first entry it cannot parse. `build_theme_values` then falls back to the default palette, so every style that uses a custom color loses it. The theme still loads, and only the log mentions it.

Steps: add `alias = "red"` to the `[palette]` of a theme that uses its own color names. Palette values must be `#hex` or an ANSI index. Color names are not allowed there, not even built-in ones.

**Confirmed by:** test `one_bad_palette_entry_drops_the_whole_palette` in `helix-term/tests/assumptions_render.rs`

## Misspelled keys are ignored in some `[editor]` tables

**Known bug:** Most config tables reject unknown keys, so users expect a message for a typo. Some structs in `helix-view/src/editor.rs` lack `deny_unknown_fields`: `AutoSave`, `IndentGuidesConfig`, `BufferPickerConfig`, `WhitespaceConfig`, `WhitespaceCharacters`, and the table form of `WhitespaceRender`. For example `auto-save.focus_lost = true` (it should be `focus-lost`) loads without a message and never saves.

The attribute on the wrapper enum `AutoSaveToml` does not reach the struct inside it. Put it on the struct.

**Confirmed by:** test `unknown_keys_are_ignored_in_some_editor_tables` in `helix-term/tests/assumptions_render.rs`

## `:theme` and startup disagree on whether the terminal has true color

**Known bug:** `load_configured_theme` (`helix-term/src/application.rs`) also accepts the terminal's own answer to a query. The `theme` command (`helix-term/src/commands/typed.rs`) only looks at the config and the environment.

Steps: use a terminal that supports true color but has no `COLORTERM`, which is common over ssh. An RGB theme from the config loads, but `:theme` with the same name fails with "theme requires true color support". `true-color = true` in the config avoids it.

**Confirmed by:** command: ran the real `hx` with `theme = "gruvbox"` in a pseudo-terminal that answers the query, with `TERM=xterm-256color` and no `COLORTERM`. Startup draws the gruvbox background, `:theme gruvbox` prints the error. With `COLORTERM=truecolor` there is no error.

## A switch between light and dark mode is forgotten if the theme is not adaptive

**Known bug:** `handle_terminal_events` (`helix-term/src/application.rs`) stores the reported mode in `theme_mode` only if the config has a light and a dark theme at that moment. `refresh_config` later takes `theme_mode` as the current mode.

Steps: start in dark mode with `theme = "gruvbox"`, switch the terminal to light, change the config to `theme = { light = "..", dark = ".." }`, and run `:config-reload`. You get the dark theme. It stays until the terminal reports light mode again.

**Confirmed by:** test `a_change_to_light_mode_is_forgotten_while_the_theme_is_not_adaptive` in `helix-term/tests/assumptions_render.rs`

## `Editor::cursor` returns an old position until the next frame is done

`CursorCache::get` (`helix-view/src/editor.rs`) keeps its first answer. Only `Application::render` (`helix-term/src/application.rs`) clears it, after drawing. The field's doc comment says "cleared after it's used", but reading does not clear it. That comment is also attached to the wrong field, `handlers`.

If a command calls `editor.cursor()` and then moves the cursor or scrolls, later calls still return the old place. Drawing usually updates the cache, but not if the cursor is on the first visible row (`Cursor` in `helix-term/src/ui/text_decorations.rs`). Then even the popups and the terminal cursor of that frame are in the old place.

Today's callers run right before or during a frame. If you call it earlier, call `cursor_cache.reset()` after moving the cursor.

**Confirmed by:** test `the_cursor_position_is_stale_until_the_cache_is_reset` in `helix-term/tests/assumptions_render.rs`

## Asking for the text annotations of another position hides the inline diagnostic

`DiagnosticsHandler::show_cursorline_diagnostics` (`helix-view/src/handlers/diagnostics.rs`) looks like a getter. If the document or cursor line differs from the last call, it restarts the 350 ms delay after which diagnostics on the cursor line appear. `View::text_annotations` (`helix-view/src/view.rs`) calls it, and so do `screen_coords_at_pos` and `pos_at_screen_coords`.

If you set a temporary selection, call one of these and restore the selection, the visible diagnostic disappears for 350 ms. If you do that every frame, it never appears. Only call them with the view's current document and real cursor.

**Confirmed by:** test `text_annotations_for_another_cursor_hide_the_cursor_line_diagnostic` in `helix-term/tests/assumptions_render.rs`

## Some `Buffer` functions need a free column on the right

In `helix-tui/src/buffer.rs`, `set_spans_truncated`, and `set_string_truncated` with `truncate_start` and without an ellipsis, look up the cell after the last one. If the text may reach the right edge of the buffer, debug builds panic in `index_of`. Release builds draw it correctly. `set_spans` accepts the same arguments. Today's callers have a border or margin on the right.

`set_string_anchored` ignores `width` if `truncate_end` is false. Longer text continues on the next row, or panics on the last one.

**Confirmed by:** tests `set_spans_truncated_panics_up_to_the_right_edge`, `truncating_the_start_panics_up_to_the_right_edge` and `set_string_anchored_without_truncate_end_writes_on_the_next_row` in `helix-tui/tests/assumptions_render.rs`

## Gutter names are listed twice

`gutters = [...]` is parsed by the handwritten `GutterType::from_str`, `gutters.layout = [...]` by serde (both in `helix-view/src/editor.rs`). `from_str` has a catch-all branch, so the compiler does not complain if you add a variant and forget it there. Then the short form rejects the whole config file. The error text of `from_str` is already out of date, it does not mention `code-action-hint`.

**Confirmed by:** test `both_ways_to_configure_gutters_know_every_name` in `helix-term/tests/assumptions_render.rs`. It does not compile until a new variant is added to it.

## The book still describes keys and statusline elements that this fork changed

**Known bug** (documentation), specific to this fork:

- File explorer: `book/src/keymap.md` lists `Alt-a`, `Alt-x`, `Alt-r`, `Alt-.` and `Alt-;`. The code (`file_explorer_with_initial_cursor` in `helix-term/src/ui/mod.rs`) uses `Ctrl-c` new, `Ctrl-x` delete, `Ctrl-r` rename, `Ctrl-g` focus the current file and `Ctrl-o` go up. The comments above those functions are outdated too.
- The book says that `Ctrl-c` closes a picker. In the explorer it asks for a new file name instead, because custom keys win over built-in ones (`Picker::handle_event` in `helix-term/src/ui/picker.rs`).
- Completion menu: the book says that `Tab` selects the next entry and `Enter` accepts. `Menu` (`helix-term/src/ui/menu.rs`) only accepts with `Ctrl-y` there and moves with the arrow keys and `Ctrl-n`/`Ctrl-p`. `Tab` and `Enter` accept a previewed entry and are then also run as normal insert keys (`EditorView::handle_event`). So the `smart-tab.supersede-menu` option has no effect on completion.
- Statusline: `book/src/editor.md` calls `position` the cursor position. It shows line and line count (`render_position` in `helix-term/src/ui/statusline.rs`), and no element shows the column.
- `book/src/generated/lang-support.md` lacks the "Treesitter Context" column and the `asm` language. The CI job that runs `cargo xtask docgen` fails on this.

Update the book when you change one of these, and run `cargo xtask docgen` after touching `languages.toml` or the query types in `helix-term/src/health.rs`.

**Confirmed by:** tests `ctrl_c_in_the_file_explorer_creates_a_file_instead_of_closing_it`, `the_completion_menu_ignores_tab_and_enter` and `the_position_element_shows_no_column` in `helix-term/tests/assumptions_render.rs`; command `cargo xtask docgen` in a copy of the repo -> `lang-support.md` changes; code trace for the other explorer keys

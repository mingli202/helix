# Commands
Static commands, typed (`:`) commands, key sequences, macros, and the jobs that commands start. None of this is specific to the fork: the same code is upstream. All tests named below are in `helix-term/tests/assumptions_commands.rs`.

## `:workspace-trust <path>` trusts the current workspace, not the path
**Known bug:** `trust_workspace`, `untrust_workspace` and `exclude_workspace` in `helix-term/src/commands/typed.rs` always use `current_workspace(cx)`, but their signatures accept any number of arguments. Focus a file from a repository you do not trust and run `:workspace-trust ~/safe-project`: the untrusted repository is now trusted, permanently.

`trust_workspace` also passes its arguments to `lsp_restart`, which reads them as language server names. The user sees an error about language servers, as if the command had failed. The other two commands show no error.

Either use the argument or set `positionals: (0, Some(0))`.

**Confirmed by:** test `workspace_trust_ignores_its_argument` for trust and untrust; code trace for exclude (same call)

## A shell command that fails still counts as a success if it wrote to stderr
**Known bug:** `shell_impl_async` in `helix-term/src/commands.rs` returns `Err` only when the exit status is not zero and stderr is empty. In every other case with output on stderr it returns `Ok(stderr)` and drops stdout. Its callers read `Ok` as "it worked, this is the output":

- `|` with a failing command replaces the selection with the error message.
- `|` with a command that works but prints a warning replaces the selection with the warning.
- `$` (`shell_keep_pipe`) keeps selections whose command failed.

`%sh{}` (`expand_shell` in `helix-view/src/expansion.rs`) does it differently: it always returns stdout and ignores the exit status. Do not assume that the two behave the same.

**Confirmed by:** tests `shell_commands_use_stderr_as_the_result`, `keep_pipe_keeps_selections_when_the_failing_command_prints_to_stderr`

## Diff hunks can be older than the text
The diff is computed in the background, so `DiffHandle::load` in `helix-vcs/src/diff.rs` can return line numbers from before the latest edit. `hunk_range` in `helix-term/src/commands.rs` clamps them.

**Known bug:** `textobject_change` (inside `select_textobject`, same file) and `reset_diff_change` in `helix-term/src/commands/typed.rs` do not clamp. If an edit and `mig` or `:diffget` run in the same macro, ropey panics and unsaved work is lost. Example: in a file whose lines 3 to 8 are new, bind `C-x = "@5gg3xdkmig"` and press it. If the old line numbers still fit, the wrong lines are selected or reset.

Clamp hunk lines to the current text wherever you use them.

**Confirmed by:** tests `change_textobject_panics_on_a_hunk_older_than_the_text`, `reset_diff_change_panics_on_a_hunk_older_than_the_text`

## Commands assume that a view exists, but a quit does not stop a sequence or macro
**Known bug:** after `quit` in `helix-term/src/commands/typed.rs` closes the last view, `current!` and `view!` panic in `Tree::get_mut` (`helix-view/src/tree.rs`). The loops that run key sequences (`handle_keymap_event` in `helix-term/src/ui/editor.rs`) and macros (`MappableCommand::execute` and `replay_macro` in `helix-term/src/commands.rs`) do not check for this. `[":quit!", "move_char_left"]` and `@:q!<ret>j` work while another split is open and crash on the last one.

The loops should stop when `editor.should_close()` is true.

**Confirmed by:** tests `a_command_after_quit_in_a_sequence_panics`, `a_key_after_quit_in_a_macro_panics`

## The `:5` preview is undone only if the prompt still holds a line number
While you type `:5`, the cursor moves and the old selection is kept in `Editor::last_selection`. Only `goto_line_number` in `helix-term/src/commands/typed.rs` restores it. `execute_command_line` returns early when the prompt is empty, so after deleting the number nothing calls `goto_line_number` again. Its comment about backspacing is true only for `:goto 5`.

**Known bug:** `:5<backspace><esc>` leaves the cursor on line 5. `last_selection` also stays set. It does not say which document it belongs to, so the next preview restores it in whatever buffer is focused. In a shorter buffer this panics: near the end of a file type `:2<C-u><esc>`, then `:new<ret>`, then `:1<esc>`.

Undo previews when the prompt closes or its command changes, not inside the command.

**Confirmed by:** tests `deleting_a_typed_line_number_leaves_the_preview_active`, `leftover_line_number_preview_panics_in_a_shorter_buffer`

## Before a quit, only some kinds of job callbacks run
`Context::block_try_flush_writes` in `helix-term/src/compositor.rs` calls `Jobs::finish` (`helix-term/src/job.rs`) without a compositor. During that call:

- a `Callback::EditorCompositor` is skipped
- a job returned by a `Callback::Followup` is dropped if it does not have `.wait_before_exiting()`

Both work in the normal event loop. The save chain (`write_impl` in `helix-term/src/commands/typed.rs`, `code_action_on_save_step` in `helix-term/src/commands/lsp.rs`) is correct today because every link has `.wait_before_exiting()` and none uses `EditorCompositor`. If you add a link that breaks this, `:w` still works, but `:wq!` and `:wqa!` quit without saving and without an error. `:wq` on the last view stops with an "unsaved buffer" error. With another split open it closes the view and leaves the buffer unsaved.

**Confirmed by:** test `flushing_jobs_before_quit_drops_some_kinds_of_work` for `Jobs::finish`; code trace for the quit commands (they would only fail after a change to the save chain)

## The command palette drops everything a command leaves for later
**Known bug:** `command_palette` in `helix-term/src/commands.rs` runs the chosen command with a temporary `Context` and then drops it, including `callback` and `on_next_key_callback`. There is no error. From `<space>?`:

- commands that open a prompt or picker through `push_layer` do nothing (`command_mode`, `search`, `buffer_picker`)
- commands that wait for a key do nothing (`find_next_char`, `replace`). Your next key runs as a normal command.
- `replay_macro` does not play, and marks its register as "replaying" for good, because the dropped callback was meant to clear it. Until you restart, `q` fails with "already replaying" and new recordings are empty.

Run the leftover callbacks, as `EditorView::handle_event` does.

**Confirmed by:** tests `command_palette_drops_what_a_command_defers`, `replaying_a_macro_from_the_palette_blocks_macros_for_the_session`

## Two `:set` or `:toggle` commands in one key sequence lose the first change
**Known bug:** `set_option` and `toggle_option` in `helix-term/src/commands/typed.rs` copy the whole editor config, change one value and send the copy as `ConfigEvent::Update`. `Application::handle_config_events` in `helix-term/src/application.rs` stores it later, when the event loop runs again. The second command in a sequence or macro still copies the old config, and its copy overwrites the first change. `C-x = [":set scrolloff 1", ":set text-width 50"]` changes only `text-width`, without an error.

A command that reads a setting right after `:set` in the same sequence also sees the old value. If you add another command that changes the config, it has the same problem. Sending only the changed field would fix it.

**Confirmed by:** test `the_second_set_or_toggle_in_a_sequence_undoes_the_first`

## `ConfigEvent::Refresh` drops every setting changed at runtime
`Application::refresh_config` in `helix-term/src/application.rs` rebuilds the config, theme and document languages from disk. Changes made with `:set`, `:toggle`, `:theme` and `:set-language` are stored nowhere else, so they are lost.

**Known bug:** `:workspace-trust`, `:workspace-untrust`, `:workspace-exclude` (`helix-term/src/commands/typed.rs`) and both answers in the trust dialog (`helix-term/src/handlers/workspace_trust.rs`) send `Refresh`. Run `:theme nord` and `:set scrolloff 1`, then `:workspace-trust`: both are gone, and the status line says only "Config refreshed".

Do not send `Refresh` just to be safe.

**Confirmed by:** test `trusting_a_workspace_drops_runtime_settings` for `:workspace-trust`; code trace for the others (they send the same event)

## `gf` mixes up URLs and file paths
**Known bug:** `Url::path` (`helix-stdx/src/uri.rs`) is still percent-encoded, as its doc says. `open_url`, `open_url_in_callback` and `should_open_url_externally` in `helix-term/src/commands.rs` use it as a file path. `gf` on `file:///tmp/a%20b.txt` opens an empty buffer named `a%20b.txt`, and saving it creates a second file. Links from a language server take the same path. Use `Url::to_file_path`.

There are two related problems in `goto_file_impl`:

- It tries `Url::parse` first, and `main.rs:12` is a valid URL with the scheme `main.rs`. Select that text and press `gf`, and it goes to the system opener instead of opening `main.rs`.
- With a one-character cursor on the `file://` part of a URL, path detection finds only `file://`, and `gf` fails with "IrregularFile".

**Confirmed by:** tests `goto_file_does_not_decode_file_urls`, `a_path_with_a_line_number_parses_as_a_url`; code trace for the external launch (a test would start a real program) and for language server links (same functions)

## A formatter that fails or is missing goes unnoticed
**Known bug:** when formatting fails during `:w`, `make_format_callback` in `helix-term/src/commands.rs` only logs the error. The status line says "written", as for any other save.

If the formatter is not installed, `Document::format_with` in `helix-view/src/document.rs` treats it as not configured. `:w` saves unformatted text. `:format` uses the language server, or just fixes the indentation. Neither says that the formatter is missing.

Saving anyway is intended (`test_write_auto_format_fails_still_writes`). Hiding the error is the problem.

**Confirmed by:** tests `format_errors_on_save_are_not_shown`, `a_missing_formatter_counts_as_no_formatter`; code trace for the language server fallback

## `.` knows only about insert mode entered through the keymap
`handle_keymap_event` in `helix-term/src/ui/editor.rs` records in `last_insert` which command entered insert mode, clears the recorded keys, and runs the `OnModeSwitch` hooks. Code that runs a command in another way skips all of this. The record has no register or count.

**Known bug:**

- Enter insert mode from the command palette, type `bar`, press `.`: Helix repeats the command from the insert before it, then types the text of both inserts.
- `"_c` followed by `.` deletes into the default register instead of the black hole, and overwrites what you had yanked.

**Confirmed by:** tests `repeat_misses_insert_mode_entered_from_the_palette`, `repeat_forgets_the_register`

## A quoted expansion that produces nothing is passed on unexpanded
**Known bug:** `expand_inner` in `helix-view/src/expansion.rs` uses `escaped.is_empty()` to mean "there was nothing to expand". It is also true when there were expansions and they came out empty. Then the original text is returned: `:open "%sh{cat /tmp/choice}"` opens a buffer with that literal name if the command prints nothing. `"%reg{z}foo"` with an empty register stays `%reg{z}foo`. Without quotes the result is correct.

Check whether a `%` was found (`start == 0`) instead.

**Confirmed by:** test `a_quoted_expansion_with_empty_output_is_not_expanded`

## A key sequence does not wait for a command that needs another key
`handle_keymap_event` in `helix-term/src/ui/editor.rs` runs all commands of a sequence at once. A command that waits for a key or opens a prompt only registers itself. The rest of the sequence runs first, on the old selection. `["extend_next_char", "delete_selection"]` deletes the character under the cursor and only then waits for the target key.

Use a macro binding (`@...`) for these. `book/src/remapping.md` mentions only that macros are not allowed in sequences.

**Confirmed by:** test `a_sequence_does_not_wait_for_a_command_that_needs_a_key`

## Macro recording assumes one end key and no pasted text
**Known bug:**

- `record_macro` in `helix-term/src/commands.rs` removes exactly one key from the end of the recording. With `C-x = { r = "record_macro" }` the macro ends with `<C-x>`, so each replay opens that menu and swallows your next key.
- `Compositor::handle_event` in `helix-term/src/compositor.rs` records only `Event::Key`. Text pasted by the terminal is missing from the macro, without a warning.

**Confirmed by:** tests `record_macro_drops_only_the_last_key_of_its_binding`, `macros_do_not_record_pasted_text`

## A theme preview is undone only by the `:theme` command
**Known bug:** `theme` in `helix-term/src/commands/typed.rs` cleans up its own preview, but `execute_command_line` calls whatever command the prompt holds now. Type `:theme nord`, press Ctrl-u and then Esc: the preview stays, although you cancelled. Editing the line into another command does the same. Any new command with a live preview will have this problem. It has the same cause as the `:5` preview above.

**Confirmed by:** test `clearing_the_prompt_keeps_a_theme_preview`

## Some commands are recognised by their name
- `completion_post_command_hook` in `helix-term/src/handlers/completion.rs` matches `completion`, `insert_mode`, `append_mode`, `delete_char_backward`, `delete_char_forward` and `delete_word_forward`. Any other command closes or cancels completion.
- `KeyTrieNode::infobox` and `KeyTrie::reverse_map` in `helix-term/src/keymap.rs` hide `no_op`.

The names come from `static_commands!` in `helix-term/src/commands.rs`. If you rename one there, or add your own variant of `delete_char_backward`, it compiles. The completion menu then closes on each Backspace, or disabled keys show up in the key hints.

**Confirmed by:** tests `commands_unknown_to_the_completion_hook_close_the_menu`, `command_names_matched_as_strings_exist`

## `:update` reads a flag that it does not declare
**Known bug:** `update` in `helix-term/src/commands/typed.rs` asks for `--no-code-actions`, but its entry in `TYPABLE_COMMAND_LIST` lists only `WRITE_NO_FORMAT_FLAG`. So `:update --no-code-actions` is rejected as an unknown flag. In a debug build, plain `:update` on a modified buffer panics, because `Args::has_flag` (`helix-core/src/command_line.rs`) has a `debug_assert!` for this. In a release build an undeclared flag is always false.

When you add a flag to a command body, add it to the signature too, and run the command once in a debug build.

**Confirmed by:** tests `update_reads_a_flag_that_it_rejects`, `update_of_a_modified_buffer_panics_in_debug_builds`

## Macro bindings use the slot of register `@`
**Known bug:** while a macro binding runs, `MappableCommand::execute` in `helix-term/src/commands.rs` marks register `@` as replaying, to stop recursion. `@` is also the default register for `q`. A binding like `"@xq"` (select the line, then play the recorded macro) therefore always fails with "already replaying from same register". It works with any other register.

**Confirmed by:** test `a_macro_binding_cannot_replay_the_default_register`

## Going back at the first tabstop ends the snippet
**Known bug:** `goto_next_tabstop_impl` in `helix-term/src/commands.rs` takes `doc.active_snippet` and returns early when there is no previous tabstop, without putting it back. One `goto_prev_tabstop` too many and the other placeholders can no longer be reached. The command has no default key.

**Confirmed by:** test `going_back_at_the_first_tabstop_ends_the_snippet`

## `insert_char_interactive` leaves insert mode only at the end of its callback
**Known bug:** `insert_char_interactive` and `append_char_interactive` switch to insert mode, and the last line of the callback in `insert_selection_interactive` (`helix-term/src/commands.rs`) switches back. The "inserting multiple newlines not yet supported" branch returns before that. After a count, the command and Enter, you are left in insert mode. If you add another early return, restore the mode there too. These commands have no default key.

**Confirmed by:** test `insert_char_interactive_stays_in_insert_mode_after_its_error`

## `make_search_word_bounded` assumes the pattern is one word
**Known bug:** `make_search_word_bounded` in `helix-term/src/commands.rs` puts `\b` on both ends of the pattern without a group. `foo|bar` becomes `\bfoo|bar\b`, which still matches inside `fooz` and `xbar`. A replace after this edits the wrong words. The command has no default key.

**Confirmed by:** test `word_bounding_a_search_does_not_group_alternatives`

## The count of `select_line_below` and `select_line_above` is shared by all cursors
**Known bug:** `select_line_impl` in `helix-term/src/commands.rs` lowers `count` inside the closure that runs once per cursor. Each cursor that starts on a partly selected line takes one away from the cursors after it. With two cursors and a count of 3, the first selects three lines and the second two. The commands have no default key.

**Confirmed by:** test `select_line_below_shares_its_count_between_cursors` (`select_line_above` uses the same function)

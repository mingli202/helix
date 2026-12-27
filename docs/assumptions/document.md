# Documents, views and editor state
Saving, paths, per-document settings, registers, the clipboard, jumps and the git diff. None of this is specific to the fork: the same code is upstream.

Unless a path is given, the tests are in `helix-term/tests/assumptions_document.rs`.

## A yank to `*` is lost where there is no primary clipboard
**Known bug:** this affects macOS, Windows, tmux and termux. Their providers have no primary clipboard. Select a word and type `"*y`: the status says "yanked 1 selection to register *". `"*p` then pastes nothing, and `"*R` deletes the selected text. The mouse uses `*` by default (`mouse-yank-register`), so selecting with the mouse and pasting with the middle button fails too.

`read_from_clipboard` in `helix-view/src/register.rs` uses the values kept in memory only if the provider returns `Err(ReadingNotSupported)`. `ClipboardProvider::get_contents` in `helix-view/src/clipboard.rs` returns `Ok("")` when only the primary clipboard is missing, which looks like a clipboard with other content. `set_contents` returns `Ok(())` in the same case.

Return `ReadingNotSupported` for a clipboard that does not exist, also in new providers. The doc comment of `Registers` has the two registers swapped: `+` is the system clipboard and `*` the primary one.

**Confirmed by:** test `primary_register_loses_the_yank_without_a_primary_clipboard`; code trace for the mouse (`EditorView::handle_mouse_event` in `helix-term/src/ui/editor.rs` uses the same register functions)

## `Document::save` needs pending changes to be committed first
`save_impl` in `helix-view/src/document.rs` writes the current text, but records the last committed revision as the saved one. `write_impl` and `write_all_impl` in `helix-term/src/commands/typed.rs` call `append_changes_to_history` first. Nothing at `save` asks for it.

**Known bug:** `make_format_callback` in `helix-term/src/commands.rs` does not. With a slow formatter and `auto-format`, edit, run `:w`, then go to insert mode and type before the formatter ends. The file is saved with the half-typed text. Now press Escape and `u`: the buffer no longer has that text, the file still does, but the buffer counts as unmodified and `:q` does not warn.

Commit first, or do not save in insert mode, as auto-save does.

**Confirmed by:** test `save_with_uncommitted_changes_makes_undo_look_saved`

## `Document::set_path` also forgets that the file was changed outside
It calls `pickup_last_saved_time`, which takes the time of the file on disk as "last saved". `:w` uses that time to notice changes made by other programs.

**Known bug:** another program changes `a.txt` while you have edits in it. `:w` refuses, as it should. After `:mv b.txt`, the same `:w` overwrites the other change without a question. A rename by a language server uses the same function.

When you rename a file, keep the old `last_saved_time`.

**Confirmed by:** test `renaming_a_buffer_forgets_that_the_file_was_changed_outside`

## A clipboard that only starts with your last yank counts as that yank
`contents_are_saved` in `helix-view/src/register.rs` decides whether the clipboard still holds the last yank, so that several selections can be pasted. It does not check that nothing is left over at the end.

**Known bug:** yank `foo` with `"+y`, copy `foobar` in another program, and paste with `"+p`. Helix pastes `foo`. If the saved value is empty, it matches every clipboard.

**Confirmed by:** test `clipboard_that_starts_with_the_last_yank_is_taken_for_it`

## A document must not be removed before its save is handled
`Application::handle_document_write` in `helix-term/src/application.rs` only logs if the document is gone. `Editor::flush_writes` in `helix-view/src/editor.rs`, used by the quit and close commands, unwraps and crashes. Commands that close a buffer flush the writes first. `Editor::switch` does not: with `Action::Replace` it removes an empty scratch buffer.

**Known bug:** with `auto-format = false`, start with an empty buffer and run `:w new.txt`, `:o other.txt` and `:q` in one macro or key sequence. The editor crashes, and unsaved text in other buffers is lost.

Flush before you remove a document, or skip missing documents in `flush_writes`. See `events.md` for another difference between these two functions.

**Confirmed by:** test `quitting_after_a_saved_scratch_buffer_was_replaced_panics`

## `read_to_string` and `from_reader` decode differently
Both are in `helix-view/src/document.rs`. `from_reader` reads everything before it guesses the encoding, and reports whether bytes were replaced. `read_to_string` is an older copy: it guesses from the first read, at most 8 KiB, and reports nothing. The comments there only ask to keep `from_reader` and `to_writer` in step.

**Known bug:** pipe a Latin-1 file into `hx` whose first special character comes after the first 8 KiB, or later than the first write to the pipe. The character becomes U+FFFD and `:w` saves it without a warning. If you open the same file by name, the text is right.

**Known bug:** `:read` uses the encoding of the buffer, so nothing is guessed. A Latin-1 file read into a UTF-8 buffer is damaged in the same silent way.

**Confirmed by:** tests `text_from_stdin_is_damaged_and_saved_without_a_warning` and `reading_a_file_with_another_encoding_damages_it_silently`, test `read_to_string_guesses_the_encoding_from_the_first_chunk` in `helix-view/tests/assumptions_document.rs`

## Two waiting saves of one document make the second fail
`save_impl` copies `last_saved_time` when the save is requested and compares it when the save runs. The time is updated only when the finished save is handled. If two saves are queued, the first one changes the file, and the second one takes that for a change by another program.

**Known bug:** `:w` directly followed by `:wq`, for example in a macro, fails with "file modified by an external process" and does not quit. With `auto-format = false`, an edit between two quick `:w` is not written. The buffer stays marked as modified. `:w!` skips the check, which is why `test_write_concurrent` does not find this.

**Confirmed by:** test `write_quit_right_after_write_reports_an_external_change`, test `second_of_two_queued_saves_blames_an_external_process` in `helix-view/tests/assumptions_document.rs`

## `Editor::move_path` does not update open files inside a moved directory
`move_path` only updates the document whose path is exactly the old path. If you rename a directory, the files in it are the job of the caller. The file explorer in `helix-term/src/ui/mod.rs` does it. `apply_document_resource_op` in `helix-view/src/handlers/lsp.rs` does not.

**Known bug:** a language server renames a directory, for example for a package. Open files in it keep the old path. `:w` fails with "parent directory does not exist (use :w! to create it)", and `:w!` then creates the old directory again with a second copy.

Move the loop of the file explorer into `move_path`.

**Confirmed by:** test `renaming_a_directory_leaves_open_files_on_the_old_path`

## Formatter arguments describe the focused document, not the formatted one
`format_with` in `helix-view/src/document.rs` is a method of a document, but `expand_variable` in `helix-view/src/expansion.rs` uses `current_ref!`.

**Known bug:** `:wa` formats all buffers with the name of the focused buffer. The book recommends `%{buffer_name}` for formatters, and `languages.toml` uses it for `ocamlformat`, which treats `.ml` and `.mli` differently. The same happens if you switch buffers right after `:w`, before the formatter starts.

**Confirmed by:** test `formatter_arguments_name_the_focused_buffer` for `:wa`; code trace for the switch (`write_impl` starts the formatter in a job)

## `jump_forward` and `jump_backward` only work for the focused view
`Editor::jump_to` in `helix-view/src/editor.rs` ends with `current!`, so the selection goes to the focused document. For another view, that view does not move, and the focused document gets a selection for a view that does not show it. If the focused document is shorter, the editor crashes.

All callers pass the focused view today. Use `view_id` in `jump_to` before you add one that does not.

**Confirmed by:** test `jumping_in_an_unfocused_view_changes_the_focused_document`

## Hooks see an empty history during `undo` and `redo`
`undo_redo_impl` in `helix-view/src/document.rs` takes the history out of its cell while the hooks of `DocumentDidChange` and `SelectionDidChange` run. They see an empty one: the revision is 0, `is_modified` can be wrong, and `Jump::selection` panics for a jump from a later revision. A revision committed there would be lost.

`earlier` and `later` leave the history in place, so the same hook works there and while typing. Also, `is_modified` is still `false` in the hook for the first change after a save.

No hook reads the history today. Do it later in a callback, or put the history back before the hooks run.

**Confirmed by:** test `history_is_empty_in_hooks_of_undo_but_not_of_earlier` in `helix-view/tests/assumptions_document.rs`; code trace for the lost revision

## Language and indent style chosen by the user are detected again
`:set-language` and `:indent-style` write to the same fields as the detection, and nothing records that the user chose them. Every new detection replaces them.

**Known bug:**
- The language is lost after `:w newname`, `:mv` and `:config-reload`. For example, set `rust` in an unnamed buffer and save it as `noext`.
- The indent style is lost after `:reload`, `:w newname` and every `:w` that runs a formatter, even if the formatter changes nothing.

Before you call `detect_language`, `detect_indent_and_line_ending` or `Editor::refresh_doc_language` in a new place, think of these users.

**Confirmed by:** tests `language_set_by_hand_is_detected_again` and `indent_style_set_by_hand_is_detected_again`; code trace for `:mv`, which uses `set_doc_path` like `:w newname`

## `Editor::set_doc_path` does not update the git diff base or branch
It updates the language, EditorConfig, language servers and diagnostics, but not the git diff base and the branch name. Only `Editor::open` and `Document::reload` set those.

**Known bug:** open the tracked file `a` and run `:w b`. The gutter of `b` shows changes against `a`, and `:reset-diff-change` puts text of `a` into it. An unnamed buffer saved over a tracked file has no diff. `:reload` fixes both.

**Confirmed by:** test `save_as_keeps_the_diff_base_of_the_old_file` for the diff base; code trace for the branch name

## `detect_editor_config` applies only half of the EditorConfig
Tab width, text width and the whitespace options are read from it when they are used. `indent_style` and `line_ending` are copies, made by `detect_indent_and_line_ending`. Call both, in this order, as `Editor::refresh_doc_language` does.

**Known bug:** `Application::refresh_config` in `helix-term/src/application.rs` calls only the first. Change `indent_size` from 2 to 6 and run `:config-reload`: tabs are 6 wide, but `>` still indents by 2. If you add the second call, it also drops an indent style that the user chose (see above).

**Confirmed by:** test `config_reload_applies_half_of_a_changed_editorconfig`

## A custom clipboard provider never reads with its primary command
**Known bug:** it only writes with its primary commands. `ClipboardProvider::get_contents` in `helix-view/src/clipboard.rs` always runs `yank`, so reading `*` returns the system clipboard.

**Known bug:** the names in `book/src/editor.md` are wrong. It says `primary-yank` and `primary-paste`, the code reads `yank-primary` and `paste-primary`. `CommandProvider` accepts unknown keys, so there is no error, and yanks to `*` go nowhere.

**Confirmed by:** tests `custom_provider_reads_the_primary_clipboard_from_the_system_clipboard` and `custom_provider_ignores_the_key_names_from_the_book` in `helix-view/tests/assumptions_document.rs`

## Closing a buffer leaves its id in `last_modified_docs`
`View::remove_document` in `helix-view/src/view.rs` has to clean every list of document ids in the view. It misses `last_modified_docs`. `Editor::switch` only writes to the log if the document does not exist.

**Known bug:** edit and save `a`, then `b`, open `c` and close `b`. `gm` does nothing and shows no message, although it could go to `a`.

If you add a list of ids to `View`, clean it there too.

**Confirmed by:** test `last_modified_file_does_nothing_after_that_buffer_was_closed`

## The encoder is never told that the text ended
`to_writer` in `helix-view/src/document.rs` marks the end with an empty last chunk, but `Encoder::encode_from_utf8` returns early for empty text. `encoding_rs` never gets the mark.

**Known bug:** ISO-2022-JP needs it to switch back to ASCII. A file that ends in Japanese text without a final newline (`insert-final-newline = false`) is saved without the last three bytes. Text that another program appends is then unreadable. The other encodings do not need the mark.

**Confirmed by:** test `encoder_is_not_told_that_the_text_ended` in `helix-view/tests/assumptions_document.rs`

## The hunks of a `Diff` can belong to an older text
**Known bug:** this happens if the text or the base has more than about 4 million lines or 537 MB. `DiffWorker::run` in `helix-vcs/src/diff/worker.rs` then skips the diff, but still publishes the hunks of the previous one next to the new text. The gutter and the commands that go to a change use wrong lines, and comparing `Diff::doc` with the text does not show it.

Clear `diff_alloc` when the diff is skipped. The comment on `apply_hunks` describes a field `new_hunks` that no longer exists.

**Confirmed by:** test `hunks_of_a_document_that_is_too_large_are_those_of_the_last_small_one` in `helix-vcs/tests/assumptions_document.rs`

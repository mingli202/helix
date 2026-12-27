# Key input and UI components
How keys, pastes and clicks reach the editor view, and how menus, prompts, pickers and popups work together. All tests named below are in `helix-term/tests/assumptions_ui.rs`, unless another file is given.

Waiting keys are always handled before jobs. A macro or fast typing runs completely before a job that its first key started. Several entries below follow from this.

## Every edit in insert mode has to accept or undo a previewed completion first
While you move through the completion menu, the highlighted item is already in the text, but language servers have not been told. If something else changes the text on top of the preview, language servers get a change for a text they never saw, and a later key can go back to the text before the preview.

So a new way to change the text in insert mode has to call one of these first (both in `helix-term/src/ui/editor.rs`):

- `accept_previewed_completion` keeps the preview, as typing and pasting do.
- `clear_completion` undoes it, as a click does.

This broke twice. `EditorView` used to accept by sending the menu a made-up Enter key, and the fork changed the accept key in `Menu` to Ctrl-y (commit d2a1ab9a). It compiled and no test failed. It now calls `Menu::accept`, so the keys of the menu no longer matter here. Pasting did not accept the preview at all.

**Confirmed by:** tests `pasting_accepts_a_previewed_completion`, `pasting_closes_a_completion_menu_without_a_preview`, and `typing_accepts_previewed_completion` in `helix-term/tests/test/completion.rs`

## The first key of an insert mode mapping waits, and has to be typed before anything else happens
This matters if you leave insert mode with `jk`, that is with `[keys.insert] j = { k = "normal_mode" }`. After `j`, Helix waits for the next key and does not show the `j` yet. If the mapping is not finished, the `j` is text.

These places in `helix-term/src/ui/editor.rs` type the waiting keys first, and then handle the new input as if nothing had been waiting:

- `insert_mode`, for the next key.
- The `Event::Key` branch of `handle_event`, before the completion menu can take the key. The menu is only updated by a callback, so the key is handled again after that.
- `handle_non_key_input`, for clicks, scrolling and pastes. This also closes the completion menu.
- `command_mode`, when `.` repeats an accepted completion.

If you add another kind of input, call `flush_pending_keys` first. In insert mode, do not use the keys in `KeymapResult::Cancelled`: `Keymaps::get` leaves Escape out of them. `take_cancelled` in `helix-term/src/keymap.rs` avoids that result.

**Confirmed by:** tests `a_control_key_after_a_pending_insert_mapping_runs_its_command`, `escape_after_a_pending_insert_mapping_leaves_insert_mode`, `a_finished_insert_mapping_still_works_after_pending_keys`, `a_key_sequence_after_a_pending_insert_mapping_runs`, `several_pending_insert_keys_are_all_typed`, `a_pending_key_is_typed_before_the_completion_menu_takes_a_key`, `a_pending_key_filters_the_completion_menu`, `a_paste_or_click_keeps_a_pending_insert_key`, `a_special_key_after_a_pending_insert_mapping_runs_with_events`

## Dialogs, code actions and completion share the keys of `Menu`
`Select` (`helix-term/src/ui/select.rs`), the code action menu (`helix-term/src/commands/lsp.rs`) and completion are all built on `Menu`. If you change a key in `Menu::handle_event`, check all three. Ctrl-y accepts in all of them. Enter accepts too, except in completion, which turns this off with `accept_on_enter(false)`. There, Enter types a newline, after accepting the highlighted item if there is one.

A `Select` treats every key that `Menu` does not know as "cancel", closes, and also passes the key on to the layer below.

**Known bug,** specific to this fork: Tab is such a key, since the fork removed it from `Menu`.

- "Trust this workspace?" (`helix-term/src/handlers/workspace_trust.rs`): Tab declines. There is no message, and Helix does not ask again in this session.
- Questions from a language server (`ShowMessageRequest` in `helix-term/src/application.rs`): Tab answers `null`, which means "dismissed".
- Code actions: Tab closes the menu and then jumps forward in the jump list.

**Confirmed by:** tests `tab_cancels_a_select_dialog_and_reaches_the_layer_below`, `tab_declines_the_workspace_trust_prompt_for_the_session`, `enter_accepts_the_workspace_trust_prompt`, `ctrl_y_accepts_the_workspace_trust_prompt`, `enter_in_a_dialog_does_not_reach_insert_mode`, `enter_runs_the_highlighted_item_of_a_popup_menu`, `enter_in_a_completion_menu_types_a_newline`, `enter_accepts_a_previewed_completion_and_types_a_newline`; code trace for the `null` reply (`Abort` is the only event that maps to it)

## Explorer keys open their prompt too late for the keys that follow
**Known bug,** specific to this fork: Ctrl-x (delete), Ctrl-r (rename) and Ctrl-c (new file) in the file explorer open their prompt from a job (`explorer_delete_file`, `explorer_rename` and `explorer_new_file` in `helix-term/src/ui/mod.rs`). Until the job runs, keys still go to the explorer. If you type `<C-x>y<ret>` quickly, or use it in a macro, nothing is deleted. The `y` filters the list, and Enter opens the file that matches.

A custom key callback has no access to the compositor, which is why these use a job. Do not rely on the prompt being there for the next key.

**Confirmed by:** tests `keys_typed_right_after_an_explorer_key_go_to_the_explorer`, `explorer_deletes_a_file_if_the_answer_comes_later`; code trace for rename and new file (same pattern)

## Rename in the explorer is relative to the working directory
**Known bug,** specific to this fork: `explorer_rename` in `helix-term/src/ui/mod.rs` uses the text of the prompt as it is, while `explorer_new_file` puts the explorer's directory in front. It works as long as you edit the full path that is filled in. If you clear it and type `moved.rs`, the file moves out of its directory into the working directory of Helix.

Join the text with the directory of the old path. An absolute path stays the same when joined.

**Confirmed by:** tests `renaming_to_a_bare_name_moves_the_file_to_the_working_directory`, `a_new_file_is_created_in_the_directory_of_the_explorer`

## Completing a path opens every folder next to it, on the main loop
**Known bug:** `filename_impl` in `helix-term/src/ui/mod.rs` lists the directory again after every typed character, and the editor waits for it. It sets `max_depth(1)`, but `walkdir`, which does the work, still opens each folder that it lists. It only skips reading what is inside.

So `:o /home/me/a` opens every folder in the home directory. A network drive, or on macOS a folder that needs a permission, can freeze the editor in the middle of typing.

`std::fs::read_dir` lists a directory without opening what is in it. Tests should type paths relative to the working directory or below the system's temporary directory.

**Confirmed by:** command `sample` on a test that typed an absolute path below the home directory -> all samples in two seconds were in `filename_impl`, `walkdir::IntoIter::push`, `read_dir`, and the editor did not continue. There is no test because nothing visible shows that a folder was opened.

## A layer that closes itself with `pop()` may not be the top layer
Prompts, pickers and menus close with `compositor.pop()`, which removes whatever is on top. But a layer also gets keys that the layers above it ignored. Popups without `auto_close` ignore Enter. These are the output of `:sh`, the debugger's variables, and signature help.

**Known bug:** run `:sh sleep 1; echo hi`, then open a prompt and type a command before the output appears. Now press Enter. The command runs, but the popup closes instead of the prompt. If you press Enter again, the command runs twice. A picker also stores the popup as the "last picker" (code trace).

Let a layer remove itself, not the top.

**Confirmed by:** tests `closing_a_prompt_below_a_popup_closes_the_popup_instead`, `output_of_a_shell_command_keeps_the_next_prompt_open`

## `.` does not repeat everything you did in insert mode
**Known bug:** `last_insert` in `helix-term/src/ui/editor.rs` stores the command that entered insert mode and the keys after it. Some input is missing:

- The register name after Ctrl-r, and any other key that a command waits for with `on_next_key`. After `i<C-r>"X<esc>`, `.` inserts only `X`. The repeated Ctrl-r then still waits for a name and swallows your next normal mode key.
- Text pasted by the terminal.
- The other commands of a key sequence. With `C = ["extend_to_line_end", "change_selection"]`, `.` changes only the selection and does not extend it first.

If you add an insert mode command that waits for a key, it has the first problem too. `docs/assumptions/commands.md` has two more cases: the command palette, and registers.

**Confirmed by:** tests `repeating_an_inserted_register_waits_for_a_key`, `repeating_an_insert_leaves_out_pasted_text`, `repeating_a_key_sequence_runs_only_the_command_that_entered_insert_mode`

## In insert mode, a Ctrl or Alt key without a binding types its letter
**Known bug:** `insert_mode` in `helix-term/src/ui/editor.rs` uses `KeyEvent::char`, which ignores modifiers. The same is true upstream, but there Enter (accept), Ctrl-d and Ctrl-u (scroll a popup) also have an insert mode binding. This fork's keys do not: Ctrl-y (accept), Ctrl-f and Ctrl-b (scroll a popup). If the menu or popup has just closed, they type `y`, `f` or `b`. Ctrl-y also types a `y` if the menu is open but nothing is highlighted yet.

Use `unmodified_char` there. Until then, a new key for a menu or popup needs an insert mode binding as well, even if it is `no_op`.

**Confirmed by:** tests `control_keys_without_a_binding_type_their_letter`, `accepting_a_completion_without_a_highlighted_item_types_a_letter`

## Dialogs with the same id do not replace each other
**Known bug:** `Compositor::replace_or_push` in `helix-term/src/compositor.rs` looks for a layer that returns the id from its `id()` method. `Select` has no such method. A second question from a language server is therefore put on top of the first, and one unknown key, like Tab, cancels both, including the one you have not read yet.

Do not just add `id()` to `Select`. The first dialog would then be replaced without running its callback, and its language server would never get an answer.

**Confirmed by:** test `dialogs_with_the_same_id_stack_and_one_key_cancels_all`

## A picker has no results before it is drawn
**Known bug:** only `render_picker` in `helix-term/src/ui/picker.rs` updates the list of matches (`matcher.tick`). Until the first draw there is no selection, and Enter closes the picker without doing anything or showing an error. A macro sends all its keys without drawing, so `Y = "@<space>btwo<ret>"` never opens a buffer.

If you move `tick` or skip draws, you also change what keys do in a picker.

**Confirmed by:** test `a_picker_has_no_selection_before_it_is_drawn`

## Removing a prompt does not undo its preview
A search moves the selection while you type. The prompt puts it back only when it gets `PromptEvent::Abort`, which it sends itself on Escape and Ctrl-c. `Compositor::remove_type` and `remove` just drop it.

**Known bug:** the hook in `helix-term/src/handlers/prompt.rs` removes prompts this way when the document changes. If a language server or debugger opens another file while you type a search, the first file keeps the selection of the unfinished search. Other prompts with a preview, like `:theme`, have the same problem (code trace).

`docs/assumptions/events.md` describes another problem of this hook: it can close a prompt that you opened after the change.

**Confirmed by:** test `a_prompt_that_is_removed_does_not_undo_its_preview`

## A file that cannot be highlighted makes the picker redraw forever
**Known bug:** `get_preview` in `helix-term/src/ui/picker.rs` asks for highlighting on every draw while the previewed file has none. The answer comes as a job after 150 ms, and each job causes a draw. If the file has no known language or no grammar, this never ends. The first draw only loads the file, so the loop starts with the next one. It runs until you select another file.

It costs CPU time and hangs integration tests, because the app never becomes idle. Use files like `a.rs` in picker tests. To fix it, remember that highlighting was tried.

**Confirmed by:** test `previewing_a_file_without_a_language_redraws_forever`

## Pickers have to be in an `Overlay`, and only the lowest one of a type is found
Results of background work reach a picker through `compositor.find::<Overlay<Picker<T, D>>>()` in `helix-term/src/ui/picker/handlers.rs`. `find` returns the lowest layer of exactly that type.

**Known bug:** two cases miss the picker you see. Its preview then has no highlighting and redraws forever, as above:

- Alt-Enter on a directory in the file explorer opens a second explorer over the first.
- The picker for debugger threads (`helix-term/src/commands/dap.rs`) is pushed without `overlaid`.

A picker with a dynamic query, like global search, uses the same lookup. Without `overlaid` it would never search (code trace).

This fork added `find_top_id` for stacked explorers. The handlers should use it too.

**Confirmed by:** tests `the_upper_of_two_explorers_never_highlights_its_preview`, `a_single_explorer_highlights_its_preview`, `a_picker_without_an_overlay_never_highlights_its_preview`, `a_picker_in_an_overlay_highlights_its_preview`

## `required_size` also sets up a picker, and `replace_*` does not call it
`Picker::required_size` in `helix-term/src/ui/picker.rs` looks like a question, but it is the only place that sets the page size. `Compositor::push` calls it. `replace_or_push` and this fork's `replace_top_or_push` do not.

**Known bug,** specific to this fork: every explorer key that refreshes the list (new, rename, delete, Ctrl-o, Ctrl-g) uses `replace_top_or_push`. After that, page up and page down do nothing. After a resize the page size is outdated for the same reason (code trace).

Call `required_size` in the `replace_*` functions too.

**Confirmed by:** test `paging_does_nothing_in_a_replaced_explorer` for Ctrl-g; code trace for the other keys (same function)

## Clicks and pastes send a `null` key through the keymap
`handle_non_key_input` in `helix-term/src/ui/editor.rs` uses this to cancel pending keys. Its comment says that the key never triggers a mapping. That is wrong: `null` is a key name that the book lists.

**Known bug:** with `null = "delete_char_forward"`, every click deletes a character.

Every `on_next_key` callback gets this `null` key too. It has to treat a key it does not know as "cancel" and clean up, as the jump labels do.

**Confirmed by:** test `clicks_and_pastes_run_what_is_bound_to_null`; code trace for the callbacks

## Replaying register `@` skips keys that are bound to macros
**Known bug:** while a macro binding runs, `@` is marked as replaying, to stop recursion. `@` is also the default register of `Q` and `q`. If you record a macro and use a key like `Z = "@x"` in it, `q` skips that key and runs the rest. For `Zd` this deletes one character instead of the line. The error message is gone after the next key. Recording to another register works.

`docs/assumptions/commands.md` describes the opposite case, a binding that contains `q`.

**Confirmed by:** test `replaying_a_recording_skips_keys_that_are_bound_to_macros`; code trace for the other registers

## Some key bindings are accepted but never run
**Known bug:** there is no warning for any of these:

- `S-space`, `C-S-1` and other keys where Shift does not simply make a capital letter. `canonicalize_key` in `helix-term/src/ui/editor.rs` removes Shift from each pressed character. `KeyEvent::from_str` in `helix-view/src/input.rs` removes it only from `a` to `z`. So the binding has a Shift that no key press has. `C-S-1` runs the binding of `C-1` instead.
- `.` in normal and select mode. `command_mode` in `editor.rs` handles it before it looks at the keymap.

Both places have to normalize keys in the same way.

**Confirmed by:** test `some_accepted_key_bindings_never_run`

## Popups with the same id must have the same type
`find_id` in `helix-term/src/compositor.rs` returns nothing if the layer with that id has another type, so `replace_or_push` adds a second one. `Popup` closes itself with `remove(id)`, which takes the lowest layer with that id. Escape in the upper popup then closes the lower one.

`"hover"` is already used for several types, in `helix-term/src/commands/lsp.rs` and `helix-term/src/commands/typed.rs`. This is harmless today, because these popups close on any key. Two would have to open at nearly the same time. Use a new id for a new kind of popup.

**Confirmed by:** test `popups_that_share_an_id_but_not_a_type_close_each_other`

## `Popup` recognizes a menu by the path of its type
`render_info` in `helix-term/src/ui/popup.rs` checks whether the type name starts with `helix_term::ui::menu::Menu`. If you rename or move `Menu`, or wrap it in another component, completion and code actions get the border setting and colors of a normal popup. The compiler does not notice.

**Confirmed by:** test `a_popup_has_menu_borders_only_if_it_directly_holds_a_menu`

## Completion never runs the callbacks of its menu
In `EditorView::handle_event` (`helix-term/src/ui/editor.rs`), any callback that comes back from the completion menu means "close the completion". The callback itself is dropped. This is needed: the menu's own callback removes the top layer, and since the completion is not a layer, that would be the editor view.

So if you add a key to `Menu` or `Popup` that returns another callback, it works for code actions. In completion it only closes the menu.

**Confirmed by:** test `the_callback_of_the_completion_menu_is_not_run`

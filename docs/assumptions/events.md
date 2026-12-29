# Events, async work and debugging
Saving, background jobs, hooks, the main loop and the debug adapter client. None of this is specific to the fork: the same code is upstream. All tests named below are in `helix-term/tests/assumptions_events.rs`.

The main loop (`event_loop_until_idle` in `helix-term/src/application.rs`) always takes waiting keys before callbacks, saves and config changes. A key sequence, a macro or fast typing therefore runs completely before any job that its first command started. Many entries below follow from this.

# Saving

## `:wq!` quits even when the save is refused
**Known bug:** unsaved text is lost. Type into an unnamed buffer and run `:wq!`: Helix exits.

`force_write_quit` in `helix-term/src/commands/typed.rs` expects `write_impl` to return the error. With `auto-format` on, which is the default, `write_impl` only queues a job. The error then becomes a status message inside that job. `:wq` and `:x` are saved by a later check for modified buffers, but `:wq!` has none. With `auto-format = false` the same keys refuse to quit.

Do not trust the result of `write_impl`. Check after `block_try_flush_writes` whether the document is still modified.

**Confirmed by:** test `force_write_quit_loses_unnamed_buffer_with_auto_format`

## `:w` returns before the file is written
Nothing is written until the main loop runs again. `Editor::save` in `helix-view/src/editor.rs` only queues the write, and with `auto-format` on `:w` does not even take a copy of the text yet.

**Known bug:** in one key sequence, `:write` followed by `:reload` loses the edit on disk. The reload reads the old file, then the late save writes that old text. Only undo still has the edit. `:write` followed by `:insert-output cat file` inserts the old content.

Call `block_try_flush_writes` before a command uses the file. `suspend` and the quit and close commands already do.

**Confirmed by:** test `write_has_not_written_when_the_next_command_runs`

## A finished save is handled in two places that do different things
There are two places. `Application::handle_document_write` in `helix-term/src/application.rs` marks the document as saved and sets its new path, which also sets the language and starts language servers. `Editor::flush_writes` in `helix-view/src/editor.rs`, used by `:q`, `:wq` and `:bc`, only marks it as saved.

**Known bug:** open `old.txt`, `:vsplit`, edit, `:wq new.txt`. The other split still says `old.txt` and is not marked as modified, but the edits are only in `new.txt`. An unnamed buffer stays unnamed in the same way.

Put anything that must happen after a save in both places, or in one shared function.

**Confirmed by:** test `wq_to_new_path_leaves_other_split_on_old_path`

## One failed save on exit drops the saves queued after it
The comment in `Application::close` says that errors do not stop the cleanup, but `Editor::flush_writes` returns at the first failed save. Queued saves only run when they are polled, so the rest is dropped.

Later saves of the same document are never started. Saves of other documents may have run already, or may be partly done. The quit commands flush first and refuse to quit after an error, so today this needs a signal such as SIGTERM while saves are waiting.

**Confirmed by:** test `failed_save_on_exit_drops_the_saves_after_it`

## The text of a document can hold a completion the user has not accepted
**Known bug:** a previewed completion is in the text but not accepted. The `FocusLost` branch of `EditorView::handle_event` in `helix-term/src/ui/editor.rs` saves it anyway. Set `auto-save.focus-lost = true`, preview an item with Ctrl-n and switch to another window. The file now has the previewed text. Ctrl-c takes it out of the buffer, but not off the disk.

The delayed auto-save avoids this because it waits for normal mode. `focus_view` avoids it by clearing the completion first. Do one of the two here too.

**Confirmed by:** test `focus_lost_auto_save_writes_unaccepted_completion`

## Turning on formatting or code actions in auto-save stops it from saving
If you set `auto_format` or `code_actions` to `true` in `request_auto_save` (`helix-term/src/handlers/auto_save.rs`), auto-save stops saving, without an error. `write_all_impl` then moves the save into a job, and the temporary `Jobs` in `request_auto_save` is dropped with that job in it.

Use the `Jobs` of the application if auto-save has to format.

**Confirmed by:** test `write_all_with_formatting_and_temporary_jobs_saves_nothing`

# Jobs and callbacks

## Cancelling a task does not stop a result that is already queued
`cancelable_future` in `helix-event/src/cancel.rs` only guards the wait. A callback that is already queued with `job::dispatch` still runs, and waiting keys are handled before it.

**Known bug:** this can crash the editor. The reply with document links is queued, the user deletes the text, the callback stores links at positions that no longer exist, and the next edit panics in `ChangeSet::update_positions`. The time window is short. What each callback in `helix-term/src/handlers` and `helix-term/src/commands/lsp.rs` can do:

- Can crash, because positions are computed on the old text: `attach_document_links`, `attach_document_colors`, `apply_document_highlights`. The first two are active by default if the server supports them. The third needs `lsp.auto-document-highlight`.
- Only wrong for a moment, because positions are computed on the current text: `handle_pull_diagnostics_response` and the inlay hints callback.
- Only wrong for a moment, because no position is stored: `apply_code_action_hint`.

Check `handle.is_canceled()` or `doc.version()` inside the callback, as `replace_completions` and `make_format_callback` do.

**Confirmed by:** tests `cancelling_a_task_does_not_revoke_its_result` and `links_queued_before_a_deletion_crash_the_next_edit`; code trace for the other callbacks, which have the same shape

## While the main loop is blocked, a language server that asks something back gets no answer
A server may ask the client something, such as `workspace/configuration`, before it answers. Only the main loop replies to that. `block_try_flush_writes` in `helix-term/src/compositor.rs` stops the main loop until all jobs are done.

**Known bug:** with such a server and `auto-format`, `:w` works, but `:wq` freezes until the server timeout (20 s by default) and then saves without formatting. `:q` and `:bc` do the same if a format job is still running.

**Confirmed by:** test `wq_cannot_answer_a_server_that_asks_back_while_formatting`

## Queueing a job before `Jobs::new` has run waits forever
`job::dispatch`, `job::dispatch_blocking` and `status::report_blocking` wait without a timeout until `Jobs::new` has run. In `Application::new` that line must stay above the code that opens files. If it moves down, opening a file in an untrusted workspace hangs at startup with a blank screen.

A hook that returns an error calls `report_blocking`. In a unit test without `Jobs`, a failing hook therefore hangs the test instead of failing it.

`status::setup` says that it panics when it is called twice. It does not: it returns a receiver that never gets a message.

**Confirmed by:** test `dispatching_before_jobs_exist_blocks` for the hang; code trace for the order in `Application::new`

## Jobs marked with `wait_before_exiting` can still lose their callback
`Jobs::finish` in `helix-term/src/job.rs` also runs for `:q`, `:wq`, `:bc` and suspend, without a compositor. It then silently drops:

- `Callback::EditorCompositor` callbacks
- jobs returned by a `Callback::Followup` that are not marked with `wait_before_exiting` themselves

All current waiting jobs avoid both. If you add one that opens a popup, it works until the user happens to run one of these commands while it is pending.

**Confirmed by:** test `finishing_jobs_without_compositor_drops_callbacks_silently`

## The main loop loses callbacks if it queues more than 1024 at once
The queue holds 1024. When the main loop fills it, nothing can empty it, so every further `dispatch_blocking` waits 10 ms and drops its callback.

**Known bug:** with `lsp.auto-document-highlight` on, every selection change queues one callback. A macro or count with more than 1024 changes in one key press freezes the editor, and other callbacks from the same step are lost.

**Confirmed by:** test `callbacks_beyond_the_queue_capacity_are_dropped` for the limit; code trace for the highlight hook

## Switching documents also closes a prompt that was opened after the switch
**Known bug:** the hook in `helix-term/src/handlers/prompt.rs` queues "remove the prompt" when a document loses focus. The job runs after all waiting keys. With the mapping `["goto_next_buffer", "command_mode"]`, or `gn:` typed quickly, the new prompt closes at once and the next keys run as normal mode commands.

**Confirmed by:** test `switching_documents_closes_a_prompt_opened_afterwards`

## Setting `Editor::needs_redraw` blocks redraws instead of causing one
The flag in `helix-view/src/editor.rs` means that a redraw is already scheduled. `wait_event` starts the timer only if the flag is not set, and only `Application::render` clears it. If other code sets it, later `request_redraw` calls do nothing until something else draws. Nobody sets it today. Call `helix_event::request_redraw` instead.

**Confirmed by:** test `setting_needs_redraw_suppresses_requested_redraws`

# Hooks and events

## Registering a hook from inside a hook hangs
Hooks run while the registry in `helix-event/src/registry.rs` is locked for reading. Registering a hook or an event from inside a hook, or from any code that a hook calls, waits for that lock forever. Register everything before the first dispatch. Hooks also cannot be removed.

**Confirmed by:** test `registering_a_hook_from_a_hook_deadlocks`

## A panic in a background task silently turns off its feature
If an `AsyncHook` (`helix-event/src/debounce.rs`) panics, only its task ends. `send_blocking` ignores the closed channel, so the feature, for example auto-save, is off for the rest of the session without a message.

The panic hook set in `helix-tui/src/backend/termina.rs` runs for every thread. It leaves the alternate screen and resets the terminal, while the editor keeps drawing.

**Confirmed by:** test `a_panicking_async_hook_never_runs_again`; code trace for the terminal, which the tests do not have

## Only key commands send `OnModeSwitch`
Only `EditorView::handle_keymap_event` in `helix-term/src/ui/editor.rs` sends it, after a key command. `Editor::enter_normal_mode` does not. `Editor::focus` and `Editor::switch` call it for mouse clicks, language servers and the debugger.

**Known bug:** in insert mode, click another split. The editor is in normal mode, but inline diagnostics stay off until the next mode change. By code trace, a delayed auto-save that waits for the end of insert mode stays pending and a signature help popup stays open.

**Confirmed by:** test `clicking_another_split_leaves_insert_mode_without_an_event`

## `DocumentFocusLost` can name the document that gained focus (FIXED in 33d53753)
**Known bug:** when a view switches to another document (`Action::Replace` in `Editor::switch`), `event.doc` is the document that gained focus. It is sent even if the document did not change. Changing the split sends the right one, so a new hook seems to work when it is tested with splits. No current hook uses `event.doc`.

**Confirmed by:** test `focus_lost_names_the_document_that_gained_focus`

## Closing the focused view or document sends `DocumentWillHide`, not `DocumentFocusLost`
`Editor::close` and `Editor::close_document` move the focus to another view or document without `DocumentFocusLost`. A hook that needs the document the user was in must handle both events. To get its cursor use `event.view`, not `tree.focus`, which is already the new view after `DocumentFocusLost`. The document may still have an old selection there.

Close the focused view last if several views are closed. Otherwise the focus moves through the others, and the event is sent for each of them.

**Confirmed by:** tests in `helix-term/tests/history.rs`

## `DocumentDidOpen` hooks run before the document is in a view
`Editor::open` sends the event before it shows the document. The focused view still has the previous document, and there is no view at all for the first file at startup. A hook that uses `current!` changes the wrong document, and panics for `hx file`. Use `event.doc` and `tree.try_get`.

Open and close events also do not come in pairs. An unnamed buffer sends no open event but does send a close event. An empty one that is replaced by a file sends neither.

**Confirmed by:** test `document_did_open_fires_before_the_document_is_visible`

## The word index breaks if `word-completion` changes while a document is open
The word index counts words over all documents. The hooks in `helix-view/src/handlers/word_index.rs` add the words on open and remove them on close, and check the setting each time. The setting depends on the language, which can change in between.

**Known bug:** turn `word-completion` off for one language, open a file in it, run `:set-language` with another language, and close the file. Its words are removed although they were never added, so words of other open files are no longer offered. In the other direction the words are never removed.

Remember for each document whether it was added.

**Confirmed by:** test `changing_word_completion_by_language_removes_words_of_other_documents`; code trace for the other direction

# Debugging

## Breakpoint prompts keep an index that can go stale
**Known bug:** `dap_edit_condition` and `dap_edit_log` in `helix-term/src/commands/dap.rs` keep the index of the breakpoint. If the adapter removes breakpoints while you type, Enter crashes the editor, or changes another breakpoint. Find the breakpoint again when the prompt is confirmed.

**Confirmed by:** test `breakpoint_removed_while_its_condition_is_edited_crashes` for the condition; code trace for the log message (same code)

## Waiting for the answer to `launch` on the main loop can freeze the editor
The protocol lets them answer after `configurationDone`. `dap_start_impl` handles that by waiting in a job.

**Known bug:** the `StartDebugging` branch of `handle_debugger_message` in `helix-view/src/handlers/dap.rs` waits on the main loop, and the same loop has to send `configurationDone`. The editor freezes for the 20 s timeout, and the child session fails. This needs a TCP adapter that starts child sessions.

**Confirmed by:** test `child_session_that_starts_after_configuration_done_blocks_the_main_loop`

## Some requests of the adapter never get a reply
**Known bug:** the early returns in the `RunInTerminal` and `StartDebugging` branches of `handle_debugger_message` skip the call to `reply`. Example: the adapter asks for a terminal and none is configured. Helix shows an error, but the adapter waits forever.

**Confirmed by:** test `failed_run_in_terminal_is_never_answered` for a missing terminal; code trace for the other returns

## The editor does not notice when the adapter is gone
**Known bug:** only a successful reply to `terminate` or `disconnect` clears the session. If the adapter crashed, `dap_terminate` shows an error, and `dap_launch` says "Debugger is already running" until Helix is restarted. `:debug-start` still works, because it does not check.

If the adapter closes its connection right after `terminated`, the main loop can also wait 20 s for the reply to `disconnect`.

One message that cannot be parsed has the same effect: `Transport::recv` in `helix-dap/src/transport.rs` ends, and nobody is told.

**Confirmed by:** tests `a_dead_adapter_stays_the_active_session` and `one_unreadable_message_ends_the_session_silently`

## `unset_active_client` does not end the debug session
It only forgets which client is active. `Registry::remove_client` in `helix-dap/src/registry.rs` drops the connection.

**Known bug:** `dap_terminate` sends nothing to adapters without `supportsTerminateRequest`. The program keeps running and cannot be reached any more. Its `stopped` events still arrive, and `select_thread_id` then sets its thread on the new active session.

**Known bug:** `dap_start_impl` starts the adapter before it looks up the template. `:debug-start` with a wrong name shows an error and leaves the adapter running.

**Confirmed by:** tests `terminating_leaves_adapters_without_terminate_support_running` and `starting_an_unknown_debug_template_leaves_the_adapter_running`

## `Client::disconnect` also clears `connection_type`
`terminate` does the same. Neither name suggests it.

**Known bug:** the `Terminated` branch of `handle_debugger_message` disconnects first and then reads `connection_type` to restart. It is always empty, so an adapter that asks for a restart never gets one. The old session stays active. Read the value before the call.

**Confirmed by:** test `restart_after_terminated_forgets_how_it_was_started`

## A `setBreakpoints` reply without a line moves the breakpoint to line 1
`line` is optional in the protocol.

**Known bug:** without it `breakpoints_changed` in `helix-view/src/handlers/dap.rs` moves the breakpoint to the first line, and the next update sends that line to the adapter. Keep the old line, as the `changed` event does.

**Confirmed by:** test `breakpoint_moves_to_first_line_if_the_reply_has_no_line`

## One unsupported breakpoint drops all breakpoints of the file
**Known bug:** if the adapter does not support conditions, hit conditions or log messages, one such breakpoint makes `breakpoints_changed` refuse the whole file. At the start of a session this error is ignored, so no breakpoint of the file is set and nothing is shown.

**Confirmed by:** test `one_unsupported_condition_drops_all_breakpoints_of_the_file`

## An empty `{}` body makes debug commands fail
**Known bug:** the callbacks for step in, step out, next, restart and terminate in `helix-term/src/commands/dap.rs` take `()`, which does not accept `"body": {}`. The request works, but `dap_callback` reports an error and skips the callback. The thread is still shown as stopped, or the session as running.

**Confirmed by:** test `step_fails_if_the_reply_has_an_empty_body` for next; code trace for the others (same helper and type)

## Error messages of the adapter are dropped
**Known bug:** `Transport::process_response` in `helix-dap/src/transport.rs` turns a failed response into an error made from `body`, and drops `message`. A failed launch shows "None" instead of "program not found". The code in `Client::call` that uses `message` is never reached.

**Confirmed by:** test `error_message_of_the_adapter_is_lost`

## Debug templates are changed before they are sent
**Known bug:** `dap_start_impl` in `helix-term/src/commands/dap.rs` replaces a `cwd` from the template with the directory of Helix. `map_value` turns every string that looks like a whole number into a number, also in a list of program arguments, where adapters expect strings. The default `pid = "{0}"` templates need this conversion, so limit it instead of removing it.

**Confirmed by:** test `debug_template_loses_its_cwd_and_numbers_are_converted`

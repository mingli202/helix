# Language servers and completion
How the editor keeps documents, language servers and completions in step, and where that quietly
fails. None of this is specific to the fork. All tests are in `helix-term/tests/assumptions_lsp.rs`
and use the scriptable server `helix-term/tests/assumptions_lsp_server.py` (needs `python3`).

## The save itself is the last job of the on-save chain, so an early return loses it
**Known bug:** with `code-actions-on-save` set, `:w` does not write the file when the server answers
`textDocument/codeAction` with an error or too late. You see "Async job failed: ...", which does not
say that nothing was saved. If the server has crashed, `:w` writes nothing and shows nothing, and
`:wq!` quits and loses the edit.

`write_impl` and `write_all_impl` in `helix-term/src/commands/typed.rs` put the save into a job
called `tail` and hand it to `code_action_on_save_step` in `helix-term/src/commands/lsp.rs`. Every
way out of that function must return the next step or `tail`. Two do not: `get_by_id(ls_id)?` when
the server is gone, and `request.await?` when the request fails. The comment in `write_impl` that
the tail "always saves" is wrong for these cases. Auto-save is safe, it skips code actions.

When changing this function, do not use `?` where `tail` is in scope. Log the error and go on with
`code_action_on_save_step(doc_id, kinds, tail)`, as the failed resolve step already does. The `?` on
a closed document is fine, there is nothing left to save.

**Confirmed by:** tests `save_is_lost_when_code_action_request_fails` and
`save_is_lost_without_a_message_after_the_server_crashed`

## Asking any server for diagnostics cancels the running requests to all servers of the document
**Known bug:** errors on screen can stay from before your last edit. Steps: use a server with pull
diagnostics that needs more than about 750 ms to answer, and edit once. The new diagnostics are never
shown, not even late, until the next edit is answered in time.

`request_document_diagnostics_for_language_servers` in `helix-term/src/handlers/diagnostics.rs`
restarts `doc.pull_diagnostic_controller`, which cancels everything in flight for that document,
before it checks whether there is anything to ask. It is called with only some of the servers:

- One second after an edit, `PullAllDocumentsDiagnosticHandler` calls it for every open document with
  the servers that have `interFileDependencies`. The set may be empty. The normal request was sent
  250 ms after the edit, so it has 750 ms left. A server that is not in the set is cancelled and not
  asked again. This also hits the other open documents.
- After a server answered with `retriggerRequest`, the retry waits 500 ms and then asks only that
  server. If you edited in the meantime, the newer requests to the other servers are cancelled.

Use one controller per server, or never call this with a subset. At least return before `restart()`
when the set is empty.

**Confirmed by:** tests `pull_diagnostics_are_cancelled_a_second_after_an_edit` and
`asking_one_server_for_diagnostics_cancels_the_other`. Code trace for the retry: it depends on an edit
inside a 500 ms window, which a test cannot hit reliably.

## `offset_encoding()` and `capabilities()` panic until the server is initialized
**Known bug:** a server that sends `window/showDocument` before it answers `initialize`, for example
to open a login page, takes the editor down with all unsaved work. The protocol does not allow this
request that early, but the editor should not die from it.

`Client::offset_encoding` in `helix-lsp/src/client.rs` looks like a getter but calls `capabilities()`,
which has an `expect`. The `ShowDocument` arm of `handle_language_server_message` in
`helix-term/src/application.rs` calls it without a check. The `ApplyWorkspaceEdit` arm shows the right
way: ask `is_initialized()` first and answer with an error. `Document::language_servers` filters out
servers that are not initialized, `Registry::iter_clients` and `language_server_by_id` do not.

**Confirmed by:** test `show_document_before_initialization_panics`

## A refreshed completion list has a newer savepoint than the completion's trigger position
**Known bug:** repeating an insert with `.` can delete text after the cursor. Steps: the server
returns `isIncomplete: true`. Type `fo`, get the list, type `o`, accept `foobar`, go to another word
and press `.`. As many characters are deleted there as you typed after the list first opened. In a
debug build, previewing an item without a `textEdit` from such a list panics.

`Completion::new` in `helix-term/src/ui/completion.rs` fixes `trigger_offset` once.
`request_incomplete_completion_list` in `helix-term/src/handlers/completion/request.rs` later stores a
new savepoint at the current cursor. `lsp_item_to_transaction` asserts that both are the same place
(`debug_assert!`), and `completion_changes` records the changes relative to the old offset, for
`command_mode` in `helix-term/src/ui/editor.rs` to replay.

Keep the offset together with the savepoint, in `ResponseContext`, instead of once per completion.

**Confirmed by:** tests `repeating_a_completion_from_a_refreshed_list_deletes_text` and
`completion_from_a_refreshed_list_breaks_the_trigger_offset_assertion`

## The servers of a document are looked up by the names in the current language config
**Known bug:** `:config-reload` can leave a server with an old text. Steps: remove a server from
`languages.toml`, `:config-reload`, edit, put the server back, `:config-reload`, edit again. The server
gets the second edit but never the first, so its positions are wrong from then on.

`Document::language_servers` in `helix-view/src/document.rs` goes through the names in the language
config and finds the clients in `doc.language_servers`. `Application::refresh_config` in
`helix-term/src/application.rs` changes the config with `detect_language` but does not call
`Editor::refresh_language_servers`. A server that is no longer named gets no `didChange` and no
`didClose`, and a newly added server is not started for open files. The reload also replaces a
language chosen with `:set-language` by the detected one.

Anything that changes `doc.language` must also call `refresh_language_servers` for the document.

**Confirmed by:** tests `config_reload_drops_a_server_without_closing_the_document` and
`config_reload_undoes_set_language`

## A crashed server stays attached to the documents that were open
**Known bug:** after a crash, everything that asks the server for something in an old file waits for
the full `timeout` (20 s by default). Rename freezes the editor for that time, and go-to waits for the
dead server even if another one has answered. Files opened later get a new server, the old ones keep
the dead one until `:lsp-restart`.

The `Notification::Exit` arm in `helix-term/src/application.rs` removes the client from the registry
but not from `doc.language_servers`. `is_initialized()` only says that the server once answered, so
`Document::language_servers` still returns it. A request sent after the exit is stored in
`pending_requests` (`send_payload_to_server` in `helix-lsp/src/transport.rs`), but the task that would
answer it has ended. If the server was showing progress, its spinner also keeps turning.

If you detach the server in the `Exit` arm, do it after the `LanguageServerExited` event. The hooks for
links, colors, highlights and the code action hint only clean documents that still have the server.
Code that needs a live server should check `editor.language_server_by_id(id)`.

**Confirmed by:** test `crashed_server_stays_attached_to_its_open_documents`; the hook order and the
spinner by code trace (the spinner is not visible from outside)

## Late completions move under the menu cursor
**Known bug:** the accepted completion can be another one than you see in the text. Steps: use two
servers, the one listed first slower than 100 ms. Press Ctrl-n so that an item is previewed. The slow
items arrive and are sorted above it. Press Ctrl-y or go on typing: the item that is now at the same
place in the list is inserted.

The cursor of `Menu` in `helix-term/src/ui/menu.rs` is an index into the sorted matches.
`replace_provider_completions` in `helix-term/src/ui/completion.rs` adds items and sorts again, then
only keeps the index in bounds. Code that changes the options of a menu must find the selected item
again and set the cursor to it.

**Confirmed by:** test `late_completions_replace_the_previewed_item`

## `doc.version()` is ahead of the server after a completion preview
**Known bug:** preview a completion with Ctrl-n and reject it with Ctrl-c. The text is what the server
has, but until your next edit its versioned diagnostics are dropped with only a log entry, and its
versioned workspace edits fail with "outdated workspace edit".

A preview and its removal are "ghost" changes that are not sent to servers, but `apply_impl` in
`helix-view/src/document.rs` counts them in `version`. `handle_lsp_diagnostics` and `apply_text_edits`
in `helix-view/src/handlers/lsp.rs` compare that number with the server's. An edit that arrives during
a preview fails in the same way: the `ApplyWorkspaceEdit` arm in `helix-term/src/application.rs` first
removes the preview, which counts as a change.

To check whether a server is up to date, compare with the version of the last change that was sent.
Do not simply stop counting ghost changes: other code uses `version()` to see if the text changed.

**Confirmed by:** test `cancelled_completion_preview_makes_the_server_version_outdated`; the case during a
preview by code trace (same check, same counter)

## Go-to results act on whatever is focused when they arrive
**Known bug:** press `gd`, nothing happens, so you open a split and start typing. Then the answer
arrives: the file in the new split is replaced, insert mode ends, and the rest of what you type runs as
commands.

`goto_single_impl` and `goto_reference` in `helix-term/src/commands/lsp.rs` do not remember the view or
document they were called for, and they wait for the slowest server. `goto_impl` jumps in the focused
view, and `Editor::switch` always leaves insert mode. `select_references_to_symbol_under_cursor` in the
same file shows the check to copy: view, document and version.

**Confirmed by:** test `late_goto_result_replaces_the_document_that_is_focused_by_then`

## Blocking on a request stops the editor from answering the server
**Known bug:** if a server asks for `workspace/configuration` while it works on a rename, the editor
freezes until the request times out (20 s by default), and the rename fails.

`rename_symbol` in `helix-term/src/commands/lsp.rs`, `Completion::resolve_completion_item` in
`helix-term/src/ui/completion.rs` and the code action in `helix-view/src/action.rs` use
`helix_lsp::block_on` on the main loop, which is also what answers the server.

There is a second trap. tokio gives a task a budget of 128 ready operations per turn. Once it is spent,
channels and timers both report "not ready", so `block_on` never returns and the timeout does not help.
This happened with many file operations in one workspace edit, and was fixed only there
(`move_path`, `create_path`, `delete_path` in `helix-view/src/editor.rs`). The three callers above
and the debugger code (`helix-term/src/commands/dap.rs`, `debug_eval` in
`helix-term/src/commands/typed.rs`, `helix-view/src/handlers/dap.rs`, `helix-dap/src/registry.rs`) still
have no protection. No user action is known that hangs them today.

Prefer a job with a callback. If you must block, wrap the request in `tokio::task::unconstrained` or
the call in `tokio::task::block_in_place`, above all in a loop.

**Confirmed by:** tests `rename_blocks_the_answers_that_the_server_needs_for_it` and
`block_on_never_finishes_once_the_task_budget_is_spent`

## `didOpen` is sent first only because of the order in `handlers::setup`
Hooks run in the order they are registered. For `LanguageServerInitialized`, `didOpen` is sent by a hook
in `helix-view/src/handlers/lsp.rs`, and the hooks for diagnostics, colors, links and highlights send
requests for the same document. `setup` in `helix-term/src/handlers.rs` therefore has to call
`helix_view::handlers::register_hooks` before all the others. If a feature hook comes first, servers are
asked about files they do not know and answer with errors.

**Confirmed by:** test `document_is_opened_before_anything_is_requested_for_it` (fails when the line is moved
to the end)

## Attaching a document to a running server does not start the features
**Known bug:** with a pull-diagnostics server running, save a new buffer with `:w new.rs` or use
`:set-language`. There are no diagnostics, colors or document links until you edit.

These features start on `DocumentDidOpen`, which only `Editor::open` in `helix-view/src/editor.rs` sends,
or on `LanguageServerInitialized`, which comes once per server. `set_doc_path`, `:set-language` and the
trust prompt use `launch_language_servers`, which sends the `didOpen` message but neither event. A new way
to attach a document has to request them itself.

**Confirmed by:** test `document_attached_to_a_running_server_gets_no_diagnostics_until_an_edit` for saving
under a new name; the other features and callers by code trace (they share the one event)

## `:lsp-stop` and `:lsp-restart` skip the cleanup of a server exit
**Known bug:** after `:lsp-restart`, diagnostics are shown twice, and those of the old server stay when
you fix them. After `:lsp-stop`, color swatches, document links, highlights and the code action hint stay,
and the statusline still counts the workspace diagnostics.

The `Notification::Exit` arm in `helix-term/src/application.rs` cleans up `editor.diagnostics` and sends
`LanguageServerExited`. `Registry::stop` and `restart_server` in `helix-lsp/src/lib.rs` remove the client
first, so the arm returns early at `language_server!()`. `lsp_stop` in
`helix-term/src/commands/typed.rs` repeats a part of the cleanup, `lsp_restart` nothing. State that is only
cleaned in a `LanguageServerExited` hook has the same problem. Share one cleanup between all three.

**Confirmed by:** tests `restarted_server_shows_diagnostics_twice` and `stopped_server_leaves_its_state_behind`

## Progress messages are dropped while a prompt is open
**Known bug:** if a server finishes indexing while you are typing in `:` or `/`, its spinner never stops,
and diagnostics are not pulled again, neither now nor after any later progress of that server.

The `ProgressMessage` arm of `handle_language_server_message` in `helix-term/src/application.rs` is skipped
while a `Prompt` is open. That protects the prompt from status messages, but it also skips
`lsp_progress.end_progress`, so the token counts as active for good. Only guard the `set_status` call.

The same arm calls `clear_status()` at the end of a progress without a message. This removes any other
message too, such as an error you have not read yet.

**Confirmed by:** tests `progress_that_ends_while_a_prompt_is_open_never_ends` (the spinner is stopped in the same
branch as the pull that the test counts) and `end_of_progress_clears_an_unrelated_error`

## Only one waiter hears that a server is initialized
**Known bug:** open files of two projects before their shared server has started, for example
`hx a/src/x b/src/y`. The second root is never announced to the server, so that file has no project.

`start_client` in `helix-lsp/src/lib.rs` calls `initialize_notify.notify_one()`, but there can be several
waiters: the transport (`send` in `helix-lsp/src/transport.rs`) and one task per new root
(`Client::try_add_doc` in `helix-lsp/src/client.rs`). The transport is first in the queue and gets it. If
another waiter were first, the transport would hold back all messages for good. So do not add a waiter for
this `Notify`. Use something that stays set, such as a `watch` channel.

**Confirmed by:** test `workspace_folder_added_during_startup_is_never_announced`

## A server that failed to start is kept and never tried again
**Known bug:** if `initialize` fails or takes longer than `timeout`, there is only a log entry. New files get
the same unusable client until `:lsp-restart`. Quitting while a server is still starting always takes a second.

The task in `start_client` (`helix-lsp/src/lib.rs`) only logs the error, and `Registry::get` keeps handing the
client out. On quit, `Transport::send` in `helix-lsp/src/transport.rs` leaves its loop without
`shutdown_flushed.notify_one()`, so `close_language_servers` in `helix-view/src/editor.rs` waits for its limit.

**Confirmed by:** tests `server_that_failed_to_start_stays_registered_and_is_not_started_again` and
`quitting_waits_a_second_for_a_server_that_is_still_starting`

## Answers to the server are held back until it is initialized
**Known bug:** a server that sends `window/showMessageRequest` while it handles `initialize`, which the protocol
allows, and waits for the answer never finishes starting. It is then dead as described above.

`Transport::send` in `helix-lsp/src/transport.rs` queues everything except `initialize` and `initialized`. That is
meant for the editor's requests, but answers go into the same queue. Notifications to the server are not even
queued, they are dropped without a log entry. Let `Payload::Response` through.

**Confirmed by:** test `answers_to_the_server_are_held_back_until_it_is_initialized`

## Late inlay hints are marked as up to date
**Known bug:** hints can sit in the wrong place until you edit again or scroll. This happens when the answer to a
request from before your edit arrives after the edit, but before the editor is idle again (`idle-timeout`, 250 ms).
If the editor became idle first, a new request is already on its way and repairs it.

The callback in `compute_inlay_hints_for_view` (`helix-term/src/commands/lsp.rs`) places the hints in the current text
and sets `doc.inlay_hints_oudated = false`, without checking `doc.version()`. This undoes the flag that the edit has
just set. Drop the answer when the version has changed.

**Confirmed by:** test `late_inlay_hints_are_kept_at_outdated_positions`

## Two capabilities are announced but not supported
**Known bug:** `Client::initialize` in `helix-lsp/src/client.rs` tells servers things that are not true:

- `relative_pattern_support` for watched files. `Handler::run` in `helix-lsp/src/file_event.rs` only takes string
  patterns. A relative one is skipped without a log entry, so the server never hears of changes to those files.
- `related_document_support` for pull diagnostics. `handle_pull_diagnostics_response` in
  `helix-term/src/handlers/diagnostics.rs` never reads `related_documents`, so errors that a server reports
  for other files this way are lost.

A server trusts these flags and does not use another way. Implement the feature or remove the flag.

**Confirmed by:** tests `relative_watch_patterns_are_ignored` and `related_documents_of_pulled_diagnostics_are_ignored`

## The doc comment of `find_lsp_workspace` says the opposite of the code
In `helix-lsp/src/lib.rs`, when no root marker is found up to the workspace, the comment says the result is `None` if
`workspace_is_cwd` is false and the workspace if it is true. The code does the reverse. The comment also says that a
matching `root_dirs` entry without a marker is itself returned. The code returns the workspace, so
`workspace-lsp-roots = ["services/api"]` starts the server in the repository root if that directory has no marker.

Do not "fix" the code to follow the comment: that changes the root of every project without a marker. Which of the two is
intended for `root_dirs` is not clear.

**Confirmed by:** test `lsp_root_without_a_marker_is_not_what_the_doc_comment_says`

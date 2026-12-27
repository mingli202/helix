# Hidden assumptions and side effects

Things in this code base that the compiler will not tell you: code that silently depends on code somewhere else, functions
that do more than their name says, and orders of calls that must not change. Read the page for an area before you change it.

| Page | Covers |
|---|---|
| [ui.md](ui.md) | Keys, menus, prompts, pickers, popups, the explorer |
| [lsp.md](lsp.md) | Language servers, diagnostics, completion |
| [document.md](document.md) | Saving, paths, clipboard, undo, jumps, git diff |
| [events.md](events.md) | Saving on quit, jobs, hooks, the main loop, debugging |
| [commands.md](commands.md) | Commands, macros, `.`, key sequences, `:set`, shell |
| [render.md](render.md) | Drawing, themes, config loading |
| [syntax.md](syntax.md) | Tree-sitter, queries, `languages.toml`, grammars |
| [text.md](text.md) | Transactions, selections, positions, annotations |

## In the code

The same warnings are comments at the places where you would make the mistake:

- `NOTE:` works today, but breaks if you change it without knowing this.
- `BUG:` already misbehaves today.

Both end with the page to read. To list all of them: `grep -rn 'docs/assumptions/' --include='*.rs' .`

## The same few mistakes keep coming back

- **A key or name is repeated as a literal somewhere else.** Keys in `Menu`, command names, theme keys, language names.
  Search for the literal before you change it.
- **Text changes while a completion is previewed.** The preview is in the buffer, but language servers do not know about it.
  Accept or clear it before any other edit.
- **A late result is applied to newer text.** Cancelling a task does not take back a result that is already queued. Check the
  document version in the callback.
- **Jobs run after all waiting keys.** A key sequence or macro has finished before a job from its first key runs.
- **An early return skips the last step.** Saves and replies are lost this way. Look at what comes after the `?`.
- **Blocking the main loop** also stops the answers to language servers and debug adapters.

## Tests

Each entry says how it was confirmed, in nearly all cases by a test in `<crate>/tests/assumptions_<area>.rs`. The ones in
`helix-term` need the integration feature, and some need `python3`:

```sh
cargo test -p helix-term --profile integration --features integration --test assumptions_ui
cargo test -p helix-core --test assumptions_text
```

Tests with a `// BUG:` comment check the **wrong** behaviour of today. If you fix the bug, they fail. Then change the test to
expect the right behaviour, and remove the `BUG:` comment and the entry here.

When you find a new hidden assumption, add an entry, a test and a comment at the place where it can be broken.

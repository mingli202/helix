# Syntax, languages and loading
How languages, grammars, queries and context headers are found, merged and used. Read this before
changing `languages.toml`, `runtime/queries`, `helix-loader` or `helix-core/src/syntax.rs`.

## A query that inherits from its own name aborts the editor
**Known bug:** `read_query` in `helix-core/src/syntax.rs` leaves `; inherits:` lines to the
`tree-house` crate, which replaces them recursively and does not check for cycles. Themes do allow a
user file to inherit from the bundled file of the same name (`load_theme` in
`helix-view/src/theme.rs`), so it is natural to try it with queries.

To reproduce, start `~/.config/helix/runtime/queries/rust/highlights.scm` with `; inherits: rust`
and open a Rust file. The process dies with a stack overflow, and unsaved work is lost. Two languages
which inherit from each other do the same. No bundled query has a cycle.

**Confirmed by:** test `query_inheriting_from_its_own_name_aborts_the_process` in
`helix-core/tests/assumptions_syntax.rs`

## An empty `rainbow` list in a theme crashes the editor when rainbow brackets are on
**Known bug:** `Syntax::rainbow_highlights` (`helix-core/src/syntax.rs`) divides by
`Theme::rainbow_length()`. A missing or invalid `rainbow` gives six default colors, but
`rainbow = []` is accepted by `build_theme_values` (`helix-view/src/theme.rs`) and gives zero.

To reproduce, set `rainbow-brackets = true` and use a theme with `rainbow = []` on a Rust file. The
editor panics while drawing. Previewing the theme is enough.

The two functions share another rule: the rainbow styles must be the first styles of the theme,
because `rainbow_highlights` uses the numbers `0..rainbow_length` as style indexes. If you add
styles before them in `build_theme_values`, brackets get unrelated colors and nothing fails.

**Confirmed by:** tests `rainbow_highlights_panics_without_rainbow_styles` in
`helix-core/tests/assumptions_syntax.rs`, and `rendering_rainbow_brackets_with_an_empty_rainbow_panics`
and `rainbow_styles_are_the_first_highlights_of_a_theme` in `helix-term/tests/assumptions_syntax.rs`

## `WorkspaceTrust::fully_trusted` must not be used for the uses its doc comment recommends
The doc of `fully_trusted` (`helix-loader/src/workspace_trust.rs`) says it is for `hx --grammar build`
and `hx --health`. Those deliberately do not use it: `get_grammar_configs`
(`helix-loader/src/grammar.rs`) and `workspace_trust` (`helix-term/src/health.rs`) explain why. Today
only the integration test helpers call it.

With `fully_trusted`, the `.helix/languages.toml` of any cloned repository is merged into the config.
It can name a git URL, and `hx --grammar build` would compile code from there which Helix later loads.
Use `WorkspaceTrust::new` with the user's config in every real command.

**Confirmed by:** test `fully_trusted_lets_an_unknown_workspace_choose_grammars` in
`helix-loader/tests/assumptions_syntax.rs`

## One slow parse turns tree-sitter off for a buffer, and nothing turns it on again
**Known bug:** when `Syntax::update` fails, `Document::apply_impl` (`helix-view/src/document.rs`) sets
`syntax` to `None`. Later edits skip parsing because there is no syntax to update. A parse fails if it
takes longer than `PARSE_TIMEOUT` (500 ms, `helix-core/src/syntax.rs`).

To reproduce, paste tens of megabytes into a Rust file and undo. Highlighting, tree-sitter
indentation, textobjects and context headers are gone even though the text is small again. Only the
log says so. `:config-reload`, `:set-language` or reopening the file brings them back.

Code which uses `doc.syntax()` must therefore expect it to disappear at any edit.

**Confirmed by:** test `syntax_stays_off_after_one_slow_parse` in
`helix-term/tests/assumptions_syntax.rs`

## One bad query file turns off more than its own feature, and `hx --health` still shows ticks
`compile_syntax_config` (`helix-core/src/syntax.rs`) compiles `highlights.scm`, `injections.scm` and
`locals.scm` as one unit. The indent, textobject, tag, rainbow and context queries all need that unit.
So a typo in `injections.scm`, or a renamed node after a grammar update, removes highlighting,
indentation, textobjects, the symbol picker, rainbow brackets and context headers of the language. The
log has an error, which says "Failed to compile highlights" even if another file is to blame.

**Known bug:** `hx --health` prints a tick for each query file it can read. It does not compile them
(`languages` and `probe_treesitter_feature` in `helix-term/src/health.rs`).

Specific to this fork: `compile_context_query` rejects every predicate that is not built into the
query engine. One `#lua-match?` or `#set!` copied from an nvim query drops the whole `context.scm`.

Run `cargo xtask query-check <language>` after changing a query or a grammar revision.

**Confirmed by:** tests `one_bad_query_file_turns_off_other_features` in
`helix-core/tests/assumptions_syntax.rs` and `health_shows_a_tick_for_queries_which_do_not_compile` in
`helix-term/tests/assumptions_syntax.rs`

## A parser and its queries can come from different runtime directories
A parser only works with queries written for its version. But `find_runtime_file`
(`helix-loader/src/lib.rs`) searches the runtime directories for each file separately. Outside of
cargo, the user's config directory comes first, before `HELIX_RUNTIME`. `hx --grammar fetch` and
`hx --grammar build` write to the first directory, and ignore where the queries are.

Example: `HELIX_RUNTIME` points to this repo, and you once ran `hx --grammar fetch` and
`hx --grammar build` with the installed editor. The parsers are now in
`~/.config/helix/runtime/grammars`. After you pull, `cargo build` updates only the parsers in the repo. The installed editor uses the old
parsers from the config directory with the new queries from the repo. If a node was renamed, the
language loses all its features (see the section above), and rebuilding in the repo does not help.

If a query fails for no visible reason, look for an old library in the config directory first.

**Confirmed by:** test `parser_in_the_config_directory_is_used_with_queries_from_elsewhere` in
`helix-loader/tests/assumptions_syntax.rs`

## Changing the source of a grammar can leave the old parser in place
**Known bug:** `needs_recompile` (`helix-loader/src/grammar.rs`) only checks if `parser.c` or the
scanner in `src` is newer than the built library. It does not know which source the library was built
from.

To reproduce, build a grammar, then change its `source` to a local `path` whose files are older than
the library, as `book/src/guides/adding_languages.md` suggests for testing. `hx --grammar build`
says "already built" and you keep testing the old parser. Delete the library in `runtime/grammars`, or
`touch` the `parser.c`.

Headers are not checked either. The scanners of `typescript`, `tsx`, `php`, `php-only`, `fsharp`,
`ocaml` and `ocaml-interface` include a `common/scanner.h` outside of `src`. Changing only that file
does not rebuild them.

**Confirmed by:** test `changing_the_grammar_source_does_not_rebuild_if_the_files_are_older` in
`helix-loader/tests/assumptions_syntax.rs`. The part about headers is a code trace: `needs_recompile`
only gets the paths of the parser and scanner.

## Building this repo reads your personal `languages.toml`
`helix-term/build.rs` calls `fetch_grammars` and `build_grammars`. Both use `get_grammar_configs`
(`helix-loader/src/grammar.rs`), which merges `~/.config/helix/languages.toml` into the built-in file.

With `use-grammars = { only = ["rust"] }` in there, a clean clone builds only one parser, and tests for
other languages panic. A personal `[[grammar]]` entry puts another parser into the repo's
`runtime/grammars`, so queries are tested against the wrong version. A file that cannot be parsed
fails the build. Set `XDG_CONFIG_HOME` to an empty directory for a build that does not depend on
your machine.

**Confirmed by:** test `building_the_repo_uses_the_personal_languages_toml` in
`helix-loader/tests/assumptions_syntax.rs`

## The order of languages in `languages.toml` decides who gets a shared file extension
`Loader::new` (`helix-core/src/syntax.rs`) inserts each extension and shebang into a map. If two
languages list the same one, the last language wins and nothing warns you. Equally long globs also go
to the last language. Equally long `injection-regex` matches go to the first one (`language_for_match`).

**Known bug (specific to this fork):** the new `asm` language lists `asm` and `s` after `nasm` and
`gas`, so it takes their files. Open a `.asm` file: there is no `asm-lsp`, the indent is 4 instead of 8,
and toggling a comment inserts `//`, which NASM does not accept. `a.S` is still `nasm`. Markdown code
blocks tagged `asm` changed too, because an exact language name wins over `injection-regex`.

If you add a language, check that its extensions are free, or put it before the current owner.

**Confirmed by:** tests `asm_takes_files_from_gas_and_nasm`,
`no_new_file_extension_is_claimed_by_two_languages` and
`ties_go_to_the_last_language_for_files_but_to_the_first_for_injections` in
`helix-core/tests/assumptions_syntax.rs`

## Overriding any setting of a language moves it to the end of the list
**Known bug:** `merge_toml_values` (`helix-loader/src/lib.rs`) removes the built-in language, merges
the user's settings and appends the result. This changes the order, and the order decides who gets a
shared extension (see the section above).

To reproduce, put `[[language]] name = "prolog"` with `auto-format = true` into your `languages.toml`.
All `.pl` files are now Prolog instead of Perl. `forth` takes `.fs` from F#, and `php` takes `.inc`
from SourcePawn. In this fork, a setting for `gas` or `nasm` takes their files back from `asm`.

A fix should put the merged item back at its old position.

**Confirmed by:** test `overriding_a_language_moves_it_last_and_gives_it_shared_extensions` in
`helix-core/tests/assumptions_syntax.rs`

## A user's `languages.toml` is merged three levels deep, and deeper tables are replaced
`user_lang_config` (`helix-loader/src/config.rs`) calls `merge_toml_values` with a depth of 3. The
tables `language-server.<name>.config`, `language-server.<name>.environment` and `language.indent` are
at that limit. Setting one key in them drops all the built-in ones.

- `[language-server.rust-analyzer.config]` with only `check.command = "clippy"` removes the built-in
  inlay hint settings and `files.watcher = "server"`. The `tsc` settings of this fork are lost the same
  way.
- `indent = { tab-width = 2 }` fails with "missing field `unit`". Helix then offers to start with the
  built-in config, without anything from the user's file.

If you change the depth, or move a setting one table up or down, you change which user configs keep
working.

**Confirmed by:** tests `user_language_server_config_replaces_the_built_in_one` and
`setting_only_the_tab_width_makes_the_whole_languages_toml_invalid` in
`helix-core/tests/assumptions_syntax.rs`

## `auto-pairs = false` for a language means "use the global pairs"
**Known bug:** `deserialize_auto_pairs` (`helix-core/src/syntax/config.rs`) turns `false` into `None`,
which is also the value for "not set". `Document::auto_pairs` (`helix-view/src/document.rs`) then falls
back to the global pairs. The book says that the language setting wins.

To reproduce, set `auto-pairs = false` for `rust` and type `(` in a Rust file. You still get `()`. You
even get a pair for `'`, which the built-in Rust pairs leave out on purpose.

A fix must keep "off" and "not set" apart until `Document::auto_pairs`.

**Confirmed by:** tests `language_auto_pairs_false_falls_back_to_the_global_pairs` in
`helix-term/tests/assumptions_syntax.rs` and `language_auto_pairs_false_is_the_same_as_unset` in
`helix-core/tests/assumptions_syntax.rs`

## Textobjects that end exactly at the end of the file are not found
**Known bug:** `textobject_treesitter` (`helix-core/src/textobject.rs`) and `goto_treesitter_object`
(`helix-core/src/movement.rs`) give up if `end_byte >= len`. But `end_byte` is exclusive, so it is
equal to `len` for a node at the end of a file without a final newline.

To reproduce, run `printf 'fn a() {}\nfn b() {}' > x.rs`, open it and press `]f`. The cursor stays.
`maf` in the last function does nothing either.

**Confirmed by:** test `textobject_ending_at_the_end_of_the_file_is_not_found` in
`helix-core/tests/assumptions_syntax.rs`

## Context headers show the first line of a node, and only `@context` in `context.scm` has an effect
**Known bug (specific to this fork):** the context queries were copied from nvim-treesitter-context,
which uses more captures. Here `ContextQuery::new` (`helix-core/src/syntax.rs`) reads `@context` and
`@context.end`. The latter only fills `ContextHeaderLine::end_line`, which nothing reads: `render_view`
(`helix-term/src/ui/editor.rs`) draws one line, `start_line`. `@context.start` and `@context.final` are
ignored. `cargo xtask query-check` accepts any capture name.

To reproduce, open a Java class, put `@Override` on the line above a long method and scroll into the
method. The header is `@Override`, not the method. The same happens for attributes in PHP and C#, and
for a return type on its own line in C. `php/context.scm` marks the name with `@context.start` to avoid
this, without effect.

To fix it, use the other captures in `execute_context_query_for_node`. Editing them in the queries
does nothing. `book/src/guides/adding_languages.md` does not mention `context.scm` yet.

**Confirmed by:** test `context_header_is_the_first_line_of_the_node_not_the_name` in
`helix-core/tests/assumptions_syntax.rs`; `@context.start` renamed to `@context.nonsense` in a copy of
`php/context.scm`, then `cargo xtask query-check php` -> "Query check succeeded"

## The symbol picker ignores tag kinds it does not know, including methods
**Known bug:** `TagKind::from_name` (`helix-term/src/commands/syntax.rs`) matches the part after
`definition.` as a string. `method` is not in the list, so `tags_iter` skips it without a message. The
`tags.scm` files of Go, Ruby, C#, JavaScript and TypeScript use `@definition.method`, and the one of
Metamath uses `@definition.variable`.

To reproduce, open a Go file with a method and a function without a language server and press
`space s`. The method is not in the list.

If you copy a `tags.scm` from a grammar, compare its captures with `TagKind::from_name`.
`cargo xtask query-check` does not do that.

**Confirmed by:** test `syntax_symbol_picker_misses_methods` in `helix-term/tests/assumptions_syntax.rs`

## Language names are also used by the injection queries of other languages
`(#set! injection.language "x")` must be the exact `name` of a language. `language_for_marker`
(`helix-core/src/syntax.rs`) does not use `injection-regex` for these. An unknown name just gives no
injection, without a message, and `cargo xtask query-check` accepts it. So if you rename a language in
`languages.toml`, it is no longer highlighted inside other languages. Search `runtime/queries` for the
old name. The name is also the directory of the queries and the target of `; inherits:`.

**Known bug:** four bundled injections never happen. `cython` wants `printf` and `llvm-mir-yaml` wants
`mir`, but there are no such languages (the latter is called `llvm-mir`). `xwiki` wants `^groovy` and
`^velocity`, which look like regexes. `groovy` would work, `velocity` does not exist.

**Confirmed by:** tests `renaming_a_language_silently_stops_its_injections` and
`injection_queries_only_name_languages_which_exist` in `helix-core/tests/assumptions_syntax.rs`

## The `; inherits:` line is replaced as plain text
The names after `; inherits:` (see `read_query` in `helix-core/src/syntax.rs`) may only have lowercase
letters, `_` and `-`, with commas and no spaces between them. Anything else is not an error:

- `; inherits: a, b` inserts `a` and leaves the word `b` in the query. It does not compile, and the
  language loses its features.
- `; inherits: b2` looks for `b` and leaves a `2`.
- `; Inherits: a` is just a comment, and a misspelled name inserts nothing.

**Confirmed by:** test `inherits_line_is_replaced_as_plain_text` in
`helix-core/tests/assumptions_syntax.rs`

## Highlighting of local variables depends on the theme that was active during the last parse
**Known bug:** while parsing, `tree-house` only records definitions of locals which have a style in
the current theme. `Editor::set_theme_impl` (`helix-view/src/editor.rs`) updates the scopes but does not
parse again.

To reproduce, open a Go file with a theme that has no style for `variable.parameter`, then switch to a
theme that has one. The parameter gets its color, but its uses do not, until the next edit or
`:config-reload`.

`Application::refresh_config` handles this by setting the theme before it parses the documents. Keep
that order, and parse again if you change scopes elsewhere.

**Confirmed by:** test `changing_the_theme_does_not_update_highlights_of_locals` in
`helix-term/tests/assumptions_syntax.rs`

## `TsFeature` and `languages.toml` generate a table in the book
**Known bug (specific to this fork):** `book/src/generated/lang-support.md` is generated by
`cargo xtask docgen` from `TsFeature::all` (`helix-term/src/health.rs`) and the languages. It was not
generated again after `Context` and `asm` were added. The column "Treesitter Context" and the row for
`asm` are missing.

Only CI checks this, for pull requests and pushes to `master`. The next person who runs docgen gets a
change of every line of the table. Run `cargo xtask docgen` after changing a language or `TsFeature`.

**Confirmed by:** test `language_support_table_in_the_book_is_outdated` in
`helix-term/tests/assumptions_syntax.rs`; `cargo xtask docgen` in a copy of the repo -> only
`lang-support.md` changes, in all of its 345 lines

//! Pins down hidden assumptions around languages, grammars and queries.
//! Explained in `docs/assumptions/syntax.md`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use helix_core::{
    config::default_lang_loader,
    movement::{goto_treesitter_object, Direction},
    syntax::{
        config::{Configuration, FileType},
        read_query, Loader, Syntax,
    },
    textobject::{textobject_treesitter, TextObject},
    Range, Rope,
};

const CHILD: &str = "ASSUMPTIONS_SYNTAX_CHILD";

fn runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime")
}

/// The built-in languages.toml with a user's file merged in, like the editor does it.
fn config_with(user: &str) -> Result<Configuration, toml::de::Error> {
    let user = toml::from_str(user).unwrap();
    helix_loader::merge_toml_values(helix_loader::config::default_lang_config(), user, 3).try_into()
}

fn name_for_file(loader: &Loader, file: &str) -> String {
    let language = loader.language_for_filename(Path::new(file)).unwrap();
    loader.language(language).config().language_id.clone()
}

fn parse(loader: &Loader, language: &str, source: &str) -> (Rope, Syntax) {
    let text = Rope::from(source);
    let language = loader.language_for_name(language).unwrap();
    let syntax = Syntax::new(text.slice(..), language, loader).unwrap();
    (text, syntax)
}

/// Runs one test of this binary again in its own process, with `queries` in the user's runtime
/// directory. Runtime directories are read once per process, and one of the tests aborts.
fn run_child(test: &str, queries: &[(&str, &str)]) -> Output {
    let config = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("assumptions_syntax_{test}"));
    let _ = fs::remove_dir_all(&config);
    for (file, text) in queries {
        let file = config.join("helix/runtime/queries").join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("XDG_CONFIG_HOME", &config)
        .env("HELIX_RUNTIME", runtime())
        .env_remove("CARGO_MANIFEST_DIR")
        .output()
        .unwrap()
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// SYNTAX-02
#[test]
fn language_auto_pairs_false_is_the_same_as_unset() {
    let auto_pairs = |user: &str| {
        let config = config_with(user).unwrap();
        let mut languages = config.language.into_iter();
        languages
            .find(|l| l.language_id == "go")
            .unwrap()
            .auto_pairs
    };
    assert!(auto_pairs("").is_none());
    assert!(auto_pairs("[[language]]\nname = 'go'\nauto-pairs = true").is_some());
    // BUG: "disabled" should be different from "not configured"
    assert!(auto_pairs("[[language]]\nname = 'go'\nauto-pairs = false").is_none());
}

// SYNTAX-03
#[test]
fn asm_takes_files_from_gas_and_nasm() {
    let loader = default_lang_loader();
    // BUG: these belonged to `gas` and `nasm`, which have a language server and other comment tokens
    assert_eq!(name_for_file(&loader, "/x/a.s"), "asm");
    assert_eq!(name_for_file(&loader, "/x/a.asm"), "asm");
    assert_eq!(name_for_file(&loader, "/x/a.S"), "nasm");

    let config = |name: &str| {
        let language = loader.language_for_name(name.to_owned()).unwrap();
        loader.language(language).config().clone()
    };
    assert!(config("asm").language_servers.is_empty());
    for (name, token) in [("asm", "//"), ("nasm", ";"), ("gas", "#")] {
        assert_eq!(config(name).comment_tokens.as_ref().unwrap(), &[token]);
        assert_eq!(config(name).language_servers.is_empty(), name == "asm");
    }
}

// SYNTAX-03
#[test]
fn no_new_file_extension_is_claimed_by_two_languages() {
    let mut claims = BTreeMap::<String, usize>::new();
    for language in config_with("").unwrap().language {
        for file_type in language.file_types {
            if let FileType::Extension(extension) = file_type {
                *claims.entry(extension).or_default() += 1;
            }
        }
    }
    let shared: Vec<_> = claims.iter().filter(|(_, n)| **n > 1).collect();
    let shared: Vec<_> = shared.iter().map(|(ext, _)| ext.as_str()).collect();
    // The last of the languages in languages.toml gets the files. Check that before adding one.
    assert_eq!(
        shared,
        [
            "asm",
            "bas",
            "cl",
            "fs",
            "inc",
            "pl",
            "properties",
            "s",
            "sc",
            "v"
        ]
    );
}

// SYNTAX-04
#[test]
fn overriding_a_language_moves_it_last_and_gives_it_shared_extensions() {
    let default = default_lang_loader();
    for (language, file, owner) in [
        ("prolog", "/x/a.pl", "perl"),
        ("forth", "/x/a.fs", "fsharp"),
        ("php", "/x/a.inc", "sourcepawn"),
    ] {
        assert_eq!(name_for_file(&default, file), owner);
        // BUG: an unrelated setting should not change which files a language gets
        let user = format!("[[language]]\nname = '{language}'\nauto-format = true");
        let loader = Loader::new(config_with(&user).unwrap()).unwrap();
        assert_eq!(name_for_file(&loader, file), language);
    }
}

// SYNTAX-04
#[test]
fn ties_go_to_the_last_language_for_files_but_to_the_first_for_injections() {
    let language = |name: &str| {
        format!(
            "[[language]]\nname = '{name}'\nscope = '{name}'\ninjection-regex = 'xyz'\n\
             file-types = [{{ glob = '*.xyz' }}]\nshebangs = ['xyz']\n"
        )
    };
    let config = toml::from_str(&[language("first"), language("last")].concat()).unwrap();
    let loader = Loader::new(config).unwrap();
    let name = |language| loader.language(language).config().language_id.as_str();

    assert_eq!(name_for_file(&loader, "/x/a.xyz"), "last");
    let shebang = Rope::from("#!/bin/xyz\n");
    let language = loader.language_for_shebang(shebang.slice(..)).unwrap();
    assert_eq!(name(language), "last");
    let fence = Rope::from("xyz");
    let language = loader.language_for_match(fence.slice(..)).unwrap();
    assert_eq!(name(language), "first");
}

// SYNTAX-05
#[test]
fn user_language_server_config_replaces_the_built_in_one() {
    let server = |user: &str, name: &str| {
        let mut config = config_with(user).unwrap();
        config.language_server.remove(name).unwrap().config.unwrap()
    };
    let built_in = server("", "rust-analyzer");
    assert!(built_in.get("inlayHints").is_some() && built_in.get("files").is_some());

    let user = "[language-server.rust-analyzer.config]\ncheck.command = 'clippy'";
    assert_eq!(
        server(user, "rust-analyzer"),
        serde_json::json!({ "check": { "command": "clippy" } })
    );

    assert!(server("", "tsc").as_object().unwrap().len() > 1);
    let user = "[language-server.tsc.config]\nx = 1";
    assert_eq!(server(user, "tsc"), serde_json::json!({ "x": 1 }));
}

// SYNTAX-05
#[test]
fn setting_only_the_tab_width_makes_the_whole_languages_toml_invalid() {
    let user = "[[language]]\nname = 'rust'\nindent = { tab-width = 2 }";
    let err = config_with(user).unwrap_err().to_string();
    assert!(err.contains("missing field `unit`"), "{err}");
}

// SYNTAX-07
#[test]
fn context_header_is_the_first_line_of_the_node_not_the_name() {
    let loader = default_lang_loader();
    let headers = |language: &str, source: &str| -> Vec<String> {
        let pos = source.find('|').unwrap();
        let (text, syntax) = parse(&loader, language, &source.replacen('|', "", 1));
        syntax
            .context_lines(text.slice(..), &loader, pos as u32)
            .into_iter()
            .map(|line| text.line(line.start_line).to_string().trim().to_owned())
            .collect()
    };
    // BUG: the header should name the class or function
    assert_eq!(
        headers(
            "java",
            "class A {\n  @Override\n  public void foo() {\n    |\n  }\n}\n"
        ),
        ["class A {", "@Override"]
    );
    // The PHP query marks the name with `@context.start`, which nothing reads
    let query = fs::read_to_string(runtime().join("queries/php/context.scm")).unwrap();
    assert!(query.contains("name: (_) @context.start"));
    assert_eq!(
        headers(
            "php",
            "<?php\n#[Attr]\nclass Foo {\n  #[Get]\n  public function b() {\n    |$x = 1;\n  }\n}\n"
        ),
        ["#[Attr]", "#[Get]"]
    );
    assert_eq!(
        headers(
            "c-sharp",
            "class A {\n  [Attr]\n  public void F() {\n    |x = 1;\n  }\n}\n"
        ),
        ["class A {", "[Attr]"]
    );
    assert_eq!(
        headers("c", "static int\nfoo(int a)\n{\n  |x = 1;\n}\n"),
        ["static int"]
    );
}

// SYNTAX-08
#[test]
fn textobject_ending_at_the_end_of_the_file_is_not_found() {
    let loader = default_lang_loader();
    let next_function = |source: &str| {
        let (text, syntax) = parse(&loader, "rust", source);
        let (text, start) = (text.slice(..), Range::point(0));
        goto_treesitter_object(
            text,
            start,
            "function",
            Direction::Forward,
            &syntax,
            &loader,
            1,
        )
    };
    let around_function = |source: &str| {
        let (text, syntax) = parse(&loader, "rust", source);
        let (text, start, around) = (text.slice(..), Range::point(19), TextObject::Around);
        textobject_treesitter(text, start, around, "function", &syntax, &loader, 1)
    };
    assert_eq!(
        next_function("fn a() {}\nfn b() { x }\n"),
        Range::new(10, 22)
    );
    assert_eq!(
        around_function("fn a() {}\nfn b() { x }\n"),
        Range::new(10, 22)
    );
    // BUG: both should find 10..22 without the final newline too
    assert_eq!(next_function("fn a() {}\nfn b() { x }"), Range::point(0));
    assert_eq!(around_function("fn a() {}\nfn b() { x }"), Range::point(19));
}

// SYNTAX-09
#[test]
fn one_bad_query_file_turns_off_other_features() {
    const JAVA: &str = "class A {\n  void foo() {\n    x = 1;\n  }\n}\n";
    // Pattern copied from a plugin which has more predicates
    const CONTEXT: &str = "(class_declaration) @context\n\
        ((method_declaration) @context (#lua-match? @context \"x\"))\n";

    let loader = default_lang_loader();
    let rust = loader.language_for_name("rust").unwrap();
    let java = loader.language_for_name("java").unwrap();
    let is_child = std::env::var_os(CHILD).is_some();

    // `injections.scm` is broken in the child
    assert_eq!(loader.indent_query(rust).is_none(), is_child);
    assert_eq!(loader.textobject_query(rust).is_none(), is_child);
    assert_eq!(loader.tag_query(rust).is_none(), is_child);
    let text = Rope::from("fn a() {}\n");
    assert_eq!(
        Syntax::new(text.slice(..), rust, &loader).is_err(),
        is_child
    );
    for file in ["indents.scm", "textobjects.scm", "tags.scm"] {
        assert!(helix_loader::grammar::load_runtime_file("rust", file).is_ok());
    }

    // `context.scm` has one unsupported predicate in the child
    let (text, syntax) = parse(&loader, "java", JAVA);
    let context = syntax.context_lines(text.slice(..), &loader, 30);
    assert_eq!(context.is_empty(), is_child);
    assert!(loader.textobject_query(java).is_some());

    if !is_child {
        let queries = [
            ("rust/injections.scm", "(nope"),
            ("java/context.scm", CONTEXT),
        ];
        assert_success(run_child(
            "one_bad_query_file_turns_off_other_features",
            &queries,
        ));
    }
}

// SYNTAX-13
#[test]
fn query_inheriting_from_its_own_name_aborts_the_process() {
    if std::env::var_os(CHILD).is_some() {
        read_query("rust", "highlights.scm");
        return;
    }
    let output = run_child(
        "query_inheriting_from_its_own_name_aborts_the_process",
        &[("rust/highlights.scm", "; inherits: rust\n")],
    );
    // BUG: opening a Rust file with this query kills the editor
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("has overflowed its stack"), "{stderr}");
}

// SYNTAX-13
#[test]
fn inherits_line_is_replaced_as_plain_text() {
    if std::env::var_os(CHILD).is_none() {
        let queries = [
            ("a/x.scm", "(a)"),
            ("b/x.scm", "(b)"),
            ("b2/x.scm", "(b2)"),
            ("no-space/x.scm", "; inherits: a,b\n(own)"),
            ("space/x.scm", "; inherits: a, b\n(own)"),
            ("digit/x.scm", "; inherits: b2\n(own)"),
            ("upper/x.scm", "; Inherits: a\n(own)"),
            ("typo/x.scm", "; inherits: aa\n(own)"),
            ("json/highlights.scm", "; inherits: a, b\n(string) @string"),
            ("toml/highlights.scm", "; inherits: a,b\n(string) @string"),
        ];
        return assert_success(run_child(
            "inherits_line_is_replaced_as_plain_text",
            &queries,
        ));
    }
    let words = |language| -> Vec<String> {
        let query = read_query(language, "x.scm");
        query.split_whitespace().map(str::to_owned).collect()
    };
    assert_eq!(words("no-space"), ["(a)", "(b)", "(own)"]);
    assert_eq!(words("space"), ["(a)", "b", "(own)"]);
    assert_eq!(words("digit"), ["(b)", "2", "(own)"]);
    assert_eq!(words("upper"), [";", "Inherits:", "a", "(own)"]);
    assert_eq!(words("typo"), ["(own)"]);

    // The leftover word makes the query invalid
    let loader = default_lang_loader();
    let parses = |language: &str| {
        let language = loader.language_for_name(language.to_owned()).unwrap();
        Syntax::new(Rope::from("\n").slice(..), language, &loader).is_ok()
    };
    assert!(parses("toml"));
    assert!(!parses("json"));
}

// SYNTAX-14
#[test]
#[should_panic(expected = "divisor of zero")]
fn rainbow_highlights_panics_without_rainbow_styles() {
    let loader = default_lang_loader();
    let (text, syntax) = parse(&loader, "rust", "fn a() { (1) }\n");
    // BUG: a theme with `rainbow = []` gives the length 0
    syntax.rainbow_highlights(text.slice(..), 0, &loader, ..);
}

// SYNTAX-20
#[test]
fn renaming_a_language_silently_stops_its_injections() {
    let layers = |loader: &Loader| {
        let source = "fn a() { Regex::new(r\"a+\"); }\n";
        let (_, syntax) = parse(loader, "rust", source);
        let pos = source.find("a+").unwrap() as u32;
        syntax.layers_for_byte_range(pos, pos + 1).count()
    };
    let mut config = config_with("").unwrap();
    assert_eq!(layers(&Loader::new(config).unwrap()), 2);

    config = config_with("").unwrap();
    let mut languages = config.language.iter_mut();
    let regex = languages.find(|l| l.language_id == "regex").unwrap();
    regex.language_id = "regexp".into();
    regex.grammar = Some("regex".into());
    assert_eq!(layers(&Loader::new(config).unwrap()), 1);
}

// SYNTAX-20
#[test]
fn injection_queries_only_name_languages_which_exist() {
    let loader = default_lang_loader();
    let name = regex::Regex::new(r#"(?m)^[^;\n]*#set! injection\.language "([^"]+)""#).unwrap();
    let mut unknown = BTreeSet::new();
    let mut found = 0;
    for entry in fs::read_dir(runtime().join("queries")).unwrap() {
        let dir = entry.unwrap().path();
        let Ok(query) = fs::read_to_string(dir.join("injections.scm")) else {
            continue;
        };
        for capture in name.captures_iter(&query) {
            found += 1;
            if loader.language_for_name(capture[1].to_owned()).is_none() {
                let dir = dir.file_name().unwrap().to_str().unwrap();
                unknown.insert(format!("{dir}: {}", &capture[1]));
            }
        }
    }
    assert!(found > 100);
    // BUG: these injections never happen
    let expected = [
        "cython: printf",
        "llvm-mir-yaml: mir",
        "xwiki: ^groovy",
        "xwiki: ^velocity",
    ]
    .map(String::from);
    assert_eq!(unknown, BTreeSet::from(expected));
}

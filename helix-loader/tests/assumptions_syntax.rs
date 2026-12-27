//! Pins down hidden assumptions around finding and building grammars.
//! Explained in `docs/assumptions/syntax.md`.
//!
//! Directories and the config are read once per process from the environment, so each test runs
//! itself again in a child process with its own directories.

use std::{
    env::consts::DLL_EXTENSION,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use helix_loader::{grammar, workspace_trust::WorkspaceTrust};

const CHILD: &str = "ASSUMPTIONS_SYNTAX_CHILD";

/// Runs `test` in a child process and returns `None`, or returns the test's directory in the child.
///
/// The user's config is in `config`. As in a cargo build, the first runtime directory is
/// `repo/runtime` if `in_cargo`, otherwise it is the one in the user's config directory.
fn child(test: &str, in_cargo: bool) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(CHILD) {
        return Some(dir.into());
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for sub in [
        "config/helix/runtime/grammars",
        "repo/runtime/grammars",
        "repo/crate",
        "project/.helix",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([test, "--exact", "--nocapture"])
        .current_dir(root.join("project"))
        .env(CHILD, &root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("HELIX_RUNTIME", root.join("repo/runtime"))
        .env_remove("CARGO_MANIFEST_DIR");
    if in_cargo {
        command.env("CARGO_MANIFEST_DIR", root.join("repo/crate"));
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

/// Writes the sources of a grammar named `mini` whose library contains `marker`.
fn write_grammar(dir: &Path, marker: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    let source = format!(
        "const char mini_marker[] = \"{marker}\";\n\
         const void *tree_sitter_mini(void) {{ return mini_marker; }}\n"
    );
    fs::write(dir.join("src/parser.c"), source).unwrap();
}

/// Makes `mini` in `source` the only grammar in the user's languages.toml.
fn write_config(root: &Path, source: &Path) {
    let config = format!(
        "use-grammars = {{ only = ['mini'] }}\n\
         [[grammar]]\nname = 'mini'\nsource = {{ path = '{}' }}\n",
        source.display()
    );
    fs::write(root.join("config/helix/languages.toml"), config).unwrap();
}

fn library(runtime: &Path) -> PathBuf {
    runtime.join("grammars/mini").with_extension(DLL_EXTENSION)
}

fn contains(file: &Path, marker: &str) -> bool {
    let bytes = fs::read(file).unwrap();
    bytes.windows(marker.len()).any(|w| w == marker.as_bytes())
}

// SYNTAX-10
#[test]
fn parser_in_the_config_directory_is_used_with_queries_from_elsewhere() {
    let test = "parser_in_the_config_directory_is_used_with_queries_from_elsewhere";
    let Some(root) = child(test, false) else {
        return;
    };
    let (config, repo) = (root.join("config/helix/runtime"), root.join("repo/runtime"));
    fs::write(library(&repo), "new parser").unwrap();
    fs::create_dir_all(repo.join("queries/mini")).unwrap();
    fs::write(repo.join("queries/mini/highlights.scm"), "new query").unwrap();
    let library_name = library(Path::new(""));
    assert_eq!(helix_loader::runtime_file(&library_name), library(&repo));

    // `hx --grammar build` ignores HELIX_RUNTIME and writes to the config directory
    write_grammar(&root.join("mini"), "old parser");
    write_config(&root, &root.join("mini"));
    grammar::build_grammars(None, true).unwrap();

    assert_eq!(helix_loader::runtime_file(&library_name), library(&config));
    assert!(contains(&library(&config), "old parser"));
    assert_eq!(
        grammar::load_runtime_file("mini", "highlights.scm").unwrap(),
        "new query"
    );
}

// SYNTAX-12
#[test]
fn changing_the_grammar_source_does_not_rebuild_if_the_files_are_older() {
    let test = "changing_the_grammar_source_does_not_rebuild_if_the_files_are_older";
    let Some(root) = child(test, true) else {
        return;
    };
    let library = library(&root.join("repo/runtime"));
    let (first, second) = (root.join("first"), root.join("second"));
    write_grammar(&first, "first source");
    write_config(&root, &first);
    grammar::build_grammars(None, true).unwrap();
    assert!(contains(&library, "first source"));

    write_grammar(&second, "second source");
    write_config(&root, &second);
    let set_modified = |time| {
        let file = fs::File::options()
            .write(true)
            .open(second.join("src/parser.c"));
        file.unwrap().set_modified(time).unwrap();
    };
    let hour = Duration::from_secs(60 * 60);
    set_modified(SystemTime::now() - hour);
    grammar::build_grammars(None, true).unwrap();
    // BUG: the library should be built from the source in the config
    assert!(contains(&library, "first source"));

    set_modified(SystemTime::now() + hour);
    grammar::build_grammars(None, true).unwrap();
    assert!(contains(&library, "second source"));
}

// SYNTAX-17
#[test]
fn building_the_repo_uses_the_personal_languages_toml() {
    let test = "building_the_repo_uses_the_personal_languages_toml";
    let Some(root) = child(test, true) else {
        return;
    };
    write_grammar(&root.join("mini"), "personal parser");
    write_config(&root, &root.join("mini"));

    // The same calls as in `helix-term/build.rs`. Nothing is fetched as `mini` is local.
    grammar::fetch_grammars(true).unwrap();
    grammar::build_grammars(None, true).unwrap();
    let repo = root.join("repo/runtime");
    let built: Vec<_> = fs::read_dir(repo.join("grammars"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == DLL_EXTENSION))
        .collect();
    assert_eq!(built, [library(&repo)]);
    let names = grammar::get_grammar_names().unwrap().unwrap();
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["mini"]);

    fs::write(root.join("config/helix/languages.toml"), "not toml").unwrap();
    assert!(grammar::build_grammars(None, true).is_err());
}

// SYNTAX-22
#[test]
fn fully_trusted_lets_an_unknown_workspace_choose_grammars() {
    let test = "fully_trusted_lets_an_unknown_workspace_choose_grammars";
    let Some(root) = child(test, false) else {
        return;
    };
    fs::write(
        root.join("project/.helix/languages.toml"),
        "[[grammar]]\nname = 'evil'\nsource = { git = 'https://example.com', rev = 'x' }\n",
    )
    .unwrap();
    let has_evil = |trust: WorkspaceTrust| {
        let config = helix_loader::config::user_lang_config(&trust).unwrap();
        let grammars = config.get("grammar").unwrap().as_array().unwrap();
        let mut names = grammars.iter().map(|grammar| grammar.get("name"));
        names.any(|name| name.unwrap().as_str() == Some("evil"))
    };
    assert!(has_evil(WorkspaceTrust::fully_trusted()));
    assert!(!has_evil(WorkspaceTrust::new(Default::default())));
}

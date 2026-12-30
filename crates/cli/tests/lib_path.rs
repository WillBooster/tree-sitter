use std::{
    env::consts::DLL_EXTENSION,
    fs,
    path::Path,
    process::{Command, Output},
    time::{Duration, SystemTime},
};

const GRAMMAR_JSON: &str = r#"{
  "name": "words",
  "rules": {
    "source_file": { "type": "REPEAT", "content": { "type": "SYMBOL", "name": "word" } },
    "word": { "type": "PATTERN", "value": "[a-z]+" }
  },
  "extras": [{ "type": "PATTERN", "value": "\\s" }]
}"#;

const TREE_SITTER_JSON: &str = r#"{
  "grammars": [{ "name": "words", "scope": "source.words", "path": ".", "file-types": ["words"] }],
  "metadata": { "version": "0.1.0" }
}"#;

const CORPUS: &str =
    "==========\nWords\n==========\n\nab cd\n\n---\n\n(source_file (word) (word))\n";

#[test]
fn listing_languages_preserves_the_macos_parser_cache() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("Library/Caches");
    let lib = cache.join("tree-sitter/lib");
    fs::create_dir_all(&lib).unwrap();
    let parser = lib.join("words.dylib");
    fs::write(&parser, b"cached parser").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_tree-sitter"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", cache)
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env_remove("TREE_SITTER_LIBDIR")
        .arg("dump-languages")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(parser).unwrap(), b"cached parser");
}

#[test]
fn test_commands_with_lib_path_leave_the_parser_cache_alone() {
    let temp_dir = tempfile::tempdir().unwrap();
    let grammar_dir = temp_dir.path().join("grammar");
    let cache_dir = temp_dir.path().join("cache");
    fs::create_dir_all(grammar_dir.join("src")).unwrap();
    fs::create_dir_all(grammar_dir.join("test/corpus")).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(grammar_dir.join("src/grammar.json"), GRAMMAR_JSON).unwrap();
    fs::write(grammar_dir.join("tree-sitter.json"), TREE_SITTER_JSON).unwrap();
    fs::write(grammar_dir.join("test/corpus/words.txt"), CORPUS).unwrap();
    fs::write(grammar_dir.join("input.words"), "ab cd\n").unwrap();

    let lib_path = temp_dir.path().join(format!("words.{DLL_EXTENSION}"));
    let lib_path = lib_path.to_str().unwrap();
    run(&grammar_dir, &cache_dir, &["generate", "src/grammar.json"]);
    run(
        &grammar_dir,
        &cache_dir,
        &["build", "--output", lib_path, "."],
    );
    assert_cache_is_empty(&cache_dir, "build --output");

    let lib_args = ["--lib-path", lib_path, "--lang-name", "words"];
    for args in [
        &["fuzz", "--iterations", "1", "--edits", "1"][..],
        &["test"],
        &["parse", "input.words"],
        &["parse", "--test-number", "1"],
    ] {
        let output = run(&grammar_dir, &cache_dir, &[args, &lib_args].concat());
        // `fuzz` exits successfully even when a case fails, and logs the summary to stderr.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("failed fuzzing"),
            "{args:?} reported a failure:\n{stderr}"
        );
        assert_cache_is_empty(&cache_dir, &args.join(" "));
    }

    let corpus_dir = temp_dir.path().join("broken");
    fs::create_dir_all(corpus_dir.join("src")).unwrap();
    fs::create_dir_all(corpus_dir.join("test/corpus")).unwrap();
    fs::write(corpus_dir.join("src/grammar.json"), "{").unwrap();
    fs::write(corpus_dir.join("test/corpus/words.txt"), CORPUS).unwrap();
    run(
        &corpus_dir,
        &cache_dir,
        &[&["test"][..], &lib_args].concat(),
    );
    assert_cache_is_empty(&cache_dir, "test next to an unreadable grammar");

    // Corpus tests of the other grammars in the same tree-sitter.json still run on parsers compiled
    // from their sources, while the named grammar comes from the library, as does a grammar that
    // shares its path (and so its parser) and sorts before it.
    let multi_dir = temp_dir.path().join("multi");
    fs::create_dir_all(multi_dir.join("src")).unwrap();
    fs::create_dir_all(multi_dir.join("other/src")).unwrap();
    fs::create_dir_all(multi_dir.join("test/corpus")).unwrap();
    fs::write(multi_dir.join("src/grammar.json"), GRAMMAR_JSON).unwrap();
    fs::write(
        multi_dir.join("other/src/grammar.json"),
        GRAMMAR_JSON
            .replace("words", "numbers")
            .replace("[a-z]+", "[0-9]+"),
    )
    .unwrap();
    fs::write(
        multi_dir.join("tree-sitter.json"),
        TREE_SITTER_JSON.replace(
            "}],",
            r#"}, { "name": "numbers", "scope": "source.numbers", "path": "other" }, { "name": "alias", "scope": "source.alias", "path": "." }],"#,
        ),
    )
    .unwrap();
    fs::write(
        multi_dir.join("test/corpus/both.txt"),
        format!(
            "{CORPUS}\n==========\nNumbers\n:language(numbers)\n==========\n\n12 34\n\n---\n\n\
             (source_file (word) (word))\n"
        ),
    )
    .unwrap();
    run(
        &multi_dir.join("other"),
        &cache_dir,
        &["generate", "src/grammar.json"],
    );
    run(&multi_dir, &cache_dir, &[&["test"][..], &lib_args].concat());
    let cached = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    assert!(
        cached.iter().all(|name| name.starts_with("numbers")) && !cached.is_empty(),
        "test with grammars besides the library cached {cached:?}"
    );
}

#[test]
fn cached_parsers_distinguish_checkouts_of_the_same_grammar() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let letters = root.path().join("letters");
    let digits = root.path().join("digits");
    fs::write(
        root.path().join("config.json"),
        r#"{"parser-directories":[]}"#,
    )
    .unwrap();
    for (dir, pattern, input) in [(&letters, "[a-z]+", "abc"), (&digits, "[0-9]+", "123")] {
        fs::create_dir_all(dir.join("src")).unwrap();
        let mut grammar: serde_json::Value = serde_json::from_str(GRAMMAR_JSON).unwrap();
        grammar["rules"]["word"]["value"] = pattern.into();
        fs::write(dir.join("src/grammar.json"), grammar.to_string()).unwrap();
        fs::write(dir.join("tree-sitter.json"), TREE_SITTER_JSON).unwrap();
        fs::write(dir.join("input.words"), input).unwrap();
        run(dir, &cache, &["generate", "src/grammar.json"]);
    }
    for dir in [&letters, &digits, &letters] {
        run(
            dir,
            &cache,
            &["parse", "--config-path", "../config.json", "input.words"],
        );
    }
}

#[test]
fn relative_parser_directories_track_external_files_in_the_cache() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    let cache = root.join("cache");
    let grammar = root.join("parsers/tree-sitter-words");
    fs::create_dir_all(grammar.join("src")).unwrap();
    fs::write(grammar.join("src/grammar.json"), GRAMMAR_JSON).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_str(TREE_SITTER_JSON).unwrap();
    manifest["grammars"][0]["external-files"] = serde_json::json!(["src/tree_sitter/parser.h"]);
    fs::write(grammar.join("tree-sitter.json"), manifest.to_string()).unwrap();
    run(&grammar, &cache, &["generate", "src/grammar.json"]);
    fs::write(
        root.join("config.json"),
        r#"{"parser-directories":["parsers"]}"#,
    )
    .unwrap();
    fs::write(root.join("input.words"), "ab cd").unwrap();

    let args = ["parse", "--config-path", "config.json", "input.words"];
    let parse = || run(root, &cache, &args);
    parse();
    let library = fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let modified = || fs::metadata(&library).unwrap().modified().unwrap();
    let advance = |path: &Path, after: SystemTime| {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(after + Duration::from_secs(3600))
            .unwrap();
    };
    advance(&library, SystemTime::now());
    let cached = modified();
    parse();
    assert_eq!(modified(), cached);

    advance(&grammar.join("src/tree_sitter/parser.h"), cached);
    parse();
    assert_ne!(modified(), cached);
}

fn run(dir: &Path, cache_dir: &Path, args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_tree-sitter"))
        .args(args)
        .current_dir(dir)
        .env("TREE_SITTER_LIBDIR", cache_dir)
        .env("XDG_CACHE_HOME", cache_dir.with_file_name("xdg-cache"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "tree-sitter {args:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

fn assert_cache_is_empty(cache_dir: &Path, command: &str) {
    let entries = fs::read_dir(cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert!(
        entries.is_empty(),
        "`{command}` wrote to the parser cache: {entries:?}"
    );
}

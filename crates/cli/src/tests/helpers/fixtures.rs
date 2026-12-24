use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use anyhow::Context;
use tree_sitter::Language;
use tree_sitter_generate::{ALLOC_HEADER, ARRAY_HEADER, load_grammar_file};
use tree_sitter_loader::{CompileConfig, Loader};

use crate::tests::generate_parser;

include!("./dirs.rs");

static TEST_LOADER: LazyLock<Loader> = LazyLock::new(|| {
    let mut loader = Loader::with_parser_lib_path(SCRATCH_DIR.clone());
    if env::var("TREE_SITTER_GRAMMAR_DEBUG").is_ok() {
        loader.debug_build(true);
    }
    loader
});

// Prevents parallel tests from racing on the same per-grammar
// `src_dir/tree_sitter/` and observing a half-rewritten header.
static WRITTEN_HEADER_DIRS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

#[cfg(feature = "wasm")]
pub static ENGINE: LazyLock<tree_sitter::wasmtime::Engine> = LazyLock::new(Default::default);

pub fn fixtures_dir() -> &'static Path {
    &FIXTURES_DIR
}

pub fn scratch_dir() -> &'static Path {
    &SCRATCH_DIR
}

pub fn get_language(name: &str) -> Language {
    let src_dir = GRAMMARS_DIR.join(name).join("src");
    let mut config = CompileConfig::new(&src_dir, None, None);
    config.header_paths.push(&HEADER_DIR);
    TEST_LOADER.load_language_at_path(config).unwrap()
}

pub fn fixture_node_types(name: &str) -> Vec<serde_json::Value> {
    let grammar = fs::read_to_string(
        fixtures_dir()
            .join("test_grammars")
            .join(name)
            .join("grammar.js"),
    )
    .unwrap();
    generate_node_types(&grammar)
}

pub fn generate_node_types(grammar: &str) -> Vec<serde_json::Value> {
    generate_node_types_with_parser(grammar, false)
}

pub fn generate_node_types_with_parser(
    grammar: &str,
    generate_parser: bool,
) -> Vec<serde_json::Value> {
    let directory = tempfile::tempdir_in(scratch_dir()).unwrap();
    fs::write(directory.path().join("grammar.js"), grammar).unwrap();
    tree_sitter_generate::generate_parser_in_directory(
        directory.path(),
        None::<PathBuf>,
        None::<PathBuf>,
        None,
        None,
        generate_parser,
        tree_sitter_generate::OptLevel::default(),
        &mut Vec::new(),
    )
    .unwrap();
    serde_json::from_slice(&fs::read(directory.path().join("src/node-types.json")).unwrap())
        .unwrap()
}

pub fn get_test_fixture_language(name: &str) -> Language {
    get_test_fixture_language_internal(name, false)
}

#[cfg(feature = "wasm")]
pub fn get_test_fixture_language_wasm(name: &str) -> Language {
    get_test_fixture_language_internal(name, true)
}

fn get_test_fixture_language_internal(name: &str, wasm: bool) -> Language {
    let grammar_dir_path = fixtures_dir().join("test_grammars").join(name);
    let grammar_json = load_grammar_file(&grammar_dir_path.join("grammar.js"), None).unwrap();
    let (parser_name, parser_code) = generate_parser(&grammar_json).unwrap();
    get_test_language_internal(
        &parser_name,
        &parser_code,
        Some(&grammar_dir_path),
        tree_sitter::PARSER_HEADER,
        wasm,
        None,
    )
}

pub fn get_test_language(name: &str, parser_code: &str, path: Option<&Path>) -> Language {
    get_test_language_internal(
        name,
        parser_code,
        path,
        tree_sitter::PARSER_HEADER,
        false,
        None,
    )
}

#[cfg(feature = "wasm")]
pub fn get_test_language_wasm(name: &str, parser_code: &str) -> Language {
    get_test_language_wasm_with_scanner(name, parser_code, None)
}

#[cfg(feature = "wasm")]
pub fn get_test_language_wasm_with_scanner(
    name: &str,
    parser_code: &str,
    path: Option<&Path>,
) -> Language {
    get_test_language_internal(
        name,
        parser_code,
        path,
        tree_sitter::PARSER_HEADER,
        true,
        None,
    )
}

pub fn get_test_language_with_header(
    name: &str,
    parser_code: &str,
    parser_header: &str,
) -> Language {
    let src_dir = tempfile::Builder::new()
        .prefix("header-")
        .tempdir_in(scratch_dir())
        .unwrap()
        .keep();
    get_test_language_internal(name, parser_code, None, parser_header, false, Some(src_dir))
}

fn get_test_language_internal(
    name: &str,
    parser_code: &str,
    path: Option<&Path>,
    parser_header: &str,
    wasm: bool,
    src_dir: Option<PathBuf>,
) -> Language {
    let fresh_build = src_dir.is_some();
    let src_dir = src_dir.unwrap_or_else(|| scratch_dir().join("src").join(name));
    fs::create_dir_all(&src_dir).unwrap();

    let parser_path = src_dir.join("parser.c");
    write_if_changed(&parser_path, parser_code);

    let scanner_path = if let Some(path) = path {
        let scanner_path = path.join("scanner.c");
        if scanner_path.exists() {
            let scanner_code = fs::read_to_string(&scanner_path).unwrap();
            let scanner_copy_path = src_dir.join("scanner.c");
            write_if_changed(&scanner_copy_path, &scanner_code);
            Some(scanner_copy_path)
        } else {
            None
        }
    } else {
        None
    };

    let header_path = src_dir.join("tree_sitter");
    if WRITTEN_HEADER_DIRS
        .lock()
        .unwrap()
        .insert(header_path.clone())
    {
        fs::create_dir_all(&header_path).unwrap();
        for (file, content) in [
            ("alloc.h", ALLOC_HEADER),
            ("array.h", ARRAY_HEADER),
            ("parser.h", parser_header),
        ] {
            write_if_changed(&header_path.join(file), content);
        }
    }

    let mut paths_to_check = vec![parser_path, header_path.join("parser.h")];
    if let Some(scanner_path) = &scanner_path {
        paths_to_check.push(scanner_path.clone());
    }
    let output_path =
        fresh_build.then(|| src_dir.join(format!("{name}.{}", env::consts::DLL_EXTENSION)));
    let mut config = CompileConfig::new(&src_dir, Some(&paths_to_check), output_path);
    config.header_paths = vec![&HEADER_DIR];
    config.name = name.to_string();

    if wasm {
        #[cfg(feature = "wasm")]
        {
            let mut loader = Loader::with_parser_lib_path(SCRATCH_DIR.clone());
            loader.use_wasm(&ENGINE);
            if env::var("TREE_SITTER_GRAMMAR_DEBUG").is_ok() {
                loader.debug_build(true);
            }
            return loader.load_language_at_path_with_name(config).unwrap();
        }
        #[cfg(not(feature = "wasm"))]
        {
            unimplemented!("Wasm feature is not enabled")
        }
    }
    TEST_LOADER.load_language_at_path_with_name(config).unwrap()
}

// Native and Wasm tests of the same fixture share its source directory but not their build locks,
// so a file is replaced by renaming instead of rewritten in place, where a concurrent compiler could
// read it truncated.
fn write_if_changed(path: &Path, content: &str) {
    if fs::read_to_string(path).is_ok_and(|existing| existing == content) {
        return;
    }
    let dir = path.parent().unwrap();
    let mut file = tempfile::NamedTempFile::new_in(dir).unwrap();
    std::io::Write::write_all(&mut file, content.as_bytes())
        .with_context(|| format!("Failed to write {}", path.display()))
        .unwrap();
    file.persist(path).unwrap();
}

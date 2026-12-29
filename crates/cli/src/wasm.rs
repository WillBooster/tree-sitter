use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};
use tree_sitter::wasm_stdlib_symbols;
use tree_sitter_generate::{load_grammar_file, parse_grammar::GrammarJSON};
use tree_sitter_loader::Loader;
use wasmparser::Parser;

pub fn load_language_wasm_file(language_dir: &Path) -> Result<(String, Vec<u8>)> {
    let grammar_name = get_grammar_name(language_dir).context("Failed to get Wasm filename")?;
    let wasm_filename = format!("tree-sitter-{grammar_name}.wasm");
    let contents = fs::read(language_dir.join(&wasm_filename)).with_context(|| {
        format!("Failed to read {wasm_filename}. Run `tree-sitter build --wasm` first.")
    })?;
    Ok((grammar_name, contents))
}

pub fn get_grammar_name(language_dir: &Path) -> Result<String> {
    read_grammar_name(&language_dir.join("src/grammar.json"))
}

pub fn compile_language_to_wasm(
    loader: &Loader,
    language_dir: &Path,
    output_dir: &Path,
    output_file: Option<PathBuf>,
) -> Result<()> {
    let grammar_name = build_grammar_name(language_dir)?;
    let output_filename =
        output_file.unwrap_or_else(|| output_dir.join(format!("tree-sitter-{grammar_name}.wasm")));
    let src_path = language_dir.join("src");
    let scanner_path = loader.get_scanner_path(&src_path);
    loader.compile_parser_to_wasm(
        &grammar_name,
        &src_path,
        scanner_path
            .as_ref()
            .and_then(|p| Some(Path::new(p.file_name()?))),
        &output_filename,
    )?;

    let stdlib_symbols = wasm_stdlib_symbols().collect::<Vec<_>>();
    let dylink_symbols = [
        "__indirect_function_table",
        "__memory_base",
        "__stack_pointer",
        "__table_base",
        "memory",
    ];
    let builtin_symbols = [
        "__assert_fail",
        "__cxa_atexit",
        "abort",
        "emscripten_notify_memory_growth",
        "tree_sitter_debug_message",
        "proc_exit",
    ];

    let mut missing_symbols = Vec::new();
    let wasm_bytes = fs::read(&output_filename)?;
    let parser = Parser::new(0);
    for payload in parser.parse_all(&wasm_bytes) {
        let wasmparser::Payload::ImportSection(reader) = payload? else {
            continue;
        };
        for import in reader.into_imports() {
            let name = import?.name;
            if !builtin_symbols.contains(&name)
                && !stdlib_symbols.contains(&name)
                && !dylink_symbols.contains(&name)
            {
                missing_symbols.push(name);
            }
        }
    }

    if !missing_symbols.is_empty() {
        Err(anyhow!(
            concat!(
                "This external scanner uses a symbol that isn't available to Wasm parsers.\n",
                "\n",
                "Missing symbols:\n",
                "    {}\n",
                "\n",
                "Available symbols:\n",
                "    {}",
            ),
            missing_symbols.join("\n    "),
            stdlib_symbols.join("\n    ")
        ))?;
    }

    Ok(())
}

fn build_grammar_name(language_dir: &Path) -> Result<String> {
    get_grammar_name(language_dir).or_else(|_| read_grammar_name(&language_dir.join("grammar.js")))
}

fn read_grammar_name(path: &Path) -> Result<String> {
    let json = load_grammar_file(path, None)?;
    let grammar: GrammarJSON = serde_json::from_str(&json)
        .with_context(|| format!("Failed to parse grammar file {}", path.display()))?;
    Ok(grammar.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasm_build_uses_the_declared_name_without_generated_json() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("grammar.js"),
            "module.exports = grammar({name: 'words', rules: {word: () => /[a-z]+/}});",
        )
        .unwrap();
        assert_eq!(build_grammar_name(dir.path()).unwrap(), "words");
    }
}

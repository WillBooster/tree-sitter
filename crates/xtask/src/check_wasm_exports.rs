use std::{
    collections::HashSet,
    env,
    io::BufRead,
    process::{Command, Stdio},
};

use anyhow::{Result, anyhow};

use crate::{CheckWasmExports, WASM_EXPORTS, bail_on_err, watch_wasm};

const DEBUG_WASM: &str = "packages/web-tree-sitter/debug/web-tree-sitter.wasm";
const SHARED_LIBRARY: &str = "libtree-sitter.so";

const EXCLUDES: [&str; 18] = [
    // Unneeded because the JS side has its own way of implementing it
    "ts_node_child_by_field_name",
    // Precomputed and stored in the JS side
    "ts_language_field_id_for_name",
    "ts_node_type",
    "ts_node_grammar_type",
    "ts_node_eq",
    "ts_tree_cursor_current_field_name",
    // Not used in Wasm
    "ts_init",
    "ts_set_allocator",
    "ts_parser_print_dot_graphs",
    "ts_tree_print_dot_graph",
    "ts_parser_set_wasm_store",
    "ts_parser_take_wasm_store",
    "ts_parser_language",
    "ts_node_language",
    "ts_tree_language",
    "ts_parser_logger",
    "ts_parser_parse_string",
    "ts_parser_parse_string_encoding",
];

pub fn run(args: &CheckWasmExports) -> Result<()> {
    if args.watch {
        watch_wasm(
            [WASM_EXPORTS, DEBUG_WASM, SHARED_LIBRARY],
            check_wasm_exports,
        );
    }
    check_wasm_exports()
}

fn check_wasm_exports() -> Result<()> {
    let mut wasm_exports = std::fs::read_to_string(WASM_EXPORTS)?
        .lines()
        .map(|line| {
            let symbol: String = serde_json::from_str(line.trim_end_matches(','))?;
            Ok(unprefixed_symbol(&symbol)
                .replace("_wasm", "")
                .replace("byte", "index"))
        })
        .collect::<Result<HashSet<_>>>()?;

    // Run wasm-objdump to see symbols used internally in binding.c but not exposed in any way.
    let wasm_objdump = Command::new("wasm-objdump")
        .args(["--details", DEBUG_WASM, "--section", "Name"])
        .output()
        .expect("Failed to run wasm-objdump");
    bail_on_err(&wasm_objdump, "Failed to run wasm-objdump")?;

    wasm_exports.extend(
        wasm_objdump
            .stdout
            .lines()
            .map_while(Result::ok)
            .skip_while(|line| !line.contains("- func"))
            .filter_map(|line| {
                if line.contains("func")
                    && let Some(function) = line.split_whitespace().nth(2).map(String::from)
                {
                    let trimmed = function.trim_start_matches('<').trim_end_matches('>');
                    let trimmed = unprefixed_symbol(trimmed);
                    if trimmed.starts_with("ts") && !trimmed.contains("__") {
                        return Some(trimmed.to_string());
                    }
                }
                None
            }),
    );

    let nm_cmd = env::var("NM").unwrap_or_else(|_| "nm".to_owned());
    let nm_child = Command::new(nm_cmd)
        .arg("-W")
        .arg("-U")
        .arg(SHARED_LIBRARY)
        .stdout(Stdio::piped())
        .output()
        .expect("Failed to run nm");
    bail_on_err(&nm_child, "Failed to run nm")?;
    let export_reader = nm_child
        .stdout
        .lines()
        .map_while(Result::ok)
        .filter(|line| line.contains(" T "));

    let exports = export_reader
        .filter_map(|line| {
            line.split_whitespace()
                .nth(2)
                .map(|symbol| unprefixed_symbol(symbol).to_string())
        })
        .filter(|symbol| !EXCLUDES.contains(&symbol.as_str()))
        .collect::<HashSet<_>>();

    let mut missing = exports
        .iter()
        .filter(|&symbol| !wasm_exports.contains(symbol))
        .map(String::as_str)
        .collect::<Vec<_>>();
    missing.sort_unstable();

    if !missing.is_empty() {
        Err(anyhow!(format!(
            "Unmatched Wasm exports:\n{}",
            missing.join("\n")
        )))?;
    }

    Ok(())
}

fn unprefixed_symbol(symbol: &str) -> &str {
    symbol.strip_prefix("wb_").unwrap_or(symbol)
}

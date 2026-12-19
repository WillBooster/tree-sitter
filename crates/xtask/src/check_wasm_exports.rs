use std::{
    collections::HashSet,
    env,
    io::BufRead,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Result, anyhow};
use notify::{
    EventKind, RecursiveMode,
    event::{AccessKind, AccessMode},
};
use notify_debouncer_full::new_debouncer;
use wasmparser::{KnownCustom, Name, Parser, Payload};

use crate::{CheckWasmExports, bail_on_err, watch_wasm};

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
        watch_wasm!(check_wasm_exports);
    } else {
        check_wasm_exports()?;
    }

    Ok(())
}

fn check_wasm_exports() -> Result<()> {
    let mut wasm_exports = std::fs::read_to_string("lib/binding_web/lib/exports.txt")?
        .lines()
        .map(|s| s.replace("_wasm", "").replace("byte", "index"))
        // remove leading and trailing quotes, trailing comma
        .map(|s| unprefixed_symbol(&s[1..s.len() - 2]).to_string())
        .collect::<HashSet<_>>();

    add_wasm_function_names(&mut wasm_exports)?;

    let nm_cmd = env::var("NM").unwrap_or_else(|_| "nm".to_owned());
    let nm_child = Command::new(nm_cmd)
        .arg("-W")
        .arg("-U")
        .arg("libtree-sitter.so")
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
            line.split_whitespace().nth(2).map(|symbol| {
                symbol
                    .strip_prefix("_wb_")
                    .unwrap_or_else(|| unprefixed_symbol(symbol))
                    .to_string()
            })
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

fn add_wasm_function_names(wasm_exports: &mut HashSet<String>) -> Result<()> {
    let wasm = std::fs::read("lib/binding_web/debug/web-tree-sitter.wasm")?;
    for payload in Parser::new(0).parse_all(&wasm) {
        let Payload::CustomSection(section) = payload? else {
            continue;
        };
        let KnownCustom::Name(names) = section.as_known() else {
            continue;
        };
        for subsection in names {
            let Name::Function(functions) = subsection? else {
                continue;
            };
            for function in functions {
                let name = unprefixed_symbol(function?.name);
                if name.starts_with("ts") && !name.contains("__") {
                    wasm_exports.insert(name.to_string());
                }
            }
        }
    }
    Ok(())
}

fn unprefixed_symbol(symbol: &str) -> &str {
    symbol.strip_prefix("wb_").unwrap_or(symbol)
}

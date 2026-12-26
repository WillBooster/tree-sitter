use std::{collections::BTreeSet, ffi::OsStr, fs, path::Path, process::Command};

use crate::{GenerateFixtures, bail_on_err};
use anyhow::{Context, Result, ensure};

#[path = "../../../lib/binding_rust/bindgen_config.rs"]
mod bindgen_config;

const HEADER_PATH: &str = "lib/include/tree_sitter/api.h";

pub fn run_fixtures(args: &GenerateFixtures) -> Result<()> {
    let output = std::process::Command::new("cargo")
        .args(["build", "--release"])
        .spawn()?
        .wait_with_output()?;
    bail_on_err(&output, "Failed to run cargo build")?;

    let tree_sitter_binary = std::env::current_dir()?
        .join("target")
        .join("release")
        .join("tree-sitter");

    let grammars_dir = std::env::current_dir()?
        .join("test")
        .join("fixtures")
        .join("grammars");

    for grammar_file in find_grammar_files(grammars_dir.to_str().unwrap()).flatten() {
        let grammar_dir = grammar_file.parent().unwrap();
        let grammar_name = grammar_dir.file_name().and_then(OsStr::to_str).unwrap();

        if matches!(grammar_name, "c" | "cpp") {
            adapt_c_preprocessor_comments(&grammar_dir.join("src/grammar.json"))?;
        }
        if grammar_name == "bash" {
            adapt_bash_operators(&grammar_dir.join("src/grammar.json"))?;
        }
        if matches!(grammar_name, "javascript" | "typescript" | "tsx") {
            adapt_class_method_semicolon(&grammar_dir.join("src/grammar.json"))?;
        }
        if matches!(grammar_name, "typescript" | "tsx") {
            adapt_typescript_class_conflict(&grammar_dir.join("src/grammar.json"))?;
        }

        println!(
            "Regenerating {grammar_name} parser{}",
            if args.wasm { " to Wasm" } else { "" }
        );

        let output = Command::new(&tree_sitter_binary)
            .arg("generate")
            .arg("src/grammar.json")
            .current_dir(grammar_dir)
            .spawn()?
            .wait_with_output()?;
        bail_on_err(
            &output,
            &format!("Failed to regenerate {grammar_name} parser"),
        )?;

        if args.wasm {
            build_wasm_grammar(
                &tree_sitter_binary,
                grammar_dir,
                &format!("target/release/tree-sitter-{grammar_name}.wasm"),
                grammar_name,
            )?;
        }
    }

    if args.wasm {
        build_error_types_wasm(&tree_sitter_binary)?;
    }

    Ok(())
}

fn build_error_types_wasm(tree_sitter_binary: &Path) -> Result<()> {
    let grammar_dir = std::env::current_dir()?.join("target/tmp-error-types-grammar");
    let _ = fs::remove_dir_all(&grammar_dir);
    fs::create_dir_all(&grammar_dir)?;
    fs::write(
        grammar_dir.join("grammar.js"),
        concat!(
            "module.exports = grammar({\n",
            "  name: 'error_types',\n",
            "  rules: {\n",
            "    document: $ => seq(repeat(choice('ok', 'ERROR', $.ERROR)), 'end'),\n",
            "    ERROR: () => 'NAMED_ERROR',\n",
            "  },\n",
            "});\n",
        ),
    )?;
    let result = (|| -> Result<()> {
        let output = Command::new(tree_sitter_binary)
            .arg("generate")
            .current_dir(&grammar_dir)
            .spawn()?
            .wait_with_output()?;
        bail_on_err(&output, "Failed to generate error_types parser")?;
        build_wasm_grammar(
            tree_sitter_binary,
            &grammar_dir,
            "target/release/tree-sitter-error-types.wasm",
            "error_types",
        )
    })();
    let _ = fs::remove_dir_all(&grammar_dir);
    result
}

fn build_wasm_grammar(
    tree_sitter_binary: &Path,
    grammar_dir: &Path,
    output_path: &str,
    grammar_name: &str,
) -> Result<()> {
    let output = Command::new(tree_sitter_binary)
        .args([
            "build",
            "--wasm",
            "-o",
            output_path,
            grammar_dir.to_str().unwrap(),
        ])
        .spawn()?
        .wait_with_output()?;
    bail_on_err(
        &output,
        &format!("Failed to build {grammar_name} parser to wasm"),
    )
}

/// Leaves a `;` after a method to the class body, which repeats it on its own.
fn adapt_class_method_semicolon(path: &Path) -> Result<()> {
    let mut grammar: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let elements = grammar["rules"]["class_body"]["members"][1]["content"]["members"]
        .as_array_mut()
        .context("Missing class body elements")?;
    let method = elements
        .first_mut()
        .and_then(|element| element["members"].as_array_mut())
        .context("Missing class method")?;
    let blank = serde_json::json!({"type": "BLANK"});
    let semicolon = serde_json::json!({"type": "STRING", "value": ";"});
    let any_semicolon = serde_json::json!({"type": "SYMBOL", "name": "_semicolon"});
    let automatic_semicolon = serde_json::json!({"type": "SYMBOL", "name": "_automatic_semicolon"});
    let optional = |rule| serde_json::json!({"type": "CHOICE", "members": [rule, blank]});
    if method.last() == Some(&optional(&semicolon)) {
        method.pop();
    } else if method.last() == Some(&optional(&any_semicolon)) {
        *method.last_mut().unwrap() = optional(&automatic_semicolon);
    }
    fs::write(path, serde_json::to_vec_pretty(&grammar)?)?;
    Ok(())
}

fn adapt_typescript_class_conflict(path: &Path) -> Result<()> {
    let mut grammar: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let conflicts = grammar["conflicts"]
        .as_array_mut()
        .context("Missing TypeScript conflicts")?;
    let conflict = serde_json::json!(["class", "_parameter_name"]);
    if !conflicts.contains(&conflict) {
        conflicts.push(conflict);
    }
    fs::write(path, serde_json::to_vec_pretty(&grammar)?)?;
    Ok(())
}

fn adapt_bash_operators(path: &Path) -> Result<()> {
    let mut grammar: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let rules = grammar["rules"]
        .as_object_mut()
        .context("Missing Bash rules")?;
    for (name, rule) in rules {
        mark_bash_raw_tokens(rule, matches!(name.as_str(), "number" | "brace_expression"));
    }
    let externals = grammar["externals"]
        .as_array_mut()
        .context("Missing Bash external tokens")?;
    for rule in externals {
        mark_bash_raw_tokens(rule, false);
    }
    fs::write(path, serde_json::to_vec_pretty(&grammar)?)?;
    Ok(())
}

fn mark_bash_raw_tokens(rule: &mut serde_json::Value, numeric_context: bool) {
    let kind = rule["type"].as_str();
    if kind == Some("NONKEYWORD_TOKEN") {
        return;
    }
    if (matches!(kind, Some("STRING" | "TOKEN" | "IMMEDIATE_TOKEN")) && is_bash_operator(rule))
        || (numeric_context && matches!(kind, Some("PATTERN" | "TOKEN" | "IMMEDIATE_TOKEN")))
    {
        *rule = serde_json::json!({"type": "NONKEYWORD_TOKEN", "content": rule.take()});
        return;
    }
    if matches!(kind, Some("TOKEN" | "IMMEDIATE_TOKEN")) {
        return;
    }
    if let Some(members) = rule
        .get_mut("members")
        .and_then(serde_json::Value::as_array_mut)
    {
        for member in members {
            mark_bash_raw_tokens(member, numeric_context);
        }
    }
    if let Some(content) = rule.get_mut("content") {
        mark_bash_raw_tokens(content, numeric_context);
    }
}

fn is_bash_operator(rule: &serde_json::Value) -> bool {
    match rule["type"].as_str() {
        Some("TOKEN" | "IMMEDIATE_TOKEN" | "PREC" | "PREC_LEFT" | "PREC_RIGHT") => {
            is_bash_operator(&rule["content"])
        }
        Some("STRING") => rule["value"].as_str().is_some_and(|value| {
            value
                .chars()
                .next()
                .is_some_and(|c| !c.is_ascii_alphabetic() && c != '_')
        }),
        _ => false,
    }
}

fn adapt_c_preprocessor_comments(path: &Path) -> Result<()> {
    let mut grammar: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let comments = serde_json::json!({
        "type": "REPEAT", "content": {"type": "SYMBOL", "name": "comment"}
    });
    for name in [
        "preproc_include",
        "preproc_def",
        "preproc_function_def",
        "preproc_call",
    ] {
        let members = grammar["rules"][name]["members"]
            .as_array_mut()
            .with_context(|| format!("Missing {name} sequence in {}", path.display()))?;
        ensure!(
            members
                .last()
                .is_some_and(|member| member["type"] == "IMMEDIATE_TOKEN"),
            "Expected an immediate newline in {name} of {}",
            path.display()
        );
        if members.len() < 2 || members[members.len() - 2] != comments {
            members.insert(members.len() - 1, comments.clone());
        }
    }
    fs::write(path, serde_json::to_vec_pretty(&grammar)?)?;
    Ok(())
}

pub fn run_bindings() -> Result<()> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .output()
        .context("Failed to execute cargo metadata")?;
    bail_on_err(&output, "Failed to run cargo metadata")?;

    let metadata = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .context("Failed to parse cargo metadata output")?;

    let Some(rust_version) = metadata
        .get("packages")
        .and_then(|packages| packages.as_array())
        .and_then(|packages| {
            packages.iter().find_map(|package| {
                if package["name"] == "willbooster-tree-sitter" {
                    package.get("rust_version").and_then(|v| v.as_str())
                } else {
                    None
                }
            })
        })
    else {
        panic!("Failed to find the willbooster-tree-sitter package in cargo metadata");
    };

    let bindings = bindgen_config::generate(HEADER_PATH, rust_version);
    fs::write("lib/binding_rust/bindings.rs", bindings).context("Failed to write bindings")
}

// code-gauge-allow functionCognitiveComplexity -- collects exported imports across generated parsers and fixture libraries
pub fn run_wasm_exports() -> Result<()> {
    let mut imports = BTreeSet::new();

    let mut callback = |path: &str| -> Result<()> {
        let output = Command::new("wasm-objdump")
            .args(["--details", path, "--section", "Import"])
            .output()?;
        bail_on_err(&output, "Failed to run wasm-objdump")?;

        let output = String::from_utf8_lossy(&output.stdout);

        for line in output.lines() {
            if let Some(imp) = line.split("<env.").nth(1).and_then(|s| s.split('>').next()) {
                imports.insert(imp.to_string());
            }
        }

        Ok(())
    };

    for entry in fs::read_dir(Path::new("target"))? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.is_dir() {
            for entry in fs::read_dir(&path)? {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                if path.is_file()
                    && path.extension() == Some(OsStr::new("wasm"))
                    && path
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .starts_with("tree-sitter-")
                {
                    callback(path.to_str().unwrap())?;
                }
            }
        }
    }

    for imp in imports {
        println!("{imp}");
    }

    Ok(())
}

fn find_grammar_files(
    dir: &str,
) -> impl Iterator<Item = Result<std::path::PathBuf, std::io::Error>> {
    fs::read_dir(dir)
        .expect("Failed to read directory")
        .filter_map(Result::ok)
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() && !path.to_string_lossy().contains("node_modules") {
                Box::new(
                    find_grammar_files(path.to_str().unwrap())
                        .collect::<Vec<_>>()
                        .into_iter(),
                ) as Box<dyn Iterator<Item = _>>
            } else if path.is_file() && path.file_name() == Some(OsStr::new("grammar.js")) {
                Box::new(std::iter::once(Ok(path))) as _
            } else {
                Box::new(std::iter::empty()) as _
            }
        })
}

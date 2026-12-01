use std::str::FromStr;

use bindgen::{
    RustTarget,
    callbacks::{ItemInfo, ItemKind, ParseCallbacks},
};

pub(crate) fn generate(header: &str, rust_version: &str) -> String {
    let no_copy = ["TSInput", "TSLanguage", "TSLogger", "TSParser", "TSTree"];

    bindgen::Builder::default()
        .header(header)
        .layout_tests(false)
        .allowlist_type("^TS.*")
        .allowlist_function("^ts_.*")
        .allowlist_var("^TREE_SITTER.*")
        .no_copy(no_copy.join("|"))
        .prepend_enum_name(false)
        .use_core()
        .clang_arg("-D TREE_SITTER_FEATURE_WASM")
        .rust_target(RustTarget::from_str(rust_version).unwrap())
        .parse_callbacks(Box::new(RuntimeSymbolNames))
        .generate()
        .expect("Failed to generate bindings")
        .to_string()
        // Bindgen marks link-name overrides as already mangled. Use the C names so
        // LLVM adds the target's symbol decoration when compiling these bindings.
        .replace(r#"#[link_name = "\u{1}wb_ts_"#, r#"#[link_name = "wb_ts_"#)
}

#[derive(Debug)]
struct RuntimeSymbolNames;

impl ParseCallbacks for RuntimeSymbolNames {
    fn generated_name_override(&self, item: ItemInfo<'_>) -> Option<String> {
        item.name.strip_prefix("wb_").map(str::to_owned)
    }

    fn generated_link_name_override(&self, item: ItemInfo<'_>) -> Option<String> {
        (matches!(item.kind, ItemKind::Function) && item.name.starts_with("ts_"))
            .then(|| format!("wb_{}", item.name))
    }

    fn process_comment(&self, comment: &str) -> Option<String> {
        Some(comment.replace("[`wb_ts_", "[`ts_"))
    }
}

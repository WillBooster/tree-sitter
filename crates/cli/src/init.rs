// code-gauge-allow-file fileNcss -- CLI grammar scaffolding templates and config writers stay in one module
pub mod rust_version;
mod zig;

use std::{
    fs,
    path::{Path, PathBuf},
    str::FromStr as _,
};

use anyhow::{Context, Result, anyhow};
use crc32fast::hash as crc32;
use heck::{ToKebabCase, ToShoutySnakeCase, ToSnakeCase, ToUpperCamelCase};
use indoc::{formatdoc, indoc};
use log::{info, warn};
use rand::RngExt;
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tree_sitter_generate::write_file;
use tree_sitter_loader::{Author, Bindings, Grammar, Links, Metadata, PathsJSON, TreeSitterJSON};

const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");
const CLI_VERSION_PLACEHOLDER: &str = "CLI_VERSION";

const PARSER_NAME_PLACEHOLDER: &str = "PARSER_NAME";
const CAMEL_PARSER_NAME_PLACEHOLDER: &str = "CAMEL_PARSER_NAME";
const TITLE_PARSER_NAME_PLACEHOLDER: &str = "TITLE_PARSER_NAME";
const UPPER_PARSER_NAME_PLACEHOLDER: &str = "UPPER_PARSER_NAME";
const LOWER_PARSER_NAME_PLACEHOLDER: &str = "LOWER_PARSER_NAME";
const KEBAB_PARSER_NAME_PLACEHOLDER: &str = "KEBAB_PARSER_NAME";
const PARSER_CLASS_NAME_PLACEHOLDER: &str = "PARSER_CLASS_NAME";

const PARSER_DESCRIPTION_PLACEHOLDER: &str = "PARSER_DESCRIPTION";
const PARSER_LICENSE_PLACEHOLDER: &str = "PARSER_LICENSE";
const PARSER_NS_PLACEHOLDER: &str = "PARSER_NS";
const PARSER_NS_CLEANED_PLACEHOLDER: &str = "PARSER_NS_CLEANED";
const PARSER_URL_PLACEHOLDER: &str = "PARSER_URL";
const PARSER_URL_STRIPPED_PLACEHOLDER: &str = "PARSER_URL_STRIPPED";
const PARSER_VERSION_PLACEHOLDER: &str = "PARSER_VERSION";
const PARSER_FINGERPRINT_PLACEHOLDER: &str = "PARSER_FINGERPRINT";

const AUTHOR_NAME_PLACEHOLDER: &str = "PARSER_AUTHOR_NAME";
const AUTHOR_EMAIL_PLACEHOLDER: &str = "PARSER_AUTHOR_EMAIL";
const AUTHOR_URL_PLACEHOLDER: &str = "PARSER_AUTHOR_URL";

const AUTHOR_BLOCK_JS: &str = "\n  \"author\": {";
const AUTHOR_NAME_PLACEHOLDER_JS: &str = "\n    \"name\": \"PARSER_AUTHOR_NAME\",";
const AUTHOR_EMAIL_PLACEHOLDER_JS: &str = ",\n    \"email\": \"PARSER_AUTHOR_EMAIL\"";
const AUTHOR_URL_PLACEHOLDER_JS: &str = ",\n    \"url\": \"PARSER_AUTHOR_URL\"";

const AUTHOR_BLOCK_PY: &str = "\nauthors = [{";
const AUTHOR_NAME_PLACEHOLDER_PY: &str = "name = \"PARSER_AUTHOR_NAME\"";
const AUTHOR_EMAIL_PLACEHOLDER_PY: &str = ", email = \"PARSER_AUTHOR_EMAIL\"";

const AUTHOR_BLOCK_RS: &str = "\nauthors = [";
const AUTHOR_NAME_PLACEHOLDER_RS: &str = "PARSER_AUTHOR_NAME";
const AUTHOR_EMAIL_PLACEHOLDER_RS: &str = " PARSER_AUTHOR_EMAIL";

const AUTHOR_BLOCK_JAVA: &str = "\n    <developer>";
const AUTHOR_NAME_PLACEHOLDER_JAVA: &str = "\n      <name>PARSER_AUTHOR_NAME</name>";
const AUTHOR_EMAIL_PLACEHOLDER_JAVA: &str = "\n      <email>PARSER_AUTHOR_EMAIL</email>";
const AUTHOR_URL_PLACEHOLDER_JAVA: &str = "\n      <url>PARSER_AUTHOR_URL</url>";

const AUTHOR_BLOCK_GRAMMAR: &str = "\n * @author ";
const AUTHOR_NAME_PLACEHOLDER_GRAMMAR: &str = "PARSER_AUTHOR_NAME";
const AUTHOR_EMAIL_PLACEHOLDER_GRAMMAR: &str = " PARSER_AUTHOR_EMAIL";

const FUNDING_URL_PLACEHOLDER: &str = "FUNDING_URL";

const GRAMMAR_JS_TEMPLATE: &str = include_str!("./templates/grammar.js");
const PACKAGE_JSON_TEMPLATE: &str = include_str!("./templates/package.json");
const NODE_PACKAGE_FIELDS: &[&str] = &["main", "types"];
const NODE_PACKAGE_ENTRIES: &[(&str, &[&str])] = &[
    ("dependencies", &["node-addon-api", "node-gyp-build"]),
    ("devDependencies", &["prebuildify", "tree-sitter"]),
    ("peerDependencies", &["tree-sitter"]),
    ("peerDependenciesMeta", &["tree-sitter"]),
    ("scripts", &["install", "test"]),
];
const NODE_PACKAGE_FILES: &[&str] = &["binding.gyp", "prebuilds/**", "bindings/node/*"];
const GITIGNORE_TEMPLATE: &str = include_str!("./templates/gitignore");
const GITATTRIBUTES_TEMPLATE: &str = include_str!("./templates/gitattributes");
const EDITORCONFIG_TEMPLATE: &str = include_str!("./templates/.editorconfig");

const RUST_BINDING_VERSION_PLACEHOLDER: &str = "RUST_BINDING_VERSION";

const LIB_RS_TEMPLATE: &str = include_str!("./templates/lib.rs");
const BUILD_RS_TEMPLATE: &str = include_str!("./templates/build.rs");
const CARGO_TOML_TEMPLATE: &str = include_str!("./templates/_cargo.toml");

const INDEX_JS_TEMPLATE: &str = include_str!("./templates/index.js");
const INDEX_D_TS_TEMPLATE: &str = include_str!("./templates/index.d.ts");
const JS_BINDING_CC_TEMPLATE: &str = include_str!("./templates/js-binding.cc");
const BINDING_GYP_TEMPLATE: &str = include_str!("./templates/binding.gyp");
const BINDING_TEST_JS_TEMPLATE: &str = include_str!("./templates/binding_test.js");

const MAKEFILE_TEMPLATE: &str = include_str!("./templates/makefile");
const CMAKELISTS_TXT_TEMPLATE: &str = include_str!("./templates/cmakelists.cmake");
const CMAKE_PARSER_GENERATION_TEMPLATE: &str =
    include_str!("./templates/cmake-parser-generation.cmake");
const CMAKE_PARSER_GENERATION_INCLUDE: &str =
    r#"include("${CMAKE_CURRENT_SOURCE_DIR}/bindings/c/parser-generation.cmake")"#;
const PARSER_NAME_H_TEMPLATE: &str = include_str!("./templates/PARSER_NAME.h");
const PARSER_NAME_PC_IN_TEMPLATE: &str = include_str!("./templates/PARSER_NAME.pc.in");

const GO_MOD_TEMPLATE: &str = include_str!("./templates/go.mod");
const BINDING_GO_TEMPLATE: &str = include_str!("./templates/binding.go");
const BINDING_TEST_GO_TEMPLATE: &str = include_str!("./templates/binding_test.go");

const SETUP_PY_TEMPLATE: &str = include_str!("./templates/setup.py");
const INIT_PY_TEMPLATE: &str = include_str!("./templates/__init__.py");
const INIT_PYI_TEMPLATE: &str = include_str!("./templates/__init__.pyi");
const PYPROJECT_TOML_TEMPLATE: &str = include_str!("./templates/pyproject.toml");
const PY_BINDING_C_TEMPLATE: &str = include_str!("./templates/py-binding.c");
const TEST_BINDING_PY_TEMPLATE: &str = include_str!("./templates/test_binding.py");

const PACKAGE_SWIFT_TEMPLATE: &str = include_str!("./templates/package.swift");
const TESTS_SWIFT_TEMPLATE: &str = include_str!("./templates/tests.swift");

const POM_XML_TEMPLATE: &str = include_str!("./templates/pom.xml");
const BINDING_JAVA_TEMPLATE: &str = include_str!("./templates/binding.java");
const TEST_JAVA_TEMPLATE: &str = include_str!("./templates/test.java");

const BUILD_ZIG_TEMPLATE: &str = include_str!("./templates/build.zig");
const BUILD_ZIG_ZON_TEMPLATE: &str = include_str!("./templates/build.zig.zon");
const ROOT_ZIG_TEMPLATE: &str = include_str!("./templates/root.zig");

pub const TREE_SITTER_JSON_SCHEMA: &str =
    "https://tree-sitter.github.io/tree-sitter/assets/schemas/config.schema.json";

#[derive(Serialize, Deserialize, Clone)]
pub struct JsonConfigOpts {
    pub name: String,
    pub camelcase: String,
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding: Option<String>,
    pub scope: String,
    pub file_types: Vec<String>,
    pub version: Version,
    pub license: String,
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub namespace: Option<String>,
    pub bindings: Bindings,
}

impl JsonConfigOpts {
    #[must_use]
    pub fn to_tree_sitter_json(self) -> TreeSitterJSON {
        let class_name = format!("TreeSitter{}", self.name.to_upper_camel_case());
        let repository = self
            .repository
            .unwrap_or_else(|| format!("https://github.com/tree-sitter/tree-sitter-{}", self.name));
        TreeSitterJSON {
            schema: Some(TREE_SITTER_JSON_SCHEMA.to_string()),
            grammars: vec![Grammar {
                name: self.name,
                camelcase: Some(self.camelcase),
                title: Some(self.title),
                scope: self.scope,
                path: None,
                external_files: PathsJSON::Empty,
                file_types: Some(self.file_types),
                first_line_regex: None,
                content_regex: None,
                class_name: Some(class_name),
            }],
            metadata: Metadata {
                version: self.version,
                license: Some(self.license),
                description: Some(self.description),
                authors: Some(vec![Author {
                    name: self.author,
                    email: self.email,
                    url: self.url,
                }]),
                links: Some(Links {
                    repository,
                    funding: self.funding,
                }),
                namespace: self.namespace,
            },
            bindings: self.bindings,
        }
    }
}

impl Default for JsonConfigOpts {
    fn default() -> Self {
        Self {
            name: String::new(),
            camelcase: String::new(),
            title: String::new(),
            description: String::new(),
            repository: None,
            funding: None,
            scope: String::new(),
            file_types: vec![],
            version: Version::from_str("0.1.0").unwrap(),
            license: String::new(),
            author: String::new(),
            email: None,
            url: None,
            namespace: None,
            bindings: Bindings::default(),
        }
    }
}

struct GenerateOpts<'a> {
    author_name: Option<&'a str>,
    author_email: Option<&'a str>,
    author_url: Option<&'a str>,
    license: Option<&'a str>,
    description: Option<&'a str>,
    repository: Option<&'a str>,
    funding: Option<&'a str>,
    version: &'a Version,
    camel_parser_name: &'a str,
    title_parser_name: &'a str,
    class_name: &'a str,
    namespace: Option<&'a str>,
}

struct InitContext<'a> {
    repo_path: &'a Path,
    language_name: &'a str,
    dashed_language_name: String,
    allow_update: bool,
    has_multiple_language_configs: bool,
}

pub fn generate_grammar_files(
    repo_path: &Path,
    language_name: &str,
    allow_update: bool,
    opts: Option<&JsonConfigOpts>,
) -> Result<()> {
    let dashed_language_name = language_name.to_kebab_case();
    let tree_sitter_config = ensure_tree_sitter_json(repo_path, opts)?;

    let mut tree_sitter_config = serde_json::from_str::<TreeSitterJSON>(
        &fs::read_to_string(tree_sitter_config.as_path())
            .with_context(|| "Failed to read tree-sitter.json")?,
    )?;

    let camel_name = tree_sitter_config.grammars[0]
        .camelcase
        .take()
        .unwrap_or_else(|| language_name.to_upper_camel_case());
    let title_name = tree_sitter_config.grammars[0]
        .title
        .take()
        .unwrap_or_else(|| language_name.to_upper_camel_case());
    let class_name = tree_sitter_config.grammars[0]
        .class_name
        .take()
        .unwrap_or_else(|| format!("TreeSitter{}", language_name.to_upper_camel_case()));

    let first_author = tree_sitter_config
        .metadata
        .authors
        .as_deref()
        .and_then(|a| a.first());
    let links = tree_sitter_config.metadata.links.as_ref();

    let generate_opts = GenerateOpts {
        author_name: first_author.map(|a| a.name.as_str()),
        author_email: first_author.and_then(|a| a.email.as_deref()),
        author_url: first_author.and_then(|a| a.url.as_deref()),
        license: tree_sitter_config.metadata.license.as_deref(),
        description: tree_sitter_config.metadata.description.as_deref(),
        repository: links.map(|l| l.repository.as_str()),
        funding: links.and_then(|l| l.funding.as_deref()),
        version: &tree_sitter_config.metadata.version,
        camel_parser_name: &camel_name,
        title_parser_name: &title_name,
        class_name: &class_name,
        namespace: tree_sitter_config.metadata.namespace.as_deref(),
    };

    let ctx = InitContext {
        repo_path,
        language_name,
        dashed_language_name,
        allow_update,
        has_multiple_language_configs: tree_sitter_config.has_multiple_language_configs(),
    };

    generate_common_files(&ctx, &generate_opts, tree_sitter_config.bindings.node)?;
    generate_enabled_bindings(
        &ctx,
        &generate_opts,
        &tree_sitter_config.bindings,
        &repo_path.join("bindings"),
    )
}

fn ensure_tree_sitter_json(
    repo_path: &Path,
    opts: Option<&JsonConfigOpts>,
) -> Result<PathState<PathBuf>> {
    let write_opts = |path: &Path, opts: &JsonConfigOpts| -> Result<()> {
        let tree_sitter_json = opts.clone().to_tree_sitter_json();
        write_file(path, serde_json::to_string_pretty(&tree_sitter_json)?)?;
        Ok(())
    };
    missing_path_else(
        repo_path.join("tree-sitter.json"),
        true,
        |path| write_opts(path, opts.expect("opts required for new tree-sitter.json")),
        |path| opts.map_or(Ok(()), |opts| write_opts(path, opts)),
    )
}

fn generate_enabled_bindings(
    ctx: &InitContext,
    generate_opts: &GenerateOpts,
    bindings: &Bindings,
    bindings_dir: &Path,
) -> Result<()> {
    if bindings.rust {
        generate_rust_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.node {
        generate_node_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.c {
        generate_c_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.go {
        generate_go_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.python {
        generate_python_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.swift {
        generate_swift_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.zig {
        generate_zig_bindings(ctx, generate_opts, bindings_dir)?;
    }
    if bindings.java {
        generate_java_bindings(ctx, generate_opts, bindings_dir)?;
    }
    Ok(())
}

fn generate_common_files(
    ctx: &InitContext,
    opts: &GenerateOpts,
    node_bindings: bool,
) -> Result<()> {
    let package_path = ctx.repo_path.join("package.json");
    if node_bindings && !ctx.allow_update && package_path.exists() {
        let contents = fs::read_to_string(&package_path)?;
        let package: Value =
            serde_json::from_str(contents.strip_prefix('\u{feff}').unwrap_or(&contents))
                .with_context(|| format!("Failed to parse {}", package_path.display()))?;
        if package.get("main").is_none()
            || package["dependencies"].get("node-addon-api").is_none()
            || package["dependencies"].get("node-gyp-build").is_none()
        {
            warn!(
                "Node bindings are enabled, but package.json is missing Node binding setup. Run `tree-sitter init --update` to add missing entries."
            );
        }
    }
    missing_path_else(
        package_path,
        ctx.allow_update,
        |path| {
            let template = if node_bindings {
                PACKAGE_JSON_TEMPLATE.to_string()
            } else {
                let mut package: Value = serde_json::from_str(PACKAGE_JSON_TEMPLATE)?;
                let fields = package.as_object_mut().unwrap();
                for &key in NODE_PACKAGE_FIELDS {
                    fields.remove(key);
                }
                for &(field, keys) in NODE_PACKAGE_ENTRIES {
                    let entries = fields[field].as_object_mut().unwrap();
                    for &key in keys {
                        entries.remove(key);
                    }
                    if entries.is_empty() {
                        fields.remove(field);
                    }
                }
                fields["files"].as_array_mut().unwrap().retain(|file| {
                    !file
                        .as_str()
                        .is_some_and(|file| NODE_PACKAGE_FILES.contains(&file))
                });
                serde_json::to_string_pretty(&package)?
            };
            generate_file(path, &template, ctx.dashed_language_name.as_str(), opts)
        },
        |path| update_package_json(path, node_bindings),
    )?;

    if !ctx.has_multiple_language_configs {
        missing_path_else(
            ctx.repo_path.join("grammar.js"),
            ctx.allow_update,
            |path| generate_file(path, GRAMMAR_JS_TEMPLATE, ctx.language_name, opts),
            update_grammar_js,
        )?;
    }

    missing_path_else(
        ctx.repo_path.join(".gitignore"),
        ctx.allow_update,
        |path| generate_file(path, GITIGNORE_TEMPLATE, ctx.language_name, opts),
        update_gitignore,
    )?;

    missing_path_else(
        ctx.repo_path.join(".gitattributes"),
        ctx.allow_update,
        |path| generate_file(path, GITATTRIBUTES_TEMPLATE, ctx.language_name, opts),
        update_gitattributes,
    )?;

    missing_path(ctx.repo_path.join(".editorconfig"), |path| {
        generate_file(path, EDITORCONFIG_TEMPLATE, ctx.language_name, opts)
    })?;

    Ok(())
}

fn generate_rust_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path(bindings_dir.join("rust"), create_dir)?.apply(|path| {
        missing_path(path.join("lib.rs"), |path| {
            generate_file(path, LIB_RS_TEMPLATE, ctx.language_name, opts)
        })?;

        missing_path_else(
            path.join("build.rs"),
            ctx.allow_update,
            |path| generate_file(path, BUILD_RS_TEMPLATE, ctx.language_name, opts),
            update_rust_build_rs,
        )?;

        missing_path_else(
            ctx.repo_path.join("Cargo.toml"),
            ctx.allow_update,
            |path| {
                generate_file(
                    path,
                    CARGO_TOML_TEMPLATE,
                    ctx.dashed_language_name.as_str(),
                    opts,
                )
            },
            |path| {
                let contents = fs::read_to_string(path)?;
                if contents.contains("\"LICENSE\"") {
                    info!("Adding LICENSE entry to bindings/rust/Cargo.toml");
                    write_file(path, contents.replace("\"LICENSE\"", "\"/LICENSE\""))?;
                }
                Ok(())
            },
        )?;

        Ok(())
    })?;
    Ok(())
}

fn generate_node_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path(bindings_dir.join("node"), create_dir)?.apply(|path| {
        missing_path_else(
            path.join("index.js"),
            ctx.allow_update,
            |path| generate_file(path, INDEX_JS_TEMPLATE, ctx.language_name, opts),
            |path| {
                regenerate_if_missing(
                    path,
                    "Bun.isStandaloneExecutable",
                    INDEX_JS_TEMPLATE,
                    ctx.language_name,
                    opts,
                )
            },
        )?;

        missing_path_else(
            path.join("index.d.ts"),
            ctx.allow_update,
            |path| generate_file(path, INDEX_D_TS_TEMPLATE, ctx.language_name, opts),
            |path| {
                regenerate_if_missing(
                    path,
                    "export default binding",
                    INDEX_D_TS_TEMPLATE,
                    ctx.language_name,
                    opts,
                )
            },
        )?;

        missing_path_else(
            path.join("binding_test.js"),
            ctx.allow_update,
            |path| generate_file(path, BINDING_TEST_JS_TEMPLATE, ctx.language_name, opts),
            |path| {
                regenerate_if_missing(
                    path,
                    "import",
                    BINDING_TEST_JS_TEMPLATE,
                    ctx.language_name,
                    opts,
                )
            },
        )?;

        missing_path(path.join("binding.cc"), |path| {
            generate_file(path, JS_BINDING_CC_TEMPLATE, ctx.language_name, opts)
        })?;

        missing_path_else(
            ctx.repo_path.join("binding.gyp"),
            ctx.allow_update,
            |path| generate_file(path, BINDING_GYP_TEMPLATE, ctx.language_name, opts),
            |path| {
                let contents = fs::read_to_string(path)?;
                if contents.contains("fs.exists(") {
                    info!("Replacing `fs.exists` calls in binding.gyp");
                    write_file(path, contents.replace("fs.exists(", "fs.existsSync("))?;
                }
                Ok(())
            },
        )?;

        Ok(())
    })?;
    Ok(())
}

fn generate_c_bindings(ctx: &InitContext, opts: &GenerateOpts, bindings_dir: &Path) -> Result<()> {
    let kebab_case_name = ctx.language_name.to_kebab_case();
    missing_path(bindings_dir.join("c"), create_dir)?.apply(|path| {
        let header_name = format!("tree-sitter-{kebab_case_name}.h");
        let old_file = &path.join(&header_name);
        if ctx.allow_update && fs::exists(old_file).unwrap_or(false) {
            info!("Removing bindings/c/{header_name}");
            fs::remove_file(old_file)?;
        }
        missing_path(path.join("tree_sitter"), create_dir)?.apply(|include_path| {
            missing_path(include_path.join(&header_name), |path| {
                generate_file(path, PARSER_NAME_H_TEMPLATE, ctx.language_name, opts)
            })?;
            Ok(())
        })?;

        missing_path(
            path.join(format!("tree-sitter-{kebab_case_name}.pc.in")),
            |path| generate_file(path, PARSER_NAME_PC_IN_TEMPLATE, ctx.language_name, opts),
        )?;

        missing_path_else(
            ctx.repo_path.join("Makefile"),
            ctx.allow_update,
            |path| generate_file(path, MAKEFILE_TEMPLATE, ctx.language_name, opts),
            |path| update_c_makefile(path, ctx.language_name, opts),
        )?;

        let cmakelists = missing_path_else(
            ctx.repo_path.join("CMakeLists.txt"),
            ctx.allow_update,
            |path| generate_file(path, CMAKELISTS_TXT_TEMPLATE, ctx.language_name, opts),
            |path| update_c_cmakelists(path, ctx.language_name),
        )?;
        // init --update overwrites this module so that fixes reach migrated projects.
        if fs::read_to_string(cmakelists.as_path())?.contains(CMAKE_PARSER_GENERATION_INCLUDE) {
            generate_file(
                &path.join("parser-generation.cmake"),
                CMAKE_PARSER_GENERATION_TEMPLATE,
                ctx.language_name,
                opts,
            )?;
        }

        Ok(())
    })?;
    Ok(())
}

fn generate_go_bindings(ctx: &InitContext, opts: &GenerateOpts, bindings_dir: &Path) -> Result<()> {
    missing_path(bindings_dir.join("go"), create_dir)?.apply(|path| {
        missing_path(path.join("binding.go"), |path| {
            generate_file(path, BINDING_GO_TEMPLATE, ctx.language_name, opts)
        })?;

        missing_path(path.join("binding_test.go"), |path| {
            generate_file(path, BINDING_TEST_GO_TEMPLATE, ctx.language_name, opts)
        })?;

        missing_path(ctx.repo_path.join("go.mod"), |path| {
            generate_file(path, GO_MOD_TEMPLATE, ctx.language_name, opts)
        })?;

        Ok(())
    })?;
    Ok(())
}

fn generate_python_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path(bindings_dir.join("python"), create_dir)?.apply(|path| {
        let snake_case_grammar_name = format!("tree_sitter_{}", ctx.language_name.to_snake_case());
        let lang_path = path.join(&snake_case_grammar_name);
        missing_path(&lang_path, create_dir)?;

        missing_path_else(
            lang_path.join("binding.c"),
            ctx.allow_update,
            |path| generate_file(path, PY_BINDING_C_TEMPLATE, ctx.language_name, opts),
            |path| update_python_binding_c(path, &snake_case_grammar_name),
        )?;

        missing_path_else(
            lang_path.join("__init__.py"),
            ctx.allow_update,
            |path| generate_file(path, INIT_PY_TEMPLATE, ctx.language_name, opts),
            |path| {
                let contents = fs::read_to_string(path)?;
                if contents.contains("uncomment these to include any queries") {
                    info!("Replacing __init__.py");
                    generate_file(path, INIT_PY_TEMPLATE, ctx.language_name, opts)?;
                }
                Ok(())
            },
        )?;

        missing_path_else(
            lang_path.join("__init__.pyi"),
            ctx.allow_update,
            |path| generate_file(path, INIT_PYI_TEMPLATE, ctx.language_name, opts),
            |path| update_python_init_pyi(path, ctx.language_name, opts),
        )?;

        missing_path(lang_path.join("py.typed"), |path| {
            generate_file(path, "", ctx.language_name, opts)
        })?;

        missing_path(path.join("tests"), create_dir)?.apply(|path| {
            missing_path_else(
                path.join("test_binding.py"),
                ctx.allow_update,
                |path| generate_file(path, TEST_BINDING_PY_TEMPLATE, ctx.language_name, opts),
                update_python_test_binding,
            )?;
            Ok(())
        })?;

        missing_path_else(
            ctx.repo_path.join("setup.py"),
            ctx.allow_update,
            |path| generate_file(path, SETUP_PY_TEMPLATE, ctx.language_name, opts),
            |path| update_python_setup_py(path, ctx.language_name, opts),
        )?;

        missing_path_else(
            ctx.repo_path.join("pyproject.toml"),
            ctx.allow_update,
            |path| {
                generate_file(
                    path,
                    PYPROJECT_TOML_TEMPLATE,
                    ctx.dashed_language_name.as_str(),
                    opts,
                )
            },
            |path| {
                let mut contents = fs::read_to_string(path)?;
                if !contents.contains("cp310-*") {
                    info!("Updating dependencies in pyproject.toml");
                    contents = contents
                        .replace(r#"build = "cp39-*""#, r#"build = "cp310-*""#)
                        .replace(r#"python = ">=3.9""#, r#"python = ">=3.10""#)
                        .replace("tree-sitter~=0.22", "tree-sitter~=0.24");
                    write_file(path, contents)?;
                }
                Ok(())
            },
        )?;

        Ok(())
    })?;
    Ok(())
}

fn generate_swift_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path(bindings_dir.join("swift"), create_dir)?.apply(|path| {
        let lang_path = path.join(opts.class_name);
        missing_path(&lang_path, create_dir)?;

        missing_path(lang_path.join(format!("{}.h", ctx.language_name)), |path| {
            generate_file(path, PARSER_NAME_H_TEMPLATE, ctx.language_name, opts)
        })?;

        missing_path(path.join(format!("{}Tests", opts.class_name)), create_dir)?.apply(
            |path| {
                missing_path(
                    path.join(format!("{}Tests.swift", opts.class_name)),
                    |path| generate_file(path, TESTS_SWIFT_TEMPLATE, ctx.language_name, opts),
                )?;

                Ok(())
            },
        )?;

        missing_path_else(
            ctx.repo_path.join("Package.swift"),
            ctx.allow_update,
            |path| generate_file(path, PACKAGE_SWIFT_TEMPLATE, ctx.language_name, opts),
            update_swift_package,
        )?;

        Ok(())
    })?;
    Ok(())
}

fn generate_zig_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path_else(
        ctx.repo_path.join("build.zig"),
        ctx.allow_update,
        |path| generate_file(path, BUILD_ZIG_TEMPLATE, ctx.language_name, opts),
        |path| {
            regenerate_if_missing(
                path,
                "b.pkg_hash.len",
                BUILD_ZIG_TEMPLATE,
                ctx.language_name,
                opts,
            )
        },
    )?;

    missing_path_else(
        ctx.repo_path.join("build.zig.zon"),
        ctx.allow_update,
        |path| generate_file(path, BUILD_ZIG_ZON_TEMPLATE, ctx.language_name, opts),
        |path| {
            let current = render_file(path, BUILD_ZIG_ZON_TEMPLATE, ctx.language_name, opts);
            zig::update_manifest(path, &current)
        },
    )?;

    missing_path(bindings_dir.join("zig"), create_dir)?.apply(|path| {
        missing_path_else(
            path.join("root.zig"),
            ctx.allow_update,
            |path| generate_file(path, ROOT_ZIG_TEMPLATE, ctx.language_name, opts),
            |path| {
                let contents = fs::read_to_string(path)?;
                if contents.contains("ts.Language") {
                    info!("Replacing root.zig");
                    generate_file(path, ROOT_ZIG_TEMPLATE, ctx.language_name, opts)?;
                }
                Ok(())
            },
        )?;

        Ok(())
    })?;
    Ok(())
}

fn generate_java_bindings(
    ctx: &InitContext,
    opts: &GenerateOpts,
    bindings_dir: &Path,
) -> Result<()> {
    missing_path(ctx.repo_path.join("pom.xml"), |path| {
        generate_file(path, POM_XML_TEMPLATE, ctx.language_name, opts)
    })?;

    missing_path(bindings_dir.join("java"), create_dir)?.apply(|path| {
        missing_path(path.join("main"), create_dir)?.apply(|path| {
            let package_path = opts
                .namespace
                .unwrap_or("io.github.treesitter")
                .replace(['-', '_'], "")
                .split('.')
                .fold(path.to_path_buf(), |path, dir| path.join(dir))
                .join("jtreesitter")
                .join(ctx.language_name.to_lowercase().replace('_', ""));
            missing_path(package_path, create_dir)?.apply(|path| {
                missing_path(path.join(format!("{}.java", opts.class_name)), |path| {
                    generate_file(path, BINDING_JAVA_TEMPLATE, ctx.language_name, opts)
                })?;

                Ok(())
            })?;

            Ok(())
        })?;

        missing_path(path.join("test"), create_dir)?.apply(|path| {
            missing_path(path.join(format!("{}Test.java", opts.class_name)), |path| {
                generate_file(path, TEST_JAVA_TEMPLATE, ctx.language_name, opts)
            })?;

            Ok(())
        })?;

        Ok(())
    })?;
    Ok(())
}

fn update_package_json(path: &Path, node_bindings: bool) -> Result<()> {
    let mut contents = fs::read_to_string(path)?
        .replace(
            r#""node-addon-api": "^8.3.1""#,
            r#""node-addon-api": "^8.5.0""#,
        )
        .replace(
            indoc! {r#"
            "prebuildify": "^6.0.1",
            "tree-sitter-cli":"#},
            indoc! {r#"
            "prebuildify": "^6.0.1",
            "tree-sitter": "^0.25.0",
            "tree-sitter-cli":"#},
        );
    if !contents.contains("module") {
        info!("Migrating package.json to ESM");
        contents = contents.replace(
            r#""repository":"#,
            indoc! {r#"
            "type": "module",
              "repository":"#},
        );
    }
    if node_bindings {
        let mut package: Value =
            serde_json::from_str(contents.strip_prefix('\u{feff}').unwrap_or(&contents))
                .with_context(|| format!("Failed to parse {}", path.display()))?;
        let original = package.clone();
        let template: Value = serde_json::from_str(PACKAGE_JSON_TEMPLATE)?;
        let fields = package
            .as_object_mut()
            .context("package.json must be an object")?;
        for &key in NODE_PACKAGE_FIELDS {
            let value = template
                .get(key)
                .with_context(|| format!("package.json template is missing {key}"))?;
            fields.entry(key).or_insert_with(|| value.clone());
        }
        for &(field, keys) in NODE_PACKAGE_ENTRIES {
            let value = fields
                .entry(field)
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(entries) = value.as_object_mut() else {
                warn!("Skipping {field} in {}: expected an object", path.display());
                continue;
            };
            for &key in keys {
                let value = template
                    .get(field)
                    .and_then(|entries| entries.get(key))
                    .with_context(|| format!("package.json template is missing {field}.{key}"))?;
                entries.entry(key).or_insert_with(|| value.clone());
            }
        }
        if let Some(files) = fields.get_mut("files") {
            if let Some(files) = files.as_array_mut() {
                for &file in NODE_PACKAGE_FILES {
                    let file = Value::String(file.to_string());
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
            } else {
                warn!("Skipping files in {}: expected an array", path.display());
            }
        }
        if package != original {
            let dependencies_changed = [
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "peerDependenciesMeta",
            ]
            .iter()
            .any(|field| package.get(field) != original.get(field));
            if dependencies_changed && path.with_file_name("package-lock.json").exists() {
                warn!(
                    "Node dependencies changed in {}. Run `npm install` to refresh package-lock.json before `npm ci`.",
                    path.display()
                );
            }
            contents = serde_json::to_string_pretty(&package)? + "\n";
        }
    }
    write_file(path, contents)?;
    Ok(())
}

fn update_grammar_js(path: &Path) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if contents.contains("module.exports") {
        info!("Migrating grammar.js to ESM");
        contents = contents.replace("module.exports =", "export default");
        write_file(path, contents)?;
    }
    Ok(())
}

fn update_gitignore(path: &Path) -> Result<()> {
    // NOTE: this modifies `contents` but never calls `write_file` (pre-existing bug)
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("Zig artifacts") {
        info!("Adding zig entries to .gitignore");
        contents.push('\n');
        contents.push_str(indoc! {"
        # Zig artifacts
        .zig-cache/
        zig-cache/
        zig-out/
        "});
    }
    Ok(())
}

fn update_gitattributes(path: &Path) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    let c_bindings_entry = "bindings/c/* ";
    if contents.contains(c_bindings_entry) {
        info!("Updating c bindings entry in .gitattributes");
        contents = contents.replace(c_bindings_entry, "bindings/c/** ");
    }
    if !contents.contains("Zig bindings") {
        info!("Adding zig entries to .gitattributes");
        contents.push('\n');
        contents.push_str(indoc! {"
        # Zig bindings
        build.zig linguist-generated
        build.zig.zon linguist-generated
        "});
    }
    write_file(path, contents)?;
    Ok(())
}

fn update_rust_build_rs(path: &Path) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("wasm32-unknown-unknown") {
        info!("Adding wasm32-unknown-unknown target to bindings/rust/build.rs");
        let replacement = indoc!{r#"
            c_config.flag("-utf-8");

            if std::env::var("TARGET").unwrap() == "wasm32-unknown-unknown" {
                let Ok(wasm_headers) = std::env::var("DEP_TREE_SITTER_LANGUAGE_WASM_HEADERS") else {
                    panic!("Environment variable DEP_TREE_SITTER_LANGUAGE_WASM_HEADERS must be set by the language crate");
                };

                c_config.include(&wasm_headers);
            }
        "#}
            .lines()
            .map(|line| if line.is_empty() { line.to_string() } else { format!("    {line}") })
            .collect::<Vec<_>>()
            .join("\n");

        contents = contents.replace(r#"    c_config.flag("-utf-8");"#, &replacement);
    }

    write_file(path, contents)?;
    Ok(())
}

fn update_c_makefile(path: &Path, language_name: &str, opts: &GenerateOpts) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("cd '$(DESTDIR)$(LIBDIR)' && ln -sf") {
        info!("Replacing Makefile");
        generate_file(path, MAKEFILE_TEMPLATE, language_name, opts)?;
    } else {
        let abi_versioning = indoc! {r"
            # ABI versioning
            SONAME_MAJOR = $(shell sed -n 's/\#define LANGUAGE_VERSION //p' $(PARSER))
            SONAME_MINOR = $(word 1,$(subst ., ,$(VERSION)))
            "};
        if contents.contains(abi_versioning) {
            info!("Removing the ABI version from the library version in Makefile");
            contents = contents.replace(
                abi_versioning,
                indoc! {r"
                    # library versioning
                    SONAME_MAJOR = $(word 1,$(subst ., ,$(VERSION)))
                    SONAME_MINOR = $(word 2,$(subst ., ,$(VERSION)))
                    "},
            );
        }
        // Older templates derive parser.c from src/grammar.json. Generating that file with
        // `--no-parser` also builds the parse table, so one step from grammar.js is cheaper.
        if let Some(rule) = [
            "$(SRC_DIR)/grammar.json: grammar.js\n\t$(TS) generate --no-parser $^\n\n$(PARSER): $(SRC_DIR)/grammar.json\n\t$(TS) generate $^\n",
            "$(PARSER): $(SRC_DIR)/grammar.json\n\t$(TS) generate $^\n",
        ]
        .into_iter()
        .find(|rule| contents.contains(rule))
        {
            info!("Generating the parser directly from grammar.js in Makefile");
            contents = contents.replace(rule, "$(PARSER): grammar.js\n\t$(TS) generate $^\n");
        }
        if !contents.contains("\nDESCRIPTION :=")
            && let Some(version_line) = contents.lines().find(|l| l.starts_with("VERSION := "))
        {
            info!("Adding DESCRIPTION to Makefile");
            let description = opts.description.map_or_else(
                || format!("{} grammar for tree-sitter", opts.camel_parser_name),
                str::to_string,
            );
            contents = contents.replace(
                version_line,
                &format!("{version_line}\nDESCRIPTION := {description}"),
            );
        }
        write_file(path, contents)?;
    }
    Ok(())
}

fn update_c_cmakelists(path: &Path, language_name: &str) -> Result<()> {
    let target_name = format!("tree-sitter-{}", language_name.to_kebab_case());
    let original = fs::read_to_string(path)?;
    let uses_crlf = original
        .split_once('\n')
        .is_some_and(|(first, _)| first.ends_with('\r'));
    let contents = original.replace("\r\n", "\n");
    let generation_command = indoc! {r#"
        add_custom_command(OUTPUT "${CMAKE_CURRENT_SOURCE_DIR}/src/parser.c"
                                  "${CMAKE_CURRENT_SOURCE_DIR}/src/grammar.json"
                                  "${CMAKE_CURRENT_SOURCE_DIR}/src/node-types.json"
                           BYPRODUCTS "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/parser.h"
                                      "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/alloc.h"
                                      "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/array.h"
                           DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/grammar.js"
                           COMMAND "${TREE_SITTER_CLI}" generate grammar.js
                           WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                           COMMENT "Generating parser.c")
        "#};
    let replaced_contents = contents
        .replace("\n                            --abi=${TREE_SITTER_ABI_VERSION}", "")
        .replace("add_custom_target(test", "add_custom_target(ts-test")
        .replace(
            &formatdoc! {r#"
            install(FILES bindings/c/{target_name}.h
                    DESTINATION "${{CMAKE_INSTALL_INCLUDEDIR}}/tree_sitter")
            "#},
            indoc! {r#"
            install(DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/bindings/c/tree_sitter"
                    DESTINATION "${CMAKE_INSTALL_INCLUDEDIR}"
                    FILES_MATCHING PATTERN "*.h")
            "#}
        ).replace(
            &format!("target_include_directories({target_name} PRIVATE src)"),
            &formatdoc! {"
            target_include_directories({target_name}
                                       PRIVATE src
                                       INTERFACE $<BUILD_INTERFACE:${{CMAKE_CURRENT_SOURCE_DIR}}/bindings/c>
                                                 $<INSTALL_INTERFACE:${{CMAKE_INSTALL_INCLUDEDIR}}>)
            "}
        ).replace(
            indoc! {r#"
            add_custom_command(OUTPUT "${CMAKE_CURRENT_SOURCE_DIR}/src/parser.c"
                               DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/src/grammar.json"
                               COMMAND "${TREE_SITTER_CLI}" generate src/grammar.json
                               WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                               COMMENT "Generating parser.c")
            "#},
            generation_command
        )
        .replace(
            indoc! {r#"
            add_custom_command(OUTPUT "${CMAKE_CURRENT_SOURCE_DIR}/src/grammar.json"
                                      "${CMAKE_CURRENT_SOURCE_DIR}/src/node-types.json"
                               DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/grammar.js"
                               COMMAND "${TREE_SITTER_CLI}" generate grammar.js --no-parser
                               WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                               COMMENT "Generating grammar.json")

            add_custom_command(OUTPUT "${CMAKE_CURRENT_SOURCE_DIR}/src/parser.c"
                               BYPRODUCTS "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/parser.h"
                                          "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/alloc.h"
                                          "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/array.h"
                               DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/src/grammar.json"
                               COMMAND "${TREE_SITTER_CLI}" generate src/grammar.json
                               WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                               COMMENT "Generating parser.c")
            "#},
            generation_command
        )
        .replace(
            r#"SOVERSION "${TREE_SITTER_ABI_VERSION}.${PROJECT_VERSION_MAJOR}""#,
            r#"SOVERSION "${PROJECT_VERSION_MAJOR}.${PROJECT_VERSION_MINOR}""#,
        );
    let parser_argument_pattern = format!(
        r#"(add_library\s*\(\s*{}\s+(?:(?:STATIC|SHARED|MODULE|EXCLUDE_FROM_ALL)\s+)*)(?:"(?:\$\{{CMAKE_CURRENT_SOURCE_DIR\}}/)?src/parser\.c"|(?:\$\{{CMAKE_CURRENT_SOURCE_DIR\}}/)?src/parser\.c)([\s)])"#,
        regex::escape(&target_name)
    );
    let parser_argument = Regex::new(&parser_argument_pattern).unwrap();
    let replaced_contents = if replaced_contents.contains(generation_command)
        && parser_argument.is_match(&replaced_contents)
    {
        let replaced_contents =
            parser_argument.replace(&replaced_contents, |capture: &regex::Captures<'_>| {
                format!(r#"{}"${{tree_sitter_parser}}"{}"#, &capture[1], &capture[2])
            });
        let test_target = Regex::new(
            r#"add_custom_target\(ts-test\s+"\$\{TREE_SITTER_CLI\}"\s+test\s+WORKING_DIRECTORY\s+"\$\{CMAKE_CURRENT_SOURCE_DIR\}"\s+COMMENT\s+"tree-sitter test"\)"#,
        ).unwrap();
        let replaced_contents =
            test_target.replace(&replaced_contents, "tree_sitter_add_test_target()");

        replaced_contents
            .replace(
                "cmake_minimum_required(VERSION 3.13)",
                "cmake_minimum_required(VERSION 3.28)",
            )
            .replace(
                "find_program(TREE_SITTER_CLI tree-sitter DOC \"Tree-sitter CLI\" REQUIRED)\n",
                "",
            )
            .replace(
                "find_program(TREE_SITTER_CLI tree-sitter DOC \"Tree-sitter CLI\")\n",
                "",
            )
            .replace(
                " PRIVATE src/scanner.c)",
                r#" PRIVATE "${tree_sitter_scanner}")"#,
            )
            .replace("PRIVATE src\n", "PRIVATE ${tree_sitter_include_dirs}\n")
            .replace(
                generation_command,
                &format!("{CMAKE_PARSER_GENERATION_INCLUDE}\n"),
            )
    } else {
        replaced_contents
    };
    // The default version in this block differs between the CLI versions that wrote it.
    let replaced_contents = Regex::new(indoc! {r#"
        set\(TREE_SITTER_ABI_VERSION \d+ CACHE STRING "Tree-sitter ABI version"\)
        if\(NOT \$\{TREE_SITTER_ABI_VERSION\} MATCHES "\^\[0-9\]\+\$"\)
            unset\(TREE_SITTER_ABI_VERSION CACHE\)
            message\(FATAL_ERROR "TREE_SITTER_ABI_VERSION must be an integer"\)
        endif\(\)

        "#})
    .unwrap()
    .replace(&replaced_contents, "")
    .into_owned();
    if !replaced_contents.eq(&contents) {
        info!("Updating CMakeLists.txt");
        let replaced_contents = if uses_crlf {
            replaced_contents.replace('\n', "\r\n")
        } else {
            replaced_contents
        };
        write_file(path, replaced_contents)?;
    }
    Ok(())
}

fn update_python_binding_c(path: &Path, snake_case_grammar_name: &str) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("PyModuleDef_Init") {
        info!("Updating bindings/python/{snake_case_grammar_name}/binding.c");
        contents = contents
            .replace("PyModule_Create", "PyModuleDef_Init")
            .replace(
                "static PyMethodDef methods[] = {\n",
                indoc! {"
                static struct PyModuleDef_Slot slots[] = {
                #ifdef Py_GIL_DISABLED
                    {Py_mod_gil, Py_MOD_GIL_NOT_USED},
                #endif
                    {0, NULL}
                };

                static PyMethodDef methods[] = {
                "},
            )
            .replace(
                indoc! {"
                .m_size = -1,
                    .m_methods = methods
                "},
                indoc! {"
                .m_size = 0,
                    .m_methods = methods,
                    .m_slots = slots,
                "},
            );
        write_file(path, contents)?;
    }
    Ok(())
}

fn update_python_init_pyi(path: &Path, language_name: &str, opts: &GenerateOpts) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if contents.contains("uncomment these to include any queries") {
        info!("Replacing __init__.pyi");
        generate_file(path, INIT_PYI_TEMPLATE, language_name, opts)?;
    } else if !contents.contains("CapsuleType") {
        info!("Updating __init__.pyi");
        contents = contents
            .replace(
                "from typing import Final",
                "from typing import Final\nfrom typing_extensions import CapsuleType",
            )
            .replace("-> object:", "-> CapsuleType:");
        write_file(path, contents)?;
    }
    Ok(())
}

fn update_python_test_binding(path: &Path) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("Parser(Language(") {
        info!("Updating Language function in bindings/python/tests/test_binding.py");
        contents = contents
            .replace("tree_sitter.Language(", "Parser(Language(")
            .replace(".language())\n", ".language()))\n")
            .replace(
                "import tree_sitter\n",
                "from tree_sitter import Language, Parser\n",
            );
        write_file(path, contents)?;
    }
    Ok(())
}

fn update_python_setup_py(path: &Path, language_name: &str, opts: &GenerateOpts) -> Result<()> {
    let mut contents = fs::read_to_string(path)?;
    if !contents.contains("build_ext") {
        info!("Replacing setup.py");
        generate_file(path, SETUP_PY_TEMPLATE, language_name, opts)?;
    } else {
        if !contents.contains(" and not get_config_var") {
            info!("Updating Python free-threading support in setup.py");
            contents = contents.replace(
                r#"startswith("cp"):"#,
                r#"startswith("cp") and not get_config_var("Py_GIL_DISABLED"):"#,
            );
            write_file(path, &contents)?;
        }
        if !contents.contains("include(\"src/*.c\")") {
            info!("Updating sdist file list in setup.py");
            let contents = contents.replace(
                "include(\"src/tree_sitter/*.h\")",
                "include(\"src/tree_sitter/*.h\")\n        self.filelist.include(\"src/*.c\")",
            );
            write_file(path, &contents)?;
        }
    }
    Ok(())
}

fn update_swift_package(path: &Path) -> Result<()> {
    let contents = fs::read_to_string(path)?;
    let replaced_contents = contents
        .replace(
            "https://github.com/ChimeHQ/SwiftTreeSitter",
            "https://github.com/tree-sitter/swift-tree-sitter",
        )
        .replace("// swift-tools-version:5.3", "// swift-tools-version:5.6")
        .replace(
            "\nvar sources =",
            "\nlet dir = Context.packageDirectory\nvar sources =",
        )
        .replace(
            "atPath: \"src/scanner.c\"",
            "atPath: \"\\(dir)/src/scanner.c\"",
        )
        .replace("version: \"0.8.0\")", "version: \"0.10.0\")")
        .replace("version: \"0.9.0\")", "version: \"0.10.0\")")
        .replace("(name: \"SwiftTreeSitter\", url:", "(url:")
        .replace(
            "    \"SwiftTreeSitter\"",
            "    .product(name: \"SwiftTreeSitter\", package: \"swift-tree-sitter\")",
        );
    if !replaced_contents.eq(&contents) {
        info!("Updating Package.swift");
        write_file(path, replaced_contents)?;
    }
    Ok(())
}

fn regenerate_if_missing(
    path: &Path,
    marker: &str,
    template: &str,
    language_name: &str,
    opts: &GenerateOpts,
) -> Result<()> {
    let contents = fs::read_to_string(path)?;
    if !contents.contains(marker) {
        let filename = path.file_name().unwrap().to_str().unwrap();
        info!("Replacing {filename}");
        generate_file(path, template, language_name, opts)?;
    }
    Ok(())
}

pub fn get_root_path(path: &Path) -> Result<PathBuf> {
    let mut pathbuf = path.to_owned();
    let filename = path.file_name().unwrap().to_str().unwrap();
    let is_package_json = filename == "package.json";
    loop {
        let json = pathbuf
            .exists()
            .then(|| {
                let contents = fs::read_to_string(pathbuf.as_path())
                    .with_context(|| format!("Failed to read {filename}"))?;
                if is_package_json {
                    serde_json::from_str::<Map<String, Value>>(&contents)
                        .context(format!("Failed to parse {filename}"))
                        .map(|v| v.contains_key("tree-sitter"))
                } else {
                    serde_json::from_str::<TreeSitterJSON>(&contents)
                        .context(format!("Failed to parse {filename}"))
                        .map(|_| true)
                }
            })
            .transpose()?;
        if json == Some(true) {
            return Ok(pathbuf.parent().unwrap().to_path_buf());
        }
        pathbuf.pop();
        if !pathbuf.pop() {
            return Err(anyhow!(format!(
                concat!(
                    "Failed to locate a {} file,",
                    " please ensure you have one, and if you don't then consult the docs",
                ),
                filename
            )));
        }
        pathbuf.push(filename);
    }
}

fn generate_file(
    path: &Path,
    template: &str,
    language_name: &str,
    generate_opts: &GenerateOpts,
) -> Result<()> {
    write_file(
        path,
        render_file(path, template, language_name, generate_opts),
    )?;
    Ok(())
}

fn render_file(
    path: &Path,
    template: &str,
    language_name: &str,
    generate_opts: &GenerateOpts,
) -> String {
    let filename = path.file_name().unwrap().to_str().unwrap();

    let lower_parser_name = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("java"))
    {
        language_name.to_snake_case().replace('_', "")
    } else {
        language_name.to_snake_case()
    };

    let mut replacement = template
        .replace(
            CAMEL_PARSER_NAME_PLACEHOLDER,
            generate_opts.camel_parser_name,
        )
        .replace(
            TITLE_PARSER_NAME_PLACEHOLDER,
            generate_opts.title_parser_name,
        )
        .replace(
            UPPER_PARSER_NAME_PLACEHOLDER,
            &language_name.to_shouty_snake_case(),
        )
        .replace(
            KEBAB_PARSER_NAME_PLACEHOLDER,
            &language_name.to_kebab_case(),
        )
        .replace(LOWER_PARSER_NAME_PLACEHOLDER, &lower_parser_name)
        .replace(PARSER_NAME_PLACEHOLDER, language_name)
        .replace(CLI_VERSION_PLACEHOLDER, CLI_VERSION)
        .replace(
            RUST_BINDING_VERSION_PLACEHOLDER,
            &rust_version::resolve_rust_binding_version(
                option_env!("TREE_SITTER_FORK_VERSION"),
                Some(env!("RUST_BINDING_VERSION")),
            ),
        )
        .replace(
            PARSER_VERSION_PLACEHOLDER,
            &generate_opts.version.to_string(),
        )
        .replace(PARSER_CLASS_NAME_PLACEHOLDER, generate_opts.class_name);

    apply_author_placeholders(&mut replacement, filename, generate_opts);
    apply_package_metadata_placeholders(&mut replacement, filename, language_name, generate_opts);

    if filename == "build.zig.zon" {
        let id = rand::rng().random_range(1u32..0xFFFF_FFFFu32);
        let checksum = crc32(format!("tree_sitter_{language_name}").as_bytes());
        replacement = replacement.replace(
            PARSER_FINGERPRINT_PLACEHOLDER,
            &format!("0x{checksum:08x}{id:08x}"),
        );
    }

    replacement
}

fn apply_author_placeholders(
    replacement: &mut String,
    filename: &str,
    generate_opts: &GenerateOpts,
) {
    if let Some(name) = generate_opts.author_name {
        *replacement = replacement.replace(AUTHOR_NAME_PLACEHOLDER, name);
    } else if let Some(placeholder) = missing_author_name_placeholder(filename) {
        *replacement = replacement.replace(placeholder, "");
    }

    if let Some(email) = generate_opts.author_email {
        let formatted = match filename {
            "Cargo.toml" | "grammar.js" => format!("<{email}>"),
            _ => email.to_string(),
        };
        *replacement = replacement.replace(AUTHOR_EMAIL_PLACEHOLDER, &formatted);
    } else if let Some(placeholder) = missing_author_email_placeholder(filename) {
        *replacement = replacement.replace(placeholder, "");
    }

    match (generate_opts.author_url, filename) {
        (Some(url), "package.json" | "pom.xml") => {
            *replacement = replacement.replace(AUTHOR_URL_PLACEHOLDER, url);
        }
        (None, "package.json") => {
            *replacement = replacement.replace(AUTHOR_URL_PLACEHOLDER_JS, "");
        }
        (None, "pom.xml") => {
            *replacement = replacement.replace(AUTHOR_URL_PLACEHOLDER_JAVA, "");
        }
        _ => {}
    }

    strip_empty_author_block(replacement, filename, generate_opts);
}

fn missing_author_name_placeholder(filename: &str) -> Option<&'static str> {
    match filename {
        "package.json" => Some(AUTHOR_NAME_PLACEHOLDER_JS),
        "pyproject.toml" => Some(AUTHOR_NAME_PLACEHOLDER_PY),
        "grammar.js" => Some(AUTHOR_NAME_PLACEHOLDER_GRAMMAR),
        "Cargo.toml" => Some(AUTHOR_NAME_PLACEHOLDER_RS),
        "pom.xml" => Some(AUTHOR_NAME_PLACEHOLDER_JAVA),
        _ => None,
    }
}

fn missing_author_email_placeholder(filename: &str) -> Option<&'static str> {
    match filename {
        "package.json" => Some(AUTHOR_EMAIL_PLACEHOLDER_JS),
        "pyproject.toml" => Some(AUTHOR_EMAIL_PLACEHOLDER_PY),
        "grammar.js" => Some(AUTHOR_EMAIL_PLACEHOLDER_GRAMMAR),
        "Cargo.toml" => Some(AUTHOR_EMAIL_PLACEHOLDER_RS),
        "pom.xml" => Some(AUTHOR_EMAIL_PLACEHOLDER_JAVA),
        _ => None,
    }
}

fn strip_empty_author_block(
    replacement: &mut String,
    filename: &str,
    generate_opts: &GenerateOpts,
) {
    if generate_opts.author_name.is_some() || generate_opts.author_email.is_some() {
        return;
    }

    let markers = match (generate_opts.author_url.is_none(), filename) {
        (true, "package.json") => Some((AUTHOR_BLOCK_JS, "},", 2)),
        (true, "pom.xml") => Some((AUTHOR_BLOCK_JAVA, "</developer>", 12)),
        (false, "pyproject.toml") => Some((AUTHOR_BLOCK_PY, "}]", 2)),
        (false, "grammar.js") => Some((AUTHOR_BLOCK_GRAMMAR, " \n", 1)),
        (false, "Cargo.toml") => Some((AUTHOR_BLOCK_RS, "\"]", 2)),
        _ => None,
    };

    if let Some((start_marker, end_marker, end_len)) = markers
        && let Some(start_idx) = replacement.find(start_marker)
        && let Some(end_idx) = replacement[start_idx..]
            .find(end_marker)
            .map(|i| i + start_idx + end_len)
    {
        replacement.replace_range(start_idx..end_idx, "");
    }
}

fn apply_package_metadata_placeholders(
    replacement: &mut String,
    filename: &str,
    language_name: &str,
    generate_opts: &GenerateOpts,
) {
    let license = generate_opts.license.unwrap_or("MIT");
    let default_description = format!(
        "{} grammar for tree-sitter",
        generate_opts.camel_parser_name
    );
    let description = generate_opts.description.unwrap_or(&default_description);

    let default_repo = format!("https://github.com/tree-sitter/tree-sitter-{language_name}");
    let repository = generate_opts.repository.unwrap_or(&default_repo);
    let stripped_repo = repository.replace("https://", "");

    let namespace = generate_opts.namespace.unwrap_or("io.github.tree-sitter");
    let cleaned_ns = namespace.replace(['-', '_'], "");

    *replacement = replacement
        .replace(PARSER_LICENSE_PLACEHOLDER, license)
        .replace(PARSER_DESCRIPTION_PLACEHOLDER, description)
        .replace(PARSER_URL_STRIPPED_PLACEHOLDER, &stripped_repo)
        .replace(PARSER_URL_PLACEHOLDER, repository)
        .replace(PARSER_NS_CLEANED_PLACEHOLDER, &cleaned_ns)
        .replace(PARSER_NS_PLACEHOLDER, namespace);

    match (generate_opts.funding, filename) {
        (Some(funding_url), "pyproject.toml" | "package.json") => {
            *replacement = replacement.replace(FUNDING_URL_PLACEHOLDER, funding_url);
        }
        (None, "package.json") => {
            *replacement = replacement.replace("  \"funding\": \"FUNDING_URL\",\n", "");
        }
        (None, "pyproject.toml") => {
            *replacement = replacement.replace("Funding = \"FUNDING_URL\"\n", "");
        }
        _ => {}
    }
}

fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .with_context(|| format!("Failed to create {:?}", path.to_string_lossy()))
}

#[derive(PartialEq, Eq, Debug)]
enum PathState<P>
where
    P: AsRef<Path>,
{
    Exists(P),
    Missing(P),
}

#[expect(dead_code, reason = "provides complete API for path state handling")]
impl<P> PathState<P>
where
    P: AsRef<Path>,
{
    fn exists(&self, mut action: impl FnMut(&Path) -> Result<()>) -> Result<&Self> {
        if let Self::Exists(path) = self {
            action(path.as_ref())?;
        }
        Ok(self)
    }

    fn missing(&self, mut action: impl FnMut(&Path) -> Result<()>) -> Result<&Self> {
        if let Self::Missing(path) = self {
            action(path.as_ref())?;
        }
        Ok(self)
    }

    fn apply(&self, mut action: impl FnMut(&Path) -> Result<()>) -> Result<&Self> {
        action(self.as_path())?;
        Ok(self)
    }

    fn apply_state(&self, mut action: impl FnMut(&Self) -> Result<()>) -> Result<&Self> {
        action(self)?;
        Ok(self)
    }

    fn as_path(&self) -> &Path {
        match self {
            Self::Exists(path) | Self::Missing(path) => path.as_ref(),
        }
    }
}

fn missing_path<P, F>(path: P, mut action: F) -> Result<PathState<P>>
where
    P: AsRef<Path>,
    F: FnMut(&Path) -> Result<()>,
{
    let path_ref = path.as_ref();
    if !path_ref.exists() {
        action(path_ref)?;
        Ok(PathState::Missing(path))
    } else {
        Ok(PathState::Exists(path))
    }
}

fn missing_path_else<P, T, F>(
    path: P,
    allow_update: bool,
    mut action: T,
    mut else_action: F,
) -> Result<PathState<P>>
where
    P: AsRef<Path>,
    T: FnMut(&Path) -> Result<()>,
    F: FnMut(&Path) -> Result<()>,
{
    let path_ref = path.as_ref();
    if !path_ref.exists() {
        action(path_ref)?;
        Ok(PathState::Missing(path))
    } else {
        if allow_update {
            else_action(path_ref)?;
        }
        Ok(PathState::Exists(path))
    }
}

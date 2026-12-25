use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(feature = "load")]
use std::{
    env, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use bitflags::bitflags;
use node_types::VariableInfo;
use rules::Symbol;
#[cfg(feature = "load")]
use semver::Version;
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod bitvec;
mod build_tables;
mod dedup;
mod grammars;
mod lex_table_pack;
mod name_roles;
mod nfa;
mod node_types;
pub mod parse_grammar;
mod prepare_grammar;
#[cfg(feature = "qjs-rt")]
mod quickjs;
mod render;
mod rules;
mod strpool;
mod tables;

pub use build_tables::ParseTableBuilderError;
use build_tables::build_tables;
use grammars::{InlinedProductionMap, LexicalGrammar, SyntaxGrammar};
pub use node_types::{InvalidSupertypeError, SuperTypeCycleError, VariableInfoError};
pub use parse_grammar::ParseGrammarError;
use parse_grammar::parse_grammar;
pub use prepare_grammar::PrepareGrammarError;
use prepare_grammar::{TailSharing, prepare_grammar};
use render::render_c_code;
pub use render::{GenerationProfile, RenderError, parser_fingerprint};

use crate::{
    grammars::InputGrammar, prepare_grammar::PreparedGrammar, rules::Alias, strpool::StrPool,
};

struct PreparedOutput {
    name_roles: Option<name_roles::NameRoles>,
    syntax_grammar: SyntaxGrammar,
    lexical_grammar: LexicalGrammar,
    inlines: InlinedProductionMap,
    simple_aliases: BTreeMap<Symbol, Alias>,
    variable_info: Vec<VariableInfo>,
    str_pool: StrPool,
}

struct GeneratedParser {
    c_code: String,
    #[cfg(feature = "load")]
    node_types_json: String,
}

const LANGUAGE_VERSION: usize = 0x5742_0015;

pub const ALLOC_HEADER: &str = include_str!("templates/alloc.h");
pub const ARRAY_HEADER: &str = include_str!("templates/array.h");
pub const PARSER_HEADER: &str = include_str!("parser.h.inc");

pub type GenerateResult<T> = Result<T, GenerateError>;

#[derive(Debug, Error, Serialize, Deserialize)]
pub enum GenerateError {
    #[error(
        "Generation profile fingerprint does not match the unprofiled parser; record the profile again with this CLI (tree-sitter generate, then tree-sitter profile --output <profile> with the training inputs)"
    )]
    ProfileMismatch,
    #[error("Error with specified path -- {0}")]
    GrammarPath(IoError),
    #[error(transparent)]
    IO(IoError),
    #[cfg(feature = "load")]
    #[error(transparent)]
    LoadGrammarFile(#[from] LoadGrammarError),
    #[error("Grammar file `{0}` not found")]
    GrammarFileNotFound(PathBuf),
    #[error(transparent)]
    ParseGrammar(#[from] ParseGrammarError),
    #[error(transparent)]
    Prepare(#[from] PrepareGrammarError),
    #[error(transparent)]
    VariableInfo(#[from] VariableInfoError),
    #[error(transparent)]
    BuildTables(#[from] ParseTableBuilderError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[cfg(feature = "load")]
    #[error(transparent)]
    ParseVersion(#[from] ParseVersionError),
    #[error(transparent)]
    SuperTypeCycle(#[from] SuperTypeCycleError),
}

#[derive(Debug, Error)]
pub struct IoError {
    pub error: std::io::Error,
    pub path: Option<PathBuf>,
}

#[cfg(feature = "load")]
impl IoError {
    fn new(error: std::io::Error, path: Option<&Path>) -> Self {
        Self {
            error,
            path: path.map(Path::to_path_buf),
        }
    }
}

impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)?;
        if let Some(ref path) = self.path {
            write!(f, " ({})", path.display())?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct IoErrorRepr {
    message: String,
    raw_os_error: Option<i32>,
    path: Option<PathBuf>,
}

impl Serialize for IoError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        IoErrorRepr {
            message: self.error.to_string(),
            raw_os_error: self.error.raw_os_error(),
            path: self.path.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for IoError {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let repr = IoErrorRepr::deserialize(deserializer)?;
        let error = repr.raw_os_error.map_or_else(
            || std::io::Error::other(repr.message),
            std::io::Error::from_raw_os_error,
        );
        Ok(Self {
            error,
            path: repr.path,
        })
    }
}

#[cfg(feature = "load")]
pub type LoadGrammarFileResult<T> = Result<T, LoadGrammarError>;

#[cfg(feature = "load")]
#[derive(Debug, Error, Serialize, Deserialize)]
pub enum LoadGrammarError {
    #[error("Path to a grammar file with `.js` or `.json` extension is required")]
    InvalidPath,
    #[error("Failed to load grammar.js -- {0}")]
    LoadJSGrammarFile(#[from] JSError),
    #[error("Failed to load grammar.json -- {0}")]
    IO(IoError),
    #[error("Unknown grammar file extension: {0:?}")]
    FileExtension(PathBuf),
}

#[cfg(feature = "load")]
#[derive(Debug, Error, Serialize, Deserialize)]
pub enum ParseVersionError {
    #[error("{0}")]
    Version(String),
    #[error("{0}")]
    JSON(String),
    #[error(transparent)]
    IO(IoError),
}

#[cfg(feature = "load")]
pub type JSResult<T> = Result<T, JSError>;

#[cfg(feature = "load")]
#[derive(Debug, Error, Serialize, Deserialize)]
pub enum JSError {
    #[error("Failed to run `{runtime}` -- {error}")]
    JSRuntimeSpawn { runtime: String, error: String },
    #[error("Got invalid UTF8 from `{runtime}` -- {error}")]
    JSRuntimeUtf8 { runtime: String, error: String },
    #[error("`{runtime}` process exited with status {code}")]
    JSRuntimeExit { runtime: String, code: i32 },
    #[error("Failed to open stdin for `{runtime}`")]
    JSRuntimeStdin { runtime: String },
    #[error("Failed to write {item} to `{runtime}`'s stdin -- {error}")]
    JSRuntimeWrite {
        runtime: String,
        item: String,
        error: String,
    },
    #[error("Failed to read output from `{runtime}` -- {error}")]
    JSRuntimeRead { runtime: String, error: String },
    #[error(transparent)]
    IO(IoError),
    #[cfg(feature = "qjs-rt")]
    #[error("Failed to get relative path")]
    RelativePath,
    #[error("Could not parse this package's version as semver -- {0}")]
    Semver(String),
    #[error("Failed to serialize grammar JSON -- {0}")]
    Serialzation(String),
    #[cfg(feature = "qjs-rt")]
    #[error("QuickJS error: {0}")]
    QuickJS(String),
}

#[cfg(feature = "load")]
impl From<serde_json::Error> for JSError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialzation(value.to_string())
    }
}

#[cfg(feature = "load")]
impl From<semver::Error> for JSError {
    fn from(value: semver::Error) -> Self {
        Self::Semver(value.to_string())
    }
}

#[cfg(feature = "qjs-rt")]
impl From<rquickjs::Error> for JSError {
    fn from(value: rquickjs::Error) -> Self {
        Self::QuickJS(value.to_string())
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct OptLevel: u32 {
        const MergeStates = 1 << 0;
    }
}

impl Default for OptLevel {
    fn default() -> Self {
        Self::MergeStates
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Diagnostic {
    UnnecessaryConflicts(Vec<Vec<String>>),
    UnaryChoice {
        name: Option<String>,
    },
    UnarySeq {
        name: Option<String>,
    },
    UnsupportedRegexFlag {
        flag: char,
        pattern: String,
    },
    SupertypeInlined {
        name: String,
    },
    /// The parser was generated without shared parse states, because sharing them causes an undeclared
    /// conflict between the rules.
    UnsharedTails {
        rules: Vec<String>,
    },
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnnecessaryConflicts(conflicts) => {
                writeln!(f, "unnecessary conflicts:")?;
                for (i, conflict) in conflicts.iter().enumerate() {
                    write!(f, "  ")?;
                    if conflict.is_empty() {
                        write!(f, "an empty set `[]`")?;
                    } else {
                        write!(f, "`{}`", conflict.join("`, `"))?;
                    }
                    if i < conflicts.len() - 1 {
                        writeln!(f)?;
                    }
                }
            }
            Self::UnaryChoice { name } => {
                write!(
                    f,
                    "rule {} contains a `choice` rule with a single element. this is unnecessary.",
                    name.as_deref().unwrap_or("<ANONYMOUS>")
                )?;
            }
            Self::UnarySeq { name } => {
                write!(
                    f,
                    "rule {} contains a `seq` rule with a single element. this is unnecessary.",
                    name.as_deref().unwrap_or("<ANONYMOUS>")
                )?;
            }
            Self::UnsharedTails { rules } => {
                write!(
                    f,
                    "the parser is larger than usual, because its rules cannot share their ends."
                )?;
                if !rules.is_empty() {
                    write!(
                        f,
                        " they can with a conflict for these rules: `{}`",
                        rules.join("`, `")
                    )?;
                }
            }
            Self::UnsupportedRegexFlag { flag, pattern } => {
                write!(f, "unsupported regex flag `{flag}` in pattern `{pattern}`")?;
            }
            Self::SupertypeInlined { name } => {
                write!(
                    f,
                    "rule `{name}` is both a supertype and inlined. the supertype is ignored."
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "load")]
#[expect(
    clippy::too_many_arguments,
    reason = "all parameters are required for parser generation"
)]
pub fn generate_parser_in_directory<T, U, V>(
    repo_path: T,
    out_path: Option<U>,
    grammar_path: Option<V>,
    report_symbol_name: Option<&str>,
    js_runtime: Option<&str>,
    generate_parser: bool,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
) -> GenerateResult<()>
where
    T: Into<PathBuf>,
    U: Into<PathBuf>,
    V: Into<PathBuf>,
{
    generate_parser_in_directory_with_profile(
        repo_path,
        out_path,
        grammar_path,
        report_symbol_name,
        js_runtime,
        generate_parser,
        optimizations,
        diagnostics,
        None,
    )
}

#[cfg(feature = "load")]
#[expect(
    clippy::too_many_arguments,
    reason = "preserves the existing directory generation API"
)]
pub fn generate_parser_in_directory_with_profile<T, U, V>(
    repo_path: T,
    out_path: Option<U>,
    grammar_path: Option<V>,
    report_symbol_name: Option<&str>,
    js_runtime: Option<&str>,
    generate_parser: bool,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&GenerationProfile>,
) -> GenerateResult<()>
where
    T: Into<PathBuf>,
    U: Into<PathBuf>,
    V: Into<PathBuf>,
{
    if profile.is_some() && !generate_parser {
        return Err(RenderError::Profile("requires parser generation".into()).into());
    }
    if profile.is_some() && report_symbol_name.is_some() {
        return Err(RenderError::Profile("cannot be combined with a state report".into()).into());
    }
    let mut repo_path: PathBuf = repo_path.into();

    // Populate a new empty grammar directory.
    let grammar_path = if let Some(path) = grammar_path {
        let path_buf: PathBuf = path.into();
        if !path_buf
            .try_exists()
            .map_err(|e| GenerateError::GrammarPath(IoError::new(e, Some(&path_buf))))?
        {
            // A nonexistent path with an extension (i.e. tree-sitter-foo/grammar.json)
            // is a missing input file, not a directory to create.
            if path_buf.extension().is_some() {
                return Err(GenerateError::GrammarFileNotFound(path_buf));
            }
            fs::create_dir_all(&path_buf)
                .map_err(|e| GenerateError::IO(IoError::new(e, Some(path_buf.as_path()))))?;
            repo_path = path_buf;
            repo_path.join("grammar.js")
        } else {
            // Given an _explicit_ path to an input file, derive the repo root from the
            // conventional locations:
            //     - grammar.js sits inside <root>/
            //     - grammar.json sits inside <root>/src/
            let repo_root = match path_buf.extension() {
                Some(e) if e == "js" => path_buf.parent(),
                Some(e) if e == "json" => path_buf.parent().and_then(Path::parent),
                _ => None,
            };
            if let Some(root) = repo_root {
                repo_path = root.to_path_buf();
            }
            path_buf
        }
    } else {
        repo_path.join("grammar.js")
    };

    // Read the grammar file.
    let grammar_json = load_grammar_file(&grammar_path, js_runtime)?;

    let src_path = out_path.map_or_else(|| repo_path.join("src"), std::convert::Into::into);
    let header_path = src_path.join("tree_sitter");

    // Ensure that the output directory exists
    fs::create_dir_all(&src_path)
        .map_err(|e| GenerateError::IO(IoError::new(e, Some(src_path.as_path()))))?;

    if grammar_path.file_name().unwrap() != "grammar.json" {
        fs::write(src_path.join("grammar.json"), &grammar_json)
            .map_err(|e| GenerateError::IO(IoError::new(e, Some(src_path.as_path()))))?;
    }

    let input_grammar = parse_grammar(&grammar_json, diagnostics)?;

    if !generate_parser {
        let node_types_json =
            with_shared_tails(input_grammar, diagnostics, generate_node_types_for_grammar)?;
        write_file(&src_path.join("node-types.json"), node_types_json)?;
        return Ok(());
    }

    let semantic_version = read_grammar_version(&repo_path)?;

    if let Some(profile) = profile {
        let mut baseline_diagnostics = Vec::new();
        let baseline_grammar = parse_grammar(&grammar_json, &mut baseline_diagnostics)?;
        let baseline = generate_parser_for_grammar_with_opts(
            baseline_grammar,
            semantic_version
                .as_ref()
                .map(|v| (v.major as u8, v.minor as u8, v.patch as u8)),
            None,
            optimizations,
            &mut baseline_diagnostics,
            None,
        )?;
        if parser_fingerprint(&baseline.c_code) != profile.fingerprint {
            return Err(GenerateError::ProfileMismatch);
        }
    }

    // Generate the parser and related files.
    let GeneratedParser {
        c_code,
        node_types_json,
    } = generate_parser_for_grammar_with_opts(
        input_grammar,
        semantic_version.map(|v| (v.major as u8, v.minor as u8, v.patch as u8)),
        report_symbol_name,
        optimizations,
        diagnostics,
        profile,
    )?;

    write_file(&src_path.join("parser.c"), c_code)?;
    write_file(&src_path.join("node-types.json"), node_types_json)?;
    fs::create_dir_all(&header_path)
        .map_err(|e| GenerateError::IO(IoError::new(e, Some(header_path.as_path()))))?;
    write_file(&header_path.join("alloc.h"), ALLOC_HEADER)?;
    write_file(&header_path.join("array.h"), ARRAY_HEADER)?;
    write_file(&header_path.join("parser.h"), PARSER_HEADER)?;

    Ok(())
}

pub fn generate_parser_for_grammar(
    grammar_json: &str,
    semantic_version: Option<(u8, u8, u8)>,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
) -> GenerateResult<(String, String)> {
    let input_grammar = parse_grammar(grammar_json, diagnostics)?;
    let name = input_grammar.pool.resolve(input_grammar.name).to_string();
    let parser = generate_parser_for_grammar_with_opts(
        input_grammar,
        semantic_version,
        None,
        optimizations,
        diagnostics,
        None,
    )?;
    Ok((name, parser.c_code))
}

fn prepare_node_types_grammar(
    input_grammar: InputGrammar,
    tail_sharing: TailSharing,
    diagnostics: &mut Vec<Diagnostic>,
) -> GenerateResult<PreparedOutput> {
    let name_roles = input_grammar.name_roles.clone();
    let prepared = prepare_grammar(input_grammar, tail_sharing, diagnostics)?;
    if let Some(roles) = &name_roles {
        roles
            .validate_use_rules(&prepared)
            .map_err(RenderError::NameRoles)?;
    }
    let PreparedGrammar {
        syntax_grammar,
        lexical_grammar,
        mut inlines,
        default_aliases,
        str_pool,
    } = prepared;
    let variable_info = node_types::get_variable_info(
        &syntax_grammar,
        &inlines,
        &lexical_grammar,
        &default_aliases,
        &str_pool,
    )?;

    inlines.discard_fully_inlined();

    Ok(PreparedOutput {
        name_roles,
        syntax_grammar,
        lexical_grammar,
        inlines,
        simple_aliases: default_aliases,
        variable_info,
        str_pool,
    })
}

fn generate_parser_for_grammar_with_opts(
    input_grammar: InputGrammar,
    semantic_version: Option<(u8, u8, u8)>,
    report_symbol_name: Option<&str>,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&GenerationProfile>,
) -> GenerateResult<GeneratedParser> {
    with_shared_tails(
        input_grammar,
        diagnostics,
        |grammar, tail_sharing, diagnostics| {
            generate_parser_with_tail_sharing(
                grammar,
                tail_sharing,
                semantic_version,
                report_symbol_name,
                optimizations,
                diagnostics,
                profile,
            )
        },
    )
}

/// Generate with hidden rules for shared tails, or without them if building the tables fails.
///
/// A hidden rule can split a declared conflict into one that the grammar does not declare, and errors
/// must show the productions of the grammar.
fn with_shared_tails<T>(
    input_grammar: InputGrammar,
    diagnostics: &mut Vec<Diagnostic>,
    generate: impl Fn(InputGrammar, TailSharing, &mut Vec<Diagnostic>) -> GenerateResult<T>,
) -> GenerateResult<T> {
    let mut shared_diagnostics = Vec::new();
    let result = generate(
        input_grammar.clone(),
        TailSharing::Enabled,
        &mut shared_diagnostics,
    );
    if let Err(GenerateError::BuildTables(error)) = &result {
        let unshared = generate(input_grammar, TailSharing::Disabled, diagnostics)?;
        // The rest of the error shows productions that the grammar does not contain.
        let rules = error.undeclared_conflict().to_vec();
        if !rules.is_empty() {
            // Only sharing can need a declared conflict, so this build cannot tell that it is unnecessary.
            diagnostics.retain(|entry| !matches!(entry, Diagnostic::UnnecessaryConflicts(_)));
        }
        diagnostics.push(Diagnostic::UnsharedTails { rules });
        return Ok(unshared);
    }
    diagnostics.append(&mut shared_diagnostics);
    result
}

#[cfg(feature = "load")]
fn generate_node_types_for_grammar(
    input_grammar: InputGrammar,
    tail_sharing: TailSharing,
    diagnostics: &mut Vec<Diagnostic>,
) -> GenerateResult<String> {
    let prepared = prepare_node_types_grammar(input_grammar, tail_sharing, diagnostics)?;
    let surviving_productions = build_tables::surviving_productions(
        &prepared.syntax_grammar,
        &prepared.lexical_grammar,
        &prepared.variable_info,
        &prepared.inlines,
        &prepared.str_pool,
        diagnostics,
    )?;
    Ok(node_types::generate_node_types_json(
        &prepared.syntax_grammar,
        &prepared.inlines,
        &prepared.lexical_grammar,
        &prepared.simple_aliases,
        &prepared.variable_info,
        &prepared.str_pool,
        &surviving_productions,
    )?)
}

fn generate_parser_with_tail_sharing(
    input_grammar: InputGrammar,
    tail_sharing: TailSharing,
    semantic_version: Option<(u8, u8, u8)>,
    report_symbol_name: Option<&str>,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&GenerationProfile>,
) -> GenerateResult<GeneratedParser> {
    let grammar_name = input_grammar.name;
    let PreparedOutput {
        name_roles,
        syntax_grammar,
        lexical_grammar,
        inlines,
        simple_aliases,
        variable_info,
        str_pool,
    } = prepare_node_types_grammar(input_grammar, tail_sharing, diagnostics)?;
    let supertype_symbol_map =
        node_types::get_supertype_symbol_map(&syntax_grammar, &simple_aliases, &variable_info);
    let tables = build_tables(
        &syntax_grammar,
        &lexical_grammar,
        &simple_aliases,
        &variable_info,
        &inlines,
        &str_pool,
        name_roles.as_ref(),
        report_symbol_name,
        optimizations,
        diagnostics,
    )?;
    #[cfg(feature = "load")]
    let node_types_json = node_types::generate_node_types_json(
        &syntax_grammar,
        &inlines,
        &lexical_grammar,
        &simple_aliases,
        &variable_info,
        &str_pool,
        &tables.surviving_productions,
    )?;
    let c_code = render_c_code(
        grammar_name,
        name_roles,
        tables,
        syntax_grammar,
        lexical_grammar,
        simple_aliases,
        str_pool,
        semantic_version,
        supertype_symbol_map,
        profile,
    )?;
    Ok(GeneratedParser {
        c_code,
        #[cfg(feature = "load")]
        node_types_json,
    })
}

/// This will read the `tree-sitter.json` config file and attempt to extract the version.
///
/// If the file is not found in the current directory or any of its parent directories, this will
/// return `None` to maintain backwards compatibility. If the file is found but the version cannot
/// be parsed as semver, this will return an error.
#[cfg(feature = "load")]
fn read_grammar_version(repo_path: &Path) -> Result<Option<Version>, ParseVersionError> {
    #[derive(Deserialize)]
    struct TreeSitterJson {
        metadata: Metadata,
    }

    #[derive(Deserialize)]
    struct Metadata {
        version: String,
    }

    let filename = "tree-sitter.json";
    let mut path = repo_path.join(filename);

    loop {
        let json = path
            .exists()
            .then(|| {
                let contents = fs::read_to_string(path.as_path())
                    .map_err(|e| ParseVersionError::IO(IoError::new(e, Some(path.as_path()))))?;
                serde_json::from_str::<TreeSitterJson>(&contents).map_err(|e| {
                    ParseVersionError::JSON(format!("Failed to parse `{}` -- {e}", path.display()))
                })
            })
            .transpose()?;
        if let Some(json) = json {
            return Version::parse(&json.metadata.version)
                .map_err(|e| {
                    ParseVersionError::Version(format!(
                        "Failed to parse `{}` version as semver -- {e}",
                        path.display()
                    ))
                })
                .map(Some);
        }
        path.pop(); // filename
        if !path.pop() {
            return Ok(None);
        }
        path.push(filename);
    }
}

#[cfg(feature = "load")]
pub fn load_grammar_file(
    grammar_path: &Path,
    js_runtime: Option<&str>,
) -> LoadGrammarFileResult<String> {
    if grammar_path.is_dir() {
        Err(LoadGrammarError::InvalidPath)?;
    }
    match grammar_path.extension().and_then(|e| e.to_str()) {
        Some("js") => Ok(load_js_grammar_file(grammar_path, js_runtime)?),
        Some("json") => Ok(fs::read_to_string(grammar_path)
            .map_err(|e| LoadGrammarError::IO(IoError::new(e, Some(grammar_path))))?),
        _ => Err(LoadGrammarError::FileExtension(grammar_path.to_owned()))?,
    }
}

#[cfg(feature = "load")]
fn load_js_grammar_file(grammar_path: &Path, js_runtime: Option<&str>) -> JSResult<String> {
    let grammar_path = dunce::canonicalize(grammar_path)
        .map_err(|e| JSError::IO(IoError::new(e, Some(grammar_path))))?;

    #[cfg(feature = "qjs-rt")]
    if js_runtime == Some("native") {
        return quickjs::execute_native_runtime(&grammar_path);
    }

    // The "file:///" prefix is incompatible with the quickjs runtime, but is required
    // for node and bun
    #[cfg(windows)]
    let grammar_path = PathBuf::from(format!("file:///{}", grammar_path.display()));

    let js_runtime = js_runtime.unwrap_or("node");

    let mut js_command = Command::new(js_runtime);
    match js_runtime {
        "node" => {
            js_command.args(["--input-type=module", "-"]);
        }
        "bun" => {
            js_command.arg("-");
        }
        "deno" => {
            js_command.args(["run", "--allow-all", "-"]);
        }
        _ => {}
    }

    let mut js_process = js_command
        .env("TREE_SITTER_GRAMMAR_PATH", grammar_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| JSError::JSRuntimeSpawn {
            runtime: js_runtime.to_string(),
            error: e.to_string(),
        })?;

    let mut js_stdin = js_process
        .stdin
        .take()
        .ok_or_else(|| JSError::JSRuntimeStdin {
            runtime: js_runtime.to_string(),
        })?;

    let cli_version = Version::parse(env!("CARGO_PKG_VERSION"))?;
    write!(
        js_stdin,
        "globalThis.TREE_SITTER_CLI_VERSION_MAJOR = {};
         globalThis.TREE_SITTER_CLI_VERSION_MINOR = {};
         globalThis.TREE_SITTER_CLI_VERSION_PATCH = {};",
        cli_version.major, cli_version.minor, cli_version.patch,
    )
    .map_err(|e| JSError::JSRuntimeWrite {
        runtime: js_runtime.to_string(),
        item: "tree-sitter version".to_string(),
        error: e.to_string(),
    })?;
    js_stdin
        .write(include_bytes!("./dsl.js"))
        .map_err(|e| JSError::JSRuntimeWrite {
            runtime: js_runtime.to_string(),
            item: "grammar dsl".to_string(),
            error: e.to_string(),
        })?;
    drop(js_stdin);

    let output = js_process
        .wait_with_output()
        .map_err(|e| JSError::JSRuntimeRead {
            runtime: js_runtime.to_string(),
            error: e.to_string(),
        })?;
    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8(output.stdout).map_err(|e| JSError::JSRuntimeUtf8 {
                runtime: js_runtime.to_string(),
                error: e.to_string(),
            })?;

            let mut grammar_json = &stdout[..];

            if let Some(pos) = stdout.rfind('\n') {
                // If there's a newline, split the last line from the rest of the output
                let node_output = &stdout[..pos];
                grammar_json = &stdout[pos + 1..];

                let mut stdout = std::io::stdout().lock();
                stdout
                    .write_all(node_output.as_bytes())
                    .map_err(|e| JSError::IO(IoError::new(e, None)))?;
                stdout
                    .write_all(b"\n")
                    .map_err(|e| JSError::IO(IoError::new(e, None)))?;
                stdout
                    .flush()
                    .map_err(|e| JSError::IO(IoError::new(e, None)))?;
            }

            Ok(serde_json::to_string_pretty(&serde_json::from_str::<
                serde_json::Value,
            >(grammar_json)?)?)
        }
        Some(code) => Err(JSError::JSRuntimeExit {
            runtime: js_runtime.to_string(),
            code,
        }),
        None => Err(JSError::JSRuntimeExit {
            runtime: js_runtime.to_string(),
            code: -1,
        }),
    }
}

#[cfg(feature = "load")]
pub fn write_file(path: &Path, body: impl AsRef<[u8]>) -> GenerateResult<()> {
    fs::write(path, body).map_err(|e| GenerateError::IO(IoError::new(e, Some(path))))
}

#[cfg(test)]
mod tests {
    use super::{LANGUAGE_VERSION, PARSER_HEADER};
    #[test]
    fn test_language_versions_are_in_sync() {
        let api_h = include_str!("../../../lib/include/tree_sitter/api.h");
        let api_language_version = api_h
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("#define TREE_SITTER_LANGUAGE_VERSION 0x")
                    .and_then(|v| usize::from_str_radix(v, 16).ok())
            })
            .expect("Failed to find TREE_SITTER_LANGUAGE_VERSION definition in api.h");
        assert_eq!(LANGUAGE_VERSION, api_language_version);
    }

    #[test]
    fn test_parser_header_in_sync() {
        let parser_h = include_str!("../../../lib/src/parser.h");
        assert!(
            parser_h == PARSER_HEADER,
            "parser.h.inc is out of sync with lib/src/parser.h. Run: cp lib/src/parser.h crates/generate/src/parser.h.inc"
        );
    }
}

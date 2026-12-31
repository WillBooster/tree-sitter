use std::{
    cell::Cell,
    collections::HashMap,
    ops::ControlFlow,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{self, Duration},
};

use tree_sitter::{
    Decode, IncludedRangesError, LANGUAGE_VERSION, LanguageError, LogType,
    MIN_COMPATIBLE_LANGUAGE_VERSION, ParseOptions, ParseState, Parser, Point, Range, Tree,
};
use tree_sitter_generate::load_grammar_file;

use super::helpers::{
    allocations,
    fixtures::{GRAMMARS_DIR, get_language, get_test_language, get_test_language_with_header},
};
use crate::tests::{
    generate_parser,
    helpers::fixtures::{fixtures_dir, get_test_fixture_language},
};

#[test]
fn test_parsing_with_wide_action_offsets() {
    for token_count in [185, 275] {
        let grammar = build_aliased_conflict_grammar(120, token_count);
        let (name, code) = generate_parser(&grammar).unwrap();
        assert!(code.contains("TS_LANGUAGE_FLAG_WIDE_ACTIONS"));
        let language = get_test_language(&name, &code, None);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let last = token_count - 1;
        let input = char::from_u32(0x10000 + last as u32).unwrap().to_string();
        let tree = parser.parse(&input).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        let branch = root.named_child(0).unwrap();
        let branch_number = branch.kind().strip_prefix('b').unwrap();
        let leaf = branch.named_child(0).unwrap();
        assert_eq!(leaf.kind(), format!("a_{last}_{branch_number}"));
        assert_eq!(leaf.byte_range(), 0..input.len());
    }
}

fn build_aliased_conflict_grammar(branch_count: usize, token_count: usize) -> String {
    let branch_names = (0..branch_count)
        .map(|j| format!("b{j}"))
        .collect::<Vec<_>>();
    let mut rules = serde_json::Map::new();
    rules.insert(
        "source_file".into(),
        serde_json::json!({
            "type": "CHOICE",
            "members": branch_names.iter().map(|name| serde_json::json!({"type": "SYMBOL", "name": name})).collect::<Vec<_>>(),
        }),
    );
    for (j, name) in branch_names.iter().enumerate() {
        let members = (0..token_count)
            .map(|k| {
                let ch = char::from_u32(0x10000 + k as u32).unwrap().to_string();
                // Each branch needs distinct reductions, but only the parsed token needs unique aliases.
                let alias = if k + 1 == token_count {
                    format!("a_{k}_{j}")
                } else {
                    format!("a_{}", k + j)
                };
                serde_json::json!({
                    "type": "ALIAS",
                    "content": {"type": "STRING", "value": ch},
                    "named": true,
                    "value": alias,
                })
            })
            .collect::<Vec<_>>();
        rules.insert(
            name.clone(),
            serde_json::json!({
                "type": "PREC_DYNAMIC", "value": 1,
                "content": {"type": "CHOICE", "members": members}
            }),
        );
    }
    serde_json::json!({
        "name": format!("offset_limits_{token_count}"),
        "extras": [],
        "conflicts": [branch_names],
        "rules": rules,
    })
    .to_string()
}

#[test]
fn test_reserved_named_tokens_shared_with_inline_rules() {
    let mut languages = HashMap::new();
    let grammar = r"
        module.exports = grammar({
            name: 'reserved_shared_token',
            word: $ => $.identifier,
            reserved: { words: $ => [$.keyword] },
            rules: {
                source_file: $ => seq(reserved('words', TOKEN('if')), $.identifier),
                keyword: _ => TOKEN('if'),
                identifier: _ => /[a-z]+/,
            },
        });
    ";
    let directory = tempfile::Builder::new()
        .prefix("reserved-shared-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let path = directory.path().join("grammar.js");
    for wrapper in ["token", "token.immediate", "token.nonkeyword"] {
        for keyword in [
            "keyword: _ => TOKEN('if')",
            "keyword: $ => $.shared, shared: _ => TOKEN('if')",
            "keyword: $ => $.first, first: $ => $.second, second: $ => $.shared, shared: _ => TOKEN('if')",
        ] {
            std::fs::write(
                &path,
                grammar
                    .replace("keyword: _ => TOKEN('if')", keyword)
                    .replace("TOKEN", wrapper),
            )
            .unwrap();
            let json = load_grammar_file(&path, None).unwrap();
            for mut parser in parsers_for_variant(&mut languages, &json) {
                let source = "if name";
                let tree = parser.parse(source).unwrap();
                let root = tree.root_node();
                assert!(!root.has_error(), "{wrapper}: {}", root.to_sexp());
                assert_eq!(root.to_sexp(), "(source_file (identifier))");
                assert_eq!(root.byte_range(), 0..source.len());
                assert_eq!(root.named_child(0).unwrap().byte_range(), 3..7);
                let reserved = parser.parse("if if").unwrap();
                assert!(
                    reserved.root_node().has_error(),
                    "{wrapper}: {}",
                    reserved.root_node().to_sexp()
                );
            }
        }
    }
    for (keyword, expected_error) in [
        (
            "keyword: _ => seq('if', 'then')",
            "Reserved word 'keyword' must be a token",
        ),
        (
            "keyword: $ => $.shared, shared: _ => seq('if', 'then')",
            "Reserved word 'keyword' must be a token",
        ),
        (
            "keyword: $ => $.keyword",
            "Reserved word 'keyword' must be a token",
        ),
        (
            "keyword: $ => $.shared, shared: $ => $.keyword",
            "Grammar contains an indirectly recursive rule",
        ),
    ] {
        let invalid = grammar
            .replace("keyword: _ => TOKEN('if')", keyword)
            .replace("TOKEN", "token");
        std::fs::write(&path, invalid).unwrap();
        let json = load_grammar_file(&path, None).unwrap();
        let error = generate_parser(&json).unwrap_err().to_string();
        assert!(error.contains(expected_error), "{keyword}: {error}");
    }
}

#[test]
fn test_identifier_only_grammar_compiles_without_c_warnings() {
    let grammar = serde_json::json!({
        "name": "identifier_without_keywords",
        "word": "identifier",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "source_file": {"type": "SYMBOL", "name": "identifier"},
            "identifier": {"type": "PATTERN", "value": "[a-z]+"}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("empty-keywords-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let path = directory.path();
    std::fs::create_dir(path.join("tree_sitter")).unwrap();
    std::fs::write(path.join("parser.c"), code).unwrap();
    std::fs::write(
        path.join("strict_parser.c"),
        "#if defined(_MSC_VER)\n#pragma warning(error: 4100 4102)\n#else\n#pragma GCC diagnostic error \"-Wunused-label\"\n#endif\n#include \"parser.c\"\n",
    )
    .unwrap();
    std::fs::write(
        path.join("tree_sitter/parser.h"),
        tree_sitter::PARSER_HEADER,
    )
    .unwrap();
    let mut config = tree_sitter_loader::CompileConfig::new(path, None, None);
    config.name = name;
    config.parser_path = path.join("strict_parser.c");
    let loader = tree_sitter_loader::Loader::with_parser_lib_path(path.to_path_buf());
    let language = loader.load_language_at_path_with_name(config).unwrap();
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let source = " identifier ";
    let tree = parser.parse(source).unwrap();
    assert!(!tree.root_node().has_error());
    assert_eq!(tree.root_node().to_sexp(), "(source_file (identifier))");
    assert_eq!(tree.root_node().named_child(0).unwrap().byte_range(), 1..11);
}

#[test]
fn test_lexer_character_partitions_preserve_token_start_tags() {
    let grammar = serde_json::json!({
        "name": "partitioned_token_starts",
        "extras": [{"type": "STRING", "value": "a"}],
        "rules": {
            "program": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "preferred"},
                {"type": "SYMBOL", "name": "alternative"}
            ]},
            "preferred": {"type": "PATTERN", "value": "[bc]"},
            "alternative": {"type": "PATTERN", "value": "ab|c"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for (source, expected, range) in [
            ("c", "preferred", 0..1),
            ("ac", "preferred", 1..2),
            ("ab", "alternative", 0..2),
        ] {
            assert_first_named_token(&mut parser, source, expected, range);
        }
    }
}

#[test]
fn test_lexer_preserves_lower_precedence_comment_continuations() {
    let path = fixtures_dir().join("test_grammars/lower_precedence_comment/grammar.js");
    let grammar = load_grammar_file(&path, None).unwrap();
    for mut parser in parsers_for_grammar(&grammar) {
        let prefix = "a { x: red";
        for ending in [" // note\n", ";", " // other\n"] {
            let source = format!("{prefix}{ending} }}\n");
            let tree = parser.parse(&source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error(), "{}", root.to_sexp());
            let mut cursor = root.walk();
            let comment = root
                .named_children(&mut cursor)
                .find(|node| node.kind() == "comment");
            if ending == ";" {
                assert!(comment.is_none());
            } else {
                let comment = comment.unwrap();
                assert!(comment.is_extra());
                assert_eq!(comment.utf8_text(source.as_bytes()).unwrap(), ending.trim());
                assert_eq!(comment.start_byte(), prefix.len() + 1);
                assert_eq!(comment.end_byte(), prefix.len() + ending.len() - 1);
            }
        }
    }
}

#[test]
fn test_lexer_preserves_lower_precedence_separator_continuations() {
    let mut languages = HashMap::new();
    for extra in [
        serde_json::json!({"type": "STRING", "value": "//x"}),
        serde_json::json!({"type": "PATTERN", "value": "//x"}),
    ] {
        let grammar = serde_json::json!({
            "name": "separator_continuations",
            "extras": [{"type": "PATTERN", "value": "\\s"}, extra],
            "rules": {
                "source": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "slash"},
                    {"type": "SYMBOL", "name": "identifier"}
                ]}},
                "slash": {"type": "TOKEN", "content": {"type": "PREC", "value": 1,
                    "content": {"type": "SEQ", "members": [
                        {"type": "STRING", "value": "/"},
                        {"type": "CHOICE", "members": [
                            {"type": "STRING", "value": "/y"},
                            {"type": "BLANK"}
                        ]}
                    ]}
                }},
                "identifier": {"type": "STRING", "value": "z"}
            }
        });
        for mut parser in parsers_for_variant(&mut languages, &grammar.to_string()) {
            for prefix in ["//x ", "/ ", "//x //x ", ""] {
                let tree = parser.parse(format!("{prefix}z")).unwrap();
                let root = tree.root_node();
                assert!(!root.has_error(), "{}", root.to_sexp());
                let identifier = root
                    .named_child(root.named_child_count() as u32 - 1)
                    .unwrap();
                assert_eq!(identifier.kind(), "identifier");
                assert_eq!(identifier.byte_range(), prefix.len()..prefix.len() + 1);
                assert_eq!(root.named_child_count(), if prefix == "/ " { 2 } else { 1 });
            }
        }
    }
}

#[test]
fn test_lexer_preserves_precedence_before_speculative_continuations() {
    let path = fixtures_dir().join("test_grammars/lexical_precedence_continuations/grammar.js");
    let grammar = load_grammar_file(&path, None).unwrap();
    for mut parser in parsers_for_grammar(&grammar) {
        for quote in ['"', '\''] {
            for gap in [" ", "\t", "\r\n", "\u{a0}", "\u{2028}", " text ", ""] {
                let source = format!("{quote}{gap}&amp;{quote}; following");
                let source = source.as_bytes();
                let tree = parser.parse(source).unwrap();
                let root = tree.root_node();
                assert!(!root.has_error(), "{}", root.to_sexp());
                let string = root.named_child(0).unwrap();
                let entity_index = usize::from(!gap.is_empty());
                assert_eq!(string.named_child_count(), entity_index + 1);
                if !gap.is_empty() {
                    let fragment = string.named_child(0).unwrap();
                    assert_eq!(fragment.utf8_text(source).unwrap(), gap);
                    assert_eq!(fragment.byte_range(), 1..1 + gap.len());
                }
                let entity = string
                    .named_child(entity_index.try_into().unwrap())
                    .unwrap();
                assert_eq!(entity.kind(), "entity");
                assert_eq!(entity.utf8_text(source).unwrap(), "&amp;");
                assert_eq!(entity.byte_range(), 1 + gap.len()..6 + gap.len());
                assert_eq!(
                    root.named_child(1).unwrap().utf8_text(source).unwrap(),
                    "following"
                );
            }
        }
    }
}

#[test]
fn test_lexer_minimization_preserves_distinct_eof_tokens() {
    let grammar = serde_json::json!({
        "name": "distinct_eof_tokens",
        "extras": [{"type": "STRING", "value": "a"}],
        "rules": {
            "program": {"type": "CHOICE", "members": [
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "x"},
                    {"type": "CHOICE", "members": [
                        {"type": "SYMBOL", "name": "long"},
                        {"type": "SYMBOL", "name": "ta"}
                    ]}
                ]},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "y"},
                    {"type": "CHOICE", "members": [
                        {"type": "SYMBOL", "name": "long"},
                        {"type": "SYMBOL", "name": "tb"}
                    ]}
                ]}
            ]},
            "long": {"type": "STRING", "value": "a\0"},
            "ta": {"type": "PATTERN", "value": r"\x00"},
            "tb": {"type": "STRING", "value": "\0"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for (source, expected, range) in [
            ("xa", "ta", 2..2),
            ("ya", "tb", 2..2),
            ("xa\0", "long", 1..3),
            ("ya\0", "long", 1..3),
        ] {
            assert_first_named_token(&mut parser, source, expected, range);
        }
    }
}

#[test]
fn test_standalone_nul_eof_does_not_complete_a_physical_nul_suffix() {
    let grammar = serde_json::json!({
        "name": "mixed_nul_termination",
        "extras": [{"type": "STRING", "value": "a"}],
        "rules": {
            "program": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "long"},
                {"type": "SYMBOL", "name": "terminator"}
            ]},
            "long": {"type": "STRING", "value": "a\0"},
            "terminator": {"type": "STRING", "value": "\0"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for (source, expected, range) in [
            ("a", "terminator", 1..1),
            ("a\0", "long", 0..2),
            ("\0", "terminator", 0..1),
        ] {
            assert_first_named_token(&mut parser, source, expected, range);
        }
    }
}

#[test]
fn test_tokens_preserve_ranges_when_separators_overlap_token_prefixes() {
    let mut languages = HashMap::new();
    for (fixture, source, tokens, has_error) in [
        (
            "separator_prefix_ranges",
            "   error make {}",
            vec!["error", "make", "{", "}"],
            false,
        ),
        (
            "separator_prefix_ranges",
            "\t\nerror\tmake\n{}",
            vec!["error", "make", "{", "}"],
            false,
        ),
        (
            "separator_prefix_ranges",
            "\u{2003}error make {}",
            vec!["error", "make", "{", "}"],
            false,
        ),
        (
            "separator_newline_ranges",
            "\n\n;\n\n\n",
            vec![";", "\n"],
            false,
        ),
        ("separator_precedence_ranges", "aad", vec!["a"], true),
    ] {
        let path = fixtures_dir().join("test_grammars").join(fixture);
        let grammar = load_grammar_file(&path.join("grammar.js"), None).unwrap();
        for mut parser in parsers_for_variant(&mut languages, &grammar) {
            for encoding in ["utf8", "utf16le", "utf16be"] {
                let tree = match encoding {
                    "utf16le" => parser
                        .parse_utf16_le(source.encode_utf16().map(u16::to_le).collect::<Vec<_>>()),
                    "utf16be" => parser
                        .parse_utf16_be(source.encode_utf16().map(u16::to_be).collect::<Vec<_>>()),
                    _ => parser.parse(source),
                }
                .unwrap();
                assert_eq!(
                    tree.root_node().has_error(),
                    has_error,
                    "{fixture}: {}",
                    tree.root_node().to_sexp()
                );
                let mut offset = usize::from(fixture == "separator_precedence_ranges");
                for token in &tokens {
                    let start = if *token == "\n" {
                        source.rfind(token).unwrap()
                    } else {
                        offset + source[offset..].find(token).unwrap()
                    };
                    let end = start + token.len();
                    let range = if encoding == "utf8" {
                        start..end
                    } else {
                        source[..start].encode_utf16().count() * 2
                            ..source[..end].encode_utf16().count() * 2
                    };
                    let node = tree
                        .root_node()
                        .descendant_for_byte_range(range.start, range.end)
                        .unwrap();
                    assert_eq!(node.kind(), *token, "{fixture}");
                    assert_eq!(node.byte_range(), range, "{fixture}: {token:?}");
                    if *token == "\n" {
                        assert_eq!(node.start_position(), Point::new(4, 0));
                        assert_eq!(node.end_position(), Point::new(5, 0));
                    }
                    offset = end;
                }
            }
        }
    }
}

#[test]
fn test_explicit_comments_can_precede_an_immediate_newline() {
    let grammar = serde_json::json!({
        "name": "explicit_comment_newline",
        "extras": [
            {"type": "PATTERN", "value": "\\s"},
            {"type": "SYMBOL", "name": "comment"}
        ],
        "rules": {
            "source": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "l"},
                {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "comment"}},
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "\n"}}
            ]},
            "comment": {"type": "PATTERN", "value": "#[^#]*#"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for source in [
            "l\n",
            "l#comment#\n",
            "l#first##second#\n",
            "l#multi\nline#\n",
        ] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error(), "{}", root.to_sexp());
            assert_eq!(root.end_byte(), source.len());
            for comment in root.named_children(&mut root.walk()) {
                assert_eq!(comment.kind(), "comment");
                assert!(!comment.is_extra());
            }
        }
        assert!(
            parser
                .parse("l#comment# \n")
                .unwrap()
                .root_node()
                .has_error()
        );
    }
}

#[test]
fn test_immediate_token_recovery_with_ambiguous_error_paths() {
    let grammar = serde_json::json!({
        "name": "immediate_error_recovery",
        "extras": [{"type": "PATTERN", "value": "\\s+"}],
        "conflicts": [["first", "second"]],
        "rules": {
            "source": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "first"},
                {"type": "SYMBOL", "name": "second"},
                {"type": "SYMBOL", "name": "immediate"}
            ]}},
            "first": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "x"}, {"type": "STRING", "value": ";"}
            ]},
            "second": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "x"}, {"type": "STRING", "value": ";"}
            ]},
            "immediate": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "y"},
                {"type": "REPEAT", "content": {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "z"}}},
                {"type": "STRING", "value": ";"}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for source in [
            "x @ ;",
            "x ; @@ y z @ ; x @ x @ ;",
            "y zz @ z; \u{1} x \u{2}",
        ] {
            let tree = parser.parse(source).unwrap();
            assert!(tree.root_node().has_error());
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

fn parsers_for_grammar(grammar: &str) -> impl Iterator<Item = Parser> {
    let (name, code) = generate_parser(grammar).unwrap();
    parsers_for_languages(compile_languages(&name, &code))
}

fn parsers_for_variant(
    languages: &mut HashMap<String, Vec<tree_sitter::Language>>,
    grammar: &str,
) -> impl Iterator<Item = Parser> {
    let (name, code) = generate_parser(grammar).unwrap();
    let compiled = languages
        .entry(code)
        .or_insert_with_key(|code| compile_languages(&name, code));
    parsers_for_languages(compiled.iter().cloned())
}

fn compile_languages(name: &str, code: &str) -> Vec<tree_sitter::Language> {
    vec![
        get_test_language_with_header(name, code, tree_sitter_generate::PARSER_HEADER),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm(name, code),
    ]
}

fn parsers_for_languages(
    languages: impl IntoIterator<Item = tree_sitter::Language>,
) -> impl Iterator<Item = Parser> {
    languages
        .into_iter()
        .map(|language| parser_for_language(&language))
}

fn parser_for_language(language: &tree_sitter::Language) -> Parser {
    let mut parser = Parser::new();
    #[cfg(feature = "wasm")]
    if language.is_wasm() {
        parser
            .set_wasm_store(tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap())
            .unwrap();
    }
    parser.set_language(language).unwrap();
    parser
}

fn assert_first_named_token(
    parser: &mut Parser,
    source: &str,
    expected: &str,
    range: std::ops::Range<usize>,
) {
    let tree = parser.parse(source).unwrap();
    assert!(
        !tree.root_node().has_error(),
        "{source:?}: {}",
        tree.root_node().to_sexp()
    );
    let token = tree.root_node().named_child(0).unwrap();
    assert_eq!(token.kind(), expected, "{source:?}");
    assert_eq!(token.byte_range(), range, "{source:?}");
}

#[test]
fn test_partial_reduction_precedence_is_independent_of_rule_order() {
    let mut languages = HashMap::new();
    let orders = [
        ["lower", "unrelated", "preferred"],
        ["lower", "preferred", "unrelated"],
        ["unrelated", "lower", "preferred"],
        ["unrelated", "preferred", "lower"],
        ["preferred", "lower", "unrelated"],
        ["preferred", "unrelated", "lower"],
    ];
    for mode in 0..4 {
        for (index, order) in orders.iter().enumerate() {
            let mut rules = serde_json::Map::new();
            rules.insert("source".into(), serde_json::json!({
                "type": "CHOICE", "members": [
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "lower"}, {"type": "STRING", "value": "x"}, {"type": "STRING", "value": "b"}]},
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "unrelated"}, {"type": "STRING", "value": "x"}, {"type": "STRING", "value": "c"}]},
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "preferred"}, {"type": "STRING", "value": "x"}, {"type": "STRING", "value": "a"}]}
                ]
            }));
            for name in order {
                let terminal = serde_json::json!({"type": "STRING", "value": "z"});
                rules.insert((*name).into(), if mode > 0 && *name != "unrelated" {
                    serde_json::json!({"type": "PREC", "value": if mode >= 2 { "shared" } else if *name == "lower" { "low" } else { "high" }, "content": terminal})
                } else {
                    terminal
                });
            }
            let mut grammar = serde_json::json!({
                "name": "partial_reduction_precedence",
                "rules": rules,
                "precedences": [match mode {
                    0 => serde_json::json!([{"type": "SYMBOL", "name": "preferred"}, {"type": "SYMBOL", "name": "lower"}]),
                    1 => serde_json::json!([{"type": "STRING", "value": "high"}, {"type": "STRING", "value": "low"}]),
                    2 => serde_json::json!([{"type": "STRING", "value": "shared"}, {"type": "SYMBOL", "name": "preferred"}, {"type": "SYMBOL", "name": "lower"}]),
                    _ => serde_json::json!([{"type": "STRING", "value": "shared"}, {"type": "SYMBOL", "name": "lower"}]),
                }],
                "conflicts": [["preferred", "unrelated"]]
            });
            // Compare generated C under a common name, but give each distinct library its own loader path.
            let (_, code) = generate_parser(&grammar.to_string()).unwrap();
            let language = languages.entry(code).or_insert_with(|| {
                grammar["name"] = format!("partial_reduction_precedence_{mode}_{index}").into();
                let (name, code) = generate_parser(&grammar.to_string()).unwrap();
                get_test_language(&name, &code, None)
            });
            let mut parser = Parser::new();
            parser.set_language(language).unwrap();
            for source in ["zxa", "zxc"] {
                let tree = parser.parse(source).unwrap();
                assert!(!tree.root_node().has_error(), "{mode}: {order:?}: {source}");
            }
            let tree = parser.parse("zxb").unwrap();
            assert!(tree.root_node().has_error(), "{mode}: {order:?}: zxb");
        }
    }
}

#[test]
fn test_named_reduction_precedence_with_a_shared_rule_symbol() {
    for shared_first in [false, true] {
        for reverse in [false, true] {
            let mut members = ["higher", "lower"].map(|name| serde_json::json!({
                "type": "PREC", "value": name,
                "content": {"type": "ALIAS", "named": true, "value": name, "content": {"type": "STRING", "value": "z"}}
            }));
            if reverse {
                members.reverse();
            }
            let shared = serde_json::json!({"type": "SYMBOL", "name": "a"});
            let higher = serde_json::json!({"type": "STRING", "value": "higher"});
            let lower = serde_json::json!({"type": "STRING", "value": "lower"});
            let grammar = serde_json::json!({
                "name": format!("shared_rule_precedence_{shared_first}_{reverse}"),
                "rules": {
                    "source": {"type": "SYMBOL", "name": "a"},
                    "a": {"type": "CHOICE", "members": members}
                },
                "precedences": [if shared_first { vec![shared, higher, lower] } else { vec![higher, shared, lower] }]
            });
            let (name, code) = generate_parser(&grammar.to_string()).unwrap();
            let language = get_test_language(&name, &code, None);
            let mut parser = Parser::new();
            parser.set_language(&language).unwrap();
            let tree = parser.parse("z").unwrap();
            assert!(!tree.root_node().has_error(), "{shared_first}: {reverse}");
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source (a (higher)))",
                "{shared_first}: {reverse}"
            );
        }
    }
}

#[test]
fn test_conflict_declarations_allow_precedence_discarded_reductions() {
    for legacy in [false, true] {
        let grammar = serde_json::json!({
            "name": format!("precedence_discarded_conflicts_{legacy}"),
            "conflicts": [if legacy { vec!["a", "b", "s"] } else { vec!["a", "s"] }],
            "rules": {
                "source": {"type": "CHOICE", "members": [
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "a"}, {"type": "STRING", "value": "x"}]},
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "b"}, {"type": "STRING", "value": "x"}]},
                    {"type": "SYMBOL", "name": "s"}
                ]},
                "a": {"type": "PREC", "value": 2, "content": {"type": "STRING", "value": "z"}},
                "b": {"type": "PREC", "value": 1, "content": {"type": "STRING", "value": "z"}},
                "s": {"type": "PREC", "value": 2, "content": {"type": "SEQ", "members": [{"type": "STRING", "value": "z"}, {"type": "STRING", "value": "x"}, {"type": "STRING", "value": "y"}]}}
            }
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let language = get_test_language(&name, &code, None);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        for (source, expected) in [("zx", "(source (a))"), ("zxy", "(source (s))")] {
            let tree = parser.parse(source).unwrap();
            assert!(!tree.root_node().has_error(), "{legacy}: {source}");
            assert_eq!(tree.root_node().to_sexp(), expected, "{legacy}: {source}");
        }
    }
}

#[test]
fn test_collective_shift_precedence_with_unordered_reductions() {
    for (index, order) in [["low", "u", "p"], ["low", "p", "u"]].iter().enumerate() {
        for include_shift in [false, true] {
            let mut rules = serde_json::Map::new();
            rules.insert("source".into(), serde_json::json!({
                "type": "CHOICE", "members": [
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "p"}, {"type": "STRING", "value": "x"}]},
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "u"}, {"type": "STRING", "value": "x"}]},
                    {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "low"}, {"type": "STRING", "value": "x"}]},
                    {"type": "SYMBOL", "name": "s"}
                ]
            }));
            for name in order {
                rules.insert(
                    (*name).into(),
                    serde_json::json!({
                        "type": "PREC", "value": name,
                        "content": {"type": "STRING", "value": "z"}
                    }),
                );
            }
            rules.insert("s".into(), serde_json::json!({
                "type": "PREC", "value": "s",
                "content": {"type": "SEQ", "members": [{"type": "STRING", "value": "z"}, {"type": "STRING", "value": "x"}, {"type": "STRING", "value": "y"}]}
            }));
            let precedences = [["p", "low"], ["u", "low"], ["s", "p"], ["u", "s"]]
                .map(|list| list.map(|name| serde_json::json!({"type": "STRING", "value": name})));
            let grammar = serde_json::json!({
                "name": format!("collective_shift_precedence_{index}_{include_shift}"),
                "rules": rules,
                "precedences": precedences,
                "conflicts": [if include_shift { vec!["p", "u", "s"] } else { vec!["p", "u"] }]
            });
            let result = generate_parser(&grammar.to_string());
            if include_shift {
                let (name, code) = result.unwrap();
                let language = get_test_language(&name, &code, None);
                let mut parser = Parser::new();
                parser.set_language(&language).unwrap();
                let tree = parser.parse("zxy").unwrap();
                assert!(!tree.root_node().has_error(), "{order:?}");
                assert_eq!(tree.root_node().to_sexp(), "(source (s))", "{order:?}");
            } else {
                assert!(
                    result.is_err(),
                    "{order:?}: undeclared shift/reduce ambiguity generated"
                );
            }
        }
    }
}

#[test]
fn test_recovery_with_missing_tokens() {
    for (language, source) in [
        (
            "typescript/typescript",
            "type F<T> = T extends (unknown)=>(x: T)=>typeof x().y[]<U> ? .5:false;\n\nexport function f(x: number): number { return x; }\ntype B = 2;\n",
        ),
        (
            "typescript/typescript",
            "type F<T> = T extends (((infer)=>unique)) ? .5 : false;\n\nexport function f(x: number): number { return x; }\ntype B = 2;\n",
        ),
        (
            "typescript/typescript",
            "bar satisfies number]\n\"foobar\" as const\n",
        ),
        (
            "javascript",
            "for (const {thi in things)\n  thing();\n\nfor (x in a, b, c)\n  foo();\n\nfor (x[i] in a) {}\n\nfor (x.y in a) {}\n\nfor ([a, b] in c) {}\n\nfor ((a) in b) {}\n\nfor (var foo = bar in baz) {}\n",
        ),
        (
            "javascript",
            "export { name1, name2, name3, nameN };\nexport { variable1 as name1, variable2 as name2, nameN };\nexport[ { variable1 as \"string name\" };\nexport let name1, name2, nameN;\nexport let name1 = value1, name2 = value2, name3, nameN;\n\nexport default expression;\nexport default { field1: 42, field2: [] }\nexport default function () { }\nexport default function name1() { }\nexport { name1 as default };\n\nexport * from 'foo';\nexport * as someIdentifier from \"someModule\";\nexport * as \"string name\" from \"someModule\";\nexport { name1, name2, nameN } from 'foo';\nexport { import1 as name1, import2 as name2, nameN } from 'foo';\nexport { import1 as \"string name\" } from 'foo';\nexport { \"string import\" as \"string export\" } from 'foo';\n\n",
        ),
    ] {
        assert_recovery_after_newline_prefixes(language, source);
    }
}

#[test]
fn test_missing_token_recovery_does_not_change_later_ambiguities() {
    let statement = "if (x.foo < 0 || bar >= 1) break;\n";
    let source = format!(
        "  inline C();\n  explicit inline C();\n  [[deprecated]] C();\nint a = std::get<0>(t);\n{statement}"
    );
    let mut parser = Parser::new();
    parser.set_language(&get_language("cpp")).unwrap();
    let mut parse_last_child = |source: &str| {
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        let mut cursor = root.walk();
        root.named_children(&mut cursor).last().unwrap().to_sexp()
    };
    assert_eq!(parse_last_child(&source), parse_last_child(statement));
}

#[test]
fn test_nested_json_error_recovery_preserves_following_token_ranges() {
    let source = r#"{"one":{"bar" "baz"},"two":"bar"}"#;
    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();
    let tree = parser.parse(source).unwrap();
    let root = tree.root_node();
    assert_eq!(root.kind(), "document");
    assert!(root.has_error());
    let object = root.named_child(0).unwrap();
    assert_eq!(object.kind(), "object");
    assert_eq!(object.named_child_count(), 2);
    let malformed = object
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    assert_eq!(malformed.kind(), "object");
    let pair = malformed.named_child(0).unwrap();
    assert_eq!(pair.kind(), "pair");
    assert_eq!(pair.byte_range(), 8..19);
    let missing_colon = pair.child(1).unwrap();
    assert_eq!(missing_colon.kind(), ":");
    assert!(missing_colon.is_missing());
    assert!(missing_colon.byte_range().is_empty());
    for (index, range, text) in [(0, 8..13, "\"bar\""), (1, 14..19, "\"baz\"")] {
        let string = pair.named_child(index).unwrap();
        assert_eq!(string.kind(), "string");
        assert_eq!(string.byte_range(), range);
        assert_eq!(string.utf8_text(source.as_bytes()).unwrap(), text);
    }
    let following = object.named_child(1).unwrap();
    assert_eq!(following.kind(), "pair");
    assert!(!following.has_error());
    let key = following.child_by_field_name("key").unwrap();
    assert_eq!(key.byte_range(), 21..26);
    assert_eq!(key.utf8_text(source.as_bytes()).unwrap(), "\"two\"");
    let value = following.child_by_field_name("value").unwrap();
    assert_eq!(value.kind(), "string");
    assert_eq!(value.byte_range(), 27..32);
    assert_eq!(value.utf8_text(source.as_bytes()).unwrap(), "\"bar\"");
}

#[test]
fn test_recovery_inserts_missing_opening_delimiter() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("go")).unwrap();
    let tree = parser
        .parse("package p\nconst a = []string{\"a\", \"b\"}\n")
        .unwrap();
    assert!(!tree.root_node().has_error());
    let tree = parser
        .parse("package p\nconst a = []stri\"a\", \"b\"}\n")
        .unwrap();
    assert!(tree.root_node().to_sexp().contains("(MISSING \"{\")"));
}

#[test]
fn test_recovery_wraps_skipped_extras_in_one_error() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    let source = "s(){/**/";
    let tree = parser.parse(source).unwrap();
    let root = tree.root_node();
    assert_eq!(root.child_count(), 1, "{}", root.to_sexp());
    let error = root.child(0).unwrap();
    assert!(error.is_error(), "{}", root.to_sexp());
    assert_eq!(error.byte_range(), 0..source.len(), "{}", root.to_sexp());
}

#[test]
fn test_recovery_respects_completed_prefixes() {
    for (language, source, kind, text) in [
        (
            "go",
            "\npackage ma>  ByfX5iEk\nconst (\n  zero = 0\n  one = 1\n)\n",
            "const_declaration",
            "const (\n  zero = 0\n  one = 1\n)",
        ),
        ("c", "> T x; bad\n", "declaration", "T x;"),
    ] {
        let mut parser = Parser::new();
        parser.set_language(&get_language(language)).unwrap();
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        let mut cursor = root.walk();
        let declaration = root
            .named_children(&mut cursor)
            .find(|node| node.kind() == kind)
            .unwrap_or_else(|| panic!("{}", root.to_sexp()));
        assert_eq!(declaration.utf8_text(source.as_bytes()).unwrap(), text);
        assert!(!declaration.has_error());
    }
}

#[test]
fn test_recovery_after_malformed_class_prefix() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    for (before, after) in [("", ""), ("int before;\n", "\nint after;")] {
        for prefix in ["", "class C implements A, B<C\n"] {
            let source = format!("{before}{prefix}struct b c;{after}");
            let tree = parser.parse(&source).unwrap();
            assert_eq!(tree.root_node().has_error(), !prefix.is_empty(), "{source}");
            crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        }
    }
}

#[test]
fn test_recovery_after_incomplete_generics() {
    let languages = [
        get_test_fixture_language("keyword_recovery_priority"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("keyword_recovery_priority"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for following in [
            "export function f() {}\nconst sentinel = 1;",
            "function f() {}\nconst sentinel = 1;",
            "const sentinel = 1;",
        ] {
            for ending in ["> {}", ";", "", " {}"] {
                let source = format!("class C implements A, number<B{ending}\n{following}");
                let tree = parser.parse(&source).unwrap();
                assert_eq!(tree.root_node().has_error(), ending != "> {}", "{source}");
                crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
            }
        }
        let source = "class C \n implements number<B; \n export function f() {} const x = export";
        let tree = parser.parse(source).unwrap();
        assert!(tree.root_node().has_error());
        crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());

        for name in ["const", "function", "export"] {
            let source = format!("class C implements Box<{name}> {{}}");
            let tree = parser.parse(&source).unwrap();
            assert!(
                !tree.root_node().has_error(),
                "{}",
                tree.root_node().to_sexp()
            );
        }
    }
}

#[test]
fn test_recovery_retains_export_assignment_after_incomplete_annotation() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_language("typescript/typescript"))
        .unwrap();
    for prefix in ["", "export = Linter;\n", "const first = 0;\n"] {
        let annotation = format!("{prefix}const a: Foo<Bar");
        for ending in ["", ">;"] {
            let source = format!("{annotation}{ending}\nexport = {{}};\nconst sentinel = 1;");
            let tree = parser.parse(&source).unwrap();
            assert_eq!(tree.root_node().has_error(), ending.is_empty());
            let root = tree.root_node();
            let mut cursor = tree.walk();
            let following = root
                .named_children(&mut cursor)
                .filter(|node| node.start_byte() > annotation.len())
                .map(|node| (node.utf8_text(source.as_bytes()).unwrap(), node.has_error()))
                .collect::<Vec<_>>();
            assert_eq!(
                following,
                [("export = {};", false), ("const sentinel = 1;", false)]
            );
        }
    }
}

#[test]
fn test_recovery_after_restarting_an_error() {
    for (language, source) in [
        (
            "javascript",
            "const before = 0;\n=a=]\nexport function following() {}\nconst sentinel = 1;",
        ),
        (
            "javascript",
            "function before() {}\nimport> const ( const ?)\nexport function following() {}\nconst sentinel = 1;",
        ),
        (
            "javascript",
            "function before() {}\nclass C extends B< <;\nexport function following() {}\nconst sentinel = 1;",
        ),
        (
            "javascript",
            "class C extends B< <;\nexport function following() {}\nconst sentinel = 1;",
        ),
        (
            "c-sharp",
            "class C { object x = x as\n}\nclass Following { int X; }",
        ),
        (
            "c-sharp",
            "class C { object x = x as\n}\n\nclass Following { int X; }",
        ),
        (
            "c-sharp",
            "class C { object x = x as\n}\n\n\nclass Following { int X; }",
        ),
        (
            "c-sharp",
            "var r = () => {\nx?o}\nclass Following { int Value => 1; }",
        ),
        (
            "c-sharp",
            "var r = () => {\nx?o;}\nclass Following { int Value => 1; }",
        ),
        ("c-sharp", "void b()\n  var z = __refvalue(g, int);\n}"),
        ("c-sharp", "int b()\n  var z = F(g, 1);\n}"),
        (
            "c-sharp",
            "class C implements A, number<B\n[A(b: \"y\")]\nclass Example { }",
        ),
        (
            "c-sharp",
            "class C implements A, number<B\n[A(b: \"y\")]\n[B]\nusing System.Linq;",
        ),
        (
            "c-sharp",
            "class Before {}\nclass C implements A, number<B\n[A]\nnamespace Example { }",
        ),
        (
            "typescript/typescript",
            "for (const x of y<\ntype T = number;\ninterface I2 {}\ndeclare function g(): void;",
        ),
        (
            "typescript/typescript",
            "for (const x of y<\nlet v = 1;\nexport default function q() {}\nnamespace M {}",
        ),
        (
            "c-sharp",
            "class C implements A, number<B\nusing System.Linq;\nnamespace M { }\npublic enum F { A, B }",
        ),
        (
            "javascript",
            "class C extends B<\nclass L {}\nexport function h() {}\nexport const k = 2;",
        ),
        (
            "javascript",
            "class C extends B<\nexport default function q() {}",
        ),
        (
            "typescript/typescript",
            "for (const x of y<\nexport default class A {}\nexport function f() {}\nconst sentinel = 1;",
        ),
    ] {
        assert_recovery_after_newline_prefixes(language, source);
    }
}

fn assert_recovery_after_newline_prefixes(language: &str, source: &str) {
    let mut parser = Parser::new();
    parser.set_language(&get_language(language)).unwrap();
    for prefix in ["", "\n", "\n\n"] {
        let source = format!("{prefix}{source}");
        let tree = parser.parse(&source).unwrap();
        assert!(tree.root_node().has_error(), "{source:?}");
        crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
    }
}

#[test]
fn test_recovery_after_malformed_generic_arguments() {
    let languages = [
        get_test_fixture_language("keyword_recovery_priority"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("keyword_recovery_priority"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for (source, has_error) in [
            ("class C implements Box<const> {}", false),
            ("class C implements Box(t> {}", true),
        ] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().has_error(), has_error, "{source}");
            crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        }
    }
}

#[test]
fn test_recovery_after_malformed_declarator() {
    let languages = [
        get_test_fixture_language("recovery_reused_statement"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("recovery_reused_statement"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for (source, has_error) in [
            ("i(x){if(x){case 1:[[a]]e:[[a]];;}e k;}", false),
            ("i x){if(x){case 1:[[a]]e:[[a]];;}e k;}", true),
        ] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().has_error(), has_error, "{source}");
            crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        }
    }
}

#[test]
fn test_simple_parse_allocation_budget() {
    let language = get_language("json");
    for (source, has_error) in [("[1, 2]", false), ("[1, 2", true)] {
        let ((), bytes) = allocations::record_allocated_bytes(|| {
            let mut parser = Parser::new();
            parser.set_language(&language).unwrap();
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().has_error(), has_error);
        });
        assert!(bytes < 32 * 1024, "{source}: allocated {bytes} bytes");
    }
}

#[test]
fn test_parser_that_never_parses_allocates_no_table_cache() {
    let language = get_language("c");
    let ((), without_language) = allocations::record_allocated_bytes(|| {
        drop(Parser::new());
    });
    let ((), with_language) = allocations::record_allocated_bytes(|| {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
    });
    assert!(
        with_language < without_language + 16 * 1024,
        "without language: {without_language} bytes, with language: {with_language} bytes"
    );
}

#[test]
fn test_parsing_after_language_switches() {
    // C++ extends the C grammar, so their parse-table lookups share many (state, symbol) pairs whose
    // values differ, and a lookup answered for the wrong language changes the tree.
    let source = std::fs::read(GRAMMARS_DIR.join("c").join("examples").join("malloc.c")).unwrap();
    let languages = [get_language("c"), get_language("cpp")];
    let expected = languages.each_ref().map(|language| {
        let mut parser = Parser::new();
        parser.set_language(language).unwrap();
        parser.parse(&source).unwrap().root_node().to_sexp()
    });

    let mut parser = Parser::new();
    for (language, sexp) in languages.iter().zip(&expected).cycle().take(4) {
        parser.set_language(language).unwrap();
        assert_eq!(&parser.parse(&source).unwrap().root_node().to_sexp(), sexp);
    }
}

#[test]
fn test_recovery_with_unbalanced_delimiters_in_an_object() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let tree = parser
        .parse("export default grammar({s:{,),)x}});")
        .unwrap();
    assert!(tree.root_node().has_error());
}

#[test]
fn test_recovery_retains_following_declaration_keywords() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    for newline_count in [1, 2, 3] {
        let newlines = "\n".repeat(newline_count);
        let source =
            format!("typedef int my_int;\n\nint f(int a{newlines}typedef unsigned long ulong_t;\n");
        let tree = parser.parse(&source).unwrap();
        let mut cursor = tree.walk();
        let declarations = tree
            .root_node()
            .named_children(&mut cursor)
            .filter(|node| node.kind() == "type_definition" && !node.has_error())
            .map(|node| node.utf8_text(source.as_bytes()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            declarations,
            ["typedef int my_int;", "typedef unsigned long ulong_t;"]
        );
    }
}

#[test]
fn test_recovery_keeps_visibility_after_missing_token() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();
    let prefix = "fn f() {}\n\nimpl<T> A for B<T>\n    where for<'a> D<T>: E<'a>,\nstruct S<T> { x: T\n{\n}\n\n";
    let declaration = "pub trait A<B> where B: C, {}";
    for suffix in ["", "\nfn g() {}", "\nstruct Following { value: i32 }"] {
        let source = format!("{prefix}{declaration}{suffix}");
        let tree = parser.parse(&source).unwrap();
        let mut cursor = tree.walk();
        let item = tree
            .root_node()
            .named_children(&mut cursor)
            .find(|node| node.kind() == "trait_item")
            .unwrap();
        assert!(!item.has_error());
        assert_eq!(item.utf8_text(source.as_bytes()).unwrap(), declaration);
        if !suffix.is_empty() {
            let root = tree.root_node();
            let following = root.named_children(&mut cursor).last().unwrap();
            assert!(!following.has_error());
            assert_eq!(
                following.utf8_text(source.as_bytes()).unwrap(),
                suffix.trim()
            );
        }
    }
}

#[test]
fn test_recovery_in_statement_lists() {
    let languages = [
        get_test_fixture_language("keyword_recovery_priority"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("keyword_recovery_priority"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for prefix in ["function f() {}", "const a = 1;"] {
            for heritage in ["", " implements A"] {
                let source =
                    format!("{prefix}\nnumber<B;\nclass E{heritage} {{}}\nconst sentinel = 1;");
                let tree = parser.parse(&source).unwrap();
                crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
            }
        }
    }
}

#[test]
fn test_recovery_lexer_preserves_keyword_tokens() {
    for precedence in [0, 1] {
        let grammar =
        r#"{
            "name": "recovery_keywords_VARIANT",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "declaration"},
                    {"type": "SYMBOL", "name": "class_declaration"}
                ]}},
                "declaration": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "let"},
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "="},
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": ";"}
                ]},
                "class_declaration": {"type": "SEQ", "members": [
                    {"type": "TOKEN", "content": {"type": "PREC", "value": PRECEDENCE, "content": {"type": "STRING", "value": "class"}}},
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": ";"}
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"}
            }
        }"#.replace("PRECEDENCE", &precedence.to_string()).replace("VARIANT", &precedence.to_string());
        let mut grammar: serde_json::Value = serde_json::from_str(&grammar).unwrap();
        let keywords = (0..64)
            .map(|i| serde_json::json!({"type": "STRING", "value": format!("keyword{}{}", char::from(b'a' + i / 26), char::from(b'a' + i % 26))}))
            .collect::<Vec<_>>();
        grammar["rules"]["source_file"]["content"]["members"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"type": "SEQ", "members": [
                {"type": "CHOICE", "members": keywords}, {"type": "STRING", "value": ";"}
            ]}));
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&name, &code, None))
            .unwrap();
        for (source, word, expected) in [
            ("let x = y class;", "class", "class"),
            ("let x = y classmate;", "classmate", "identifier"),
            ("let x = class;", "class", "identifier"),
            ("class c;", "class", "class"),
        ] {
            let tree = parser.parse(source).unwrap();
            let start = source.find(word).unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + word.len())
                .unwrap();
            assert_eq!(
                node.kind(),
                expected,
                "{source}: {}",
                tree.root_node().to_sexp()
            );
            assert_eq!(node.byte_range(), start..start + word.len());
        }
        let source = "let x = y = class c;";
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(root.has_error());
        let declaration = root.named_children(&mut root.walk()).last().unwrap();
        assert_eq!(
            declaration.kind(),
            "class_declaration",
            "{}",
            root.to_sexp()
        );
        assert_eq!(
            declaration.utf8_text(source.as_bytes()).unwrap(),
            "class c;"
        );
    }
}

/// Parses `source` with states merged according to `mergeable`, and returns the number of parse
/// states and the tree. Both `optional_marker` and the end of `question_statement` are a `?`. With
/// `internal_marker`, the lexer also reads a `!!` as `optional_marker`.
/// The `\.+` of `plain_statement` and the `..` of `question_statement` keep their states apart, so
/// only `optional_statement` can merge with either.
fn parse_with_mergeable_externals(
    name: &str,
    mergeable: &serde_json::Value,
    internal_marker: bool,
    source: &str,
) -> (usize, String) {
    let scanner = r#"
#include "tree_sitter/parser.h"

void *tree_sitter_NAME_external_scanner_create(void) { return NULL; }
void tree_sitter_NAME_external_scanner_destroy(void *payload) {}
unsigned tree_sitter_NAME_external_scanner_serialize(void *payload, char *buffer) { return 0; }
void tree_sitter_NAME_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {}

bool tree_sitter_NAME_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  if (!valid_symbols[0]) return false;
  while (lexer->lookahead == ' ') lexer->advance(lexer, true);
  if (lexer->lookahead != '?') return false;
  lexer->advance(lexer, false);
  lexer->result_symbol = 0;
  return true;
}
"#;
    let grammar = |name: &str| {
        let mut grammar = serde_json::json!({
            "name": name,
            "externals": [{"type": "SYMBOL", "name": "optional_marker"}],
            "mergeable_externals": mergeable,
            "extras": [{"type": "PATTERN", "value": " "}],
            "rules": {
                "program": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "plain_statement"},
                    {"type": "SYMBOL", "name": "optional_statement"},
                    {"type": "SYMBOL", "name": "question_statement"},
                ]}},
                "question_statement": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "ask"},
                    {"type": "SYMBOL", "name": "expression"},
                    {"type": "CHOICE", "members": [{"type": "STRING", "value": "?"}, {"type": "STRING", "value": ".."}]},
                ]},
                "optional_statement": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "var"},
                    {"type": "SYMBOL", "name": "expression"},
                    {"type": "CHOICE", "members": [{"type": "SYMBOL", "name": "optional_marker"}, {"type": "BLANK"}]},
                    {"type": "STRING", "value": ";"},
                ]},
                "plain_statement": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "let"},
                    {"type": "SYMBOL", "name": "expression"},
                    {"type": "CHOICE", "members": [{"type": "STRING", "value": ";"}, {"type": "PATTERN", "value": "\\.+"}]},
                ]},
                "expression": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "REPEAT", "content": {"type": "SEQ", "members": [
                        {"type": "STRING", "value": "+"},
                        {"type": "SYMBOL", "name": "identifier"},
                    ]}},
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"},
            },
        });
        if internal_marker {
            grammar["rules"]["optional_marker"] =
                serde_json::json!({"type": "STRING", "value": "!!"});
        }
        grammar.to_string()
    };
    let (name, code) = generate_parser(&grammar(name)).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scanner.c"),
        scanner.replace("NAME", &name),
    )
    .unwrap();
    let language = get_test_language(&name, &code, Some(fixture.path()));
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let tree = parser.parse(source).unwrap();
    (language.parse_state_count(), tree.root_node().to_sexp())
}

#[test]
fn test_mergeable_externals_merge_states_without_changing_trees() {
    let source = "let a + b; ask a + b? var c + d ?; var e; let f + g + h;";
    for internal_marker in [false, true] {
        let parse = |name: &str, mergeable: serde_json::Value| {
            let name = format!("{name}_{internal_marker}");
            parse_with_mergeable_externals(&name, &mergeable, internal_marker, source)
        };
        let (separate_states, separate_tree) =
            parse("unmergeable_externals", serde_json::json!([]));
        assert!(!separate_tree.contains("ERROR"), "{separate_tree}");
        for (name, mergeable) in [
            (
                "guarded_externals",
                serde_json::json!([optional_marker_unless("?")]),
            ),
            (
                "extended_externals",
                serde_json::json!([optional_marker_unless("?"), optional_marker_unless("let")]),
            ),
            (
                "reversed_externals",
                serde_json::json!([optional_marker_unless("let"), optional_marker_unless("?")]),
            ),
        ] {
            let (states, tree) = parse(name, mergeable);
            assert!(
                states < separate_states,
                "{name}: {states} >= {separate_states}"
            );
            assert_eq!(tree, separate_tree, "{name}");
        }
        let (_, clashing_tree) =
            parse("clashing_externals", serde_json::json!(["optional_marker"]));
        assert_ne!(
            clashing_tree, separate_tree,
            "the merge that the guard prevents must matter"
        );
    }
}

fn optional_marker_unless(token: &str) -> serde_json::Value {
    serde_json::json!({"name": "optional_marker", "unless": [{"type": "STRING", "value": token}]})
}

#[test]
fn test_keywords_that_prefix_each_other_share_parse_states() {
    let parse = |name: &str, block_end: &str| {
        let keyword_statement = |start: &str, end: &str| {
            serde_json::json!({"type": "SEQ", "members": [
                {"type": "STRING", "value": start},
                {"type": "SYMBOL", "name": "group"},
                {"type": "STRING", "value": end},
                {"type": "SYMBOL", "name": "identifier"},
            ]})
        };
        let grammar = serde_json::json!({
            "name": name,
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": " "}],
            "rules": {
                "program": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "loop"},
                    {"type": "SYMBOL", "name": "block"},
                ]}},
                "loop": keyword_statement("while", "do"),
                "block": keyword_statement("begin", block_end),
                "group": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "("},
                    {"type": "STRING", "value": ")"},
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"},
            },
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let language = get_test_language(&name, &code, None);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let source = format!("while () do a begin () {block_end} b while () do nea");
        let tree = parser.parse(source).unwrap();
        (language.parse_state_count(), tree.root_node().to_sexp())
    };

    let unrelated_keywords = parse("keywords_without_shared_prefix", "end");
    let prefix_keywords = parse("keywords_with_shared_prefix", "done");
    assert!(
        !prefix_keywords.1.contains("ERROR"),
        "{}",
        prefix_keywords.1
    );
    assert_eq!(prefix_keywords, unrelated_keywords);
}

#[test]
fn test_tokens_after_optional_parts_share_parse_states() {
    let state_count = |tail: &str| {
        let token = |text: String| serde_json::json!({"type": "STRING", "value": text});
        let optional = |text: char| {
            serde_json::json!({
                "type": "CHOICE",
                "members": [token(text.to_string()), {"type": "BLANK"}],
            })
        };
        let mut members = "abcd".chars().map(optional).collect::<Vec<_>>();
        members.extend(tail.chars().map(|text| token(text.to_string())));
        let grammar = serde_json::json!({
            "name": format!("tokens_after_optional_parts_{}", tail.len()),
            "rules": {"program": {
                "type": "REPEAT",
                "content": {"type": "SYMBOL", "name": "item"},
            }, "item": {"type": "SEQ", "members": members}},
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let language = get_test_language(&name, &code, None);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(format!("abcd{tail}bd{tail}{tail}")).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(program (item) (item) (item))");
        language.parse_state_count()
    };
    assert_eq!(state_count("efghijkl"), state_count("efgh") + 4);
}

#[test]
fn test_warning_about_unshared_tails() {
    let warnings = |fixture: &str| {
        let path = fixtures_dir().join("test_grammars").join(fixture);
        let grammar = load_grammar_file(&path.join("grammar.js"), None).unwrap();
        let mut diagnostics = Vec::new();
        tree_sitter_generate::generate_parser_for_grammar(
            &grammar,
            None,
            tree_sitter_generate::OptLevel::default(),
            &mut diagnostics,
        )
        .unwrap();
        diagnostics
    };
    assert_eq!(warnings("shared_rule_tails"), []);
    assert_eq!(
        warnings("shared_rule_tails_with_ambiguous_fields"),
        [tree_sitter_generate::Diagnostic::UnsharedTails]
    );
}

#[test]
fn test_recovery_accepts_keywords_as_command_names() {
    let path = fixtures_dir().join("test_grammars/keyword_reuse");
    let grammar = load_grammar_file(&path.join("grammar.js"), None).unwrap();
    let mut grammar: serde_json::Value = serde_json::from_str(&grammar).unwrap();
    let scanner = std::fs::read_to_string(path.join("scanner.c")).unwrap();
    grammar["name"] = serde_json::json!("keyword_recovery_word");
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scanner.c"),
        scanner.replace("tree_sitter_keyword_reuse", &format!("tree_sitter_{name}")),
    )
    .unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&name, &code, Some(fixture.path())))
        .unwrap();
    let source = "while x; do echo; ;; fi; done";
    let tree = parser.parse(source).unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(program (while_statement (command (command_name (word))) (command (command_name (word))) (ERROR) (command (command_name (word)))))"
    );
}

#[test]
fn test_keyword_recovery_preserves_contextual_method_names() {
    fn collect_nodes<'a>(
        node: tree_sitter::Node<'_>,
        source: &'a [u8],
        found: &mut Vec<(&'static str, &'a str)>,
    ) {
        if node.is_error() {
            found.push(("error", node.utf8_text(source).unwrap()));
        } else if node.kind() == "method_definition"
            && let Some(name) = node.child_by_field_name("name")
            && name.kind() == "property_identifier"
        {
            found.push(("name", name.utf8_text(source).unwrap()));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_nodes(child, source, found);
        }
    }

    for language in ["javascript", "typescript/typescript", "typescript/tsx"] {
        let mut parser = Parser::new();
        parser.set_language(&get_language(language)).unwrap();
        for (source, error_text) in [
            ("{with finally(){}};", "with"),
            ("class A { x finally() {} }", "x"),
        ] {
            let tree = parser.parse(source).unwrap();
            let mut found = Vec::new();
            collect_nodes(tree.root_node(), source.as_bytes(), &mut found);
            assert_eq!(
                found,
                vec![("error", error_text), ("name", "finally")],
                "{language}: {source}: {}",
                tree.root_node().to_sexp()
            );
        }
    }
}

#[test]
fn test_profiled_generation_preserves_trees_and_rejects_stale_profiles() {
    use std::{fs, path::Path};
    use tree_sitter_generate::{
        GenerationProfile, OptLevel, generate_parser_in_directory_with_profile,
    };

    let directory = tempfile::Builder::new()
        .prefix("profile-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let grammar_path = root.join("src/grammar.json");
    let grammar = serde_json::json!({
        "name": "profiled_statements",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "statement"}},
            "statement": {"type": "CHOICE", "members": [
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "let"}, {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "="}, {"type": "SYMBOL", "name": "number"}, {"type": "STRING", "value": ";"}
                ]},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "if"}, {"type": "SYMBOL", "name": "identifier"}, {"type": "SYMBOL", "name": "block"}
                ]},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "dispatch"},
                    {"type": "STRING", "value": "case_0"},
                    {"type": "STRING", "value": "value_0"},
                    {"type": "SYMBOL", "name": "identifier"}, {"type": "STRING", "value": ";"}
                ]},
                {"type": "SEQ", "members": [
                    {"type": "CHOICE", "members": (0..192).map(|i| serde_json::json!({
                        "type": "STRING", "value": format!("command_{i:03}")
                    })).collect::<Vec<_>>()},
                    {"type": "SYMBOL", "name": "identifier"}, {"type": "STRING", "value": ";"}
                ]},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "dispatch"},
                    {"type": "CHOICE", "members": (1..16).map(|i| serde_json::json!({
                        "type": "SEQ", "members": [
                            {"type": "STRING", "value": format!("case_{i}")},
                            {"type": "STRING", "value": format!("value_{i}")}
                        ]
                    })).collect::<Vec<_>>()},
                    {"type": "SYMBOL", "name": "identifier"}, {"type": "STRING", "value": ";"}
                ]}
            ]},
            "block": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "{"}, {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "statement"}}, {"type": "STRING", "value": "}"}
            ]},
            "identifier": {"type": "PATTERN", "value": "[a-z]+"},
            "number": {"type": "PATTERN", "value": "[0-9]+"}
        }
    });
    fs::write(&grammar_path, grammar.to_string()).unwrap();
    fs::write(
        root.join("tree-sitter.json"),
        r#"{"metadata":{"version":"0.0.0"}}"#,
    )
    .unwrap();
    let generate = |profile: Option<&GenerationProfile>| {
        generate_parser_in_directory_with_profile(
            root,
            None::<&Path>,
            Some(&grammar_path),
            None,
            None,
            true,
            OptLevel::default(),
            &mut Vec::new(),
            profile,
        )
    };
    generate(None).unwrap();
    let parser_path = root.join("src/parser.c");
    let code = fs::read_to_string(&parser_path).unwrap();
    let baseline_language = get_test_language_with_header(
        "profiled_statements",
        &code,
        tree_sitter_generate::PARSER_HEADER,
    );
    let mut parser = Parser::new();
    parser.set_language(&baseline_language).unwrap();
    let source = "let value = 123; if ready { let item = 9; }";
    let expected = parser.parse(source).unwrap();
    assert!(!expected.root_node().has_error());
    let mut profile = crate::generation_profile::record_profile(
        &mut parser,
        &code,
        &[source.as_bytes().to_vec()],
    )
    .unwrap();
    assert!(profile.parse_states.iter().any(|&count| count > 0));
    assert!(profile.lex_states.iter().any(|&count| count > 0));
    assert!(profile.edges.iter().any(|&(_, _, count)| count > 0));
    profile.max_dense_states = 2;
    let profile_path = root.join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let profile: GenerationProfile =
        serde_json::from_slice(&fs::read(profile_path).unwrap()).unwrap();
    generate(Some(&profile)).unwrap();
    let optimized = fs::read_to_string(&parser_path).unwrap();
    let table_words = |code: &str| {
        code.split_once("static const uint16_t ts_small_parse_table[] = {")
            .unwrap()
            .1
            .split_once("};")
            .unwrap()
            .0
            .matches(',')
            .count()
    };
    let mut empty_profile = profile.clone();
    empty_profile.parse_states.fill(0);
    empty_profile.lex_states.fill(0);
    empty_profile.edges.clear();
    generate(Some(&empty_profile)).unwrap();
    let without_samples = fs::read_to_string(&parser_path).unwrap();
    assert!(
        table_words(&optimized) < table_words(&without_samples),
        "profiled table: {} words; empty-profile table: {} words",
        table_words(&optimized),
        table_words(&without_samples)
    );
    generate(Some(&profile)).unwrap();
    parser
        .set_language(&get_test_language_with_header(
            "profiled_statements",
            &optimized,
            tree_sitter_generate::PARSER_HEADER,
        ))
        .unwrap();
    for (input, has_error) in [
        (source, false),
        ("let value = ; if ready { let item = 9;", true),
        ("dispatch case_0 value_0 item;", false),
        ("dispatch case_15 value_15 item;", false),
        ("dispatch case_0 value_15 item;", true),
    ] {
        let actual = parser.parse(input).unwrap();
        let mut baseline = Parser::new();
        baseline.set_language(&baseline_language).unwrap();
        let expected = baseline.parse(input).unwrap();
        assert_eq!(expected.root_node().has_error(), has_error, "{input}");
        assert_eq!(actual.root_node().to_sexp(), expected.root_node().to_sexp());
        assert_eq!(
            actual.root_node().byte_range(),
            expected.root_node().byte_range()
        );
        assert_eq!(
            actual.root_node().has_error(),
            expected.root_node().has_error()
        );
    }
    let changed = grammar.to_string().replace("[0-9]+", "[0-9a-f]+");
    fs::write(&grammar_path, changed).unwrap();
    assert!(
        generate(Some(&profile))
            .unwrap_err()
            .to_string()
            .contains("fingerprint")
    );
    assert_eq!(fs::read_to_string(parser_path).unwrap(), optimized);
}

#[test]
fn test_languages_with_other_abi_versions_are_rejected() {
    let grammar = serde_json::json!({
        "name": "other_abi_versions",
        "supertypes": ["statement"],
        "rules": {
            "program": {"type": "SYMBOL", "name": "statement"},
            "statement": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "x"},
                {"type": "SYMBOL", "name": "y"}
            ]},
            "x": {"type": "STRING", "value": "x"},
            "y": {"type": "STRING", "value": "y"}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let supported =
        get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER);
    assert_eq!(supported.name(), Some("other_abi_versions"));
    assert!(supported.metadata().is_some());
    let &[statement] = supported.supertypes() else {
        panic!("expected one supertype");
    };
    assert_eq!(supported.subtypes_for_supertype(statement).len(), 2);
    let define = code
        .split_inclusive('\n')
        .find(|line| line.starts_with("#define LANGUAGE_VERSION "))
        .unwrap();
    let mut parser = Parser::new();
    let mut legacy = grammar;
    for rule in ["program", "statement"] {
        let content = legacy["rules"][rule].take();
        legacy["rules"][rule] = serde_json::json!({
            "type": "PREC_DYNAMIC", "value": 1, "content": content
        });
    }
    let (_, records) = generate_parser(&legacy.to_string()).unwrap();
    assert!(records.contains("REDUCE_RECORD("));
    assert!(!records.contains("REDUCE_INLINE("));
    let earliest = get_test_language_with_header(
        &name,
        &records.replace(
            define,
            &format!("#define LANGUAGE_VERSION {MIN_COMPATIBLE_LANGUAGE_VERSION}\n"),
        ),
        tree_sitter_generate::PARSER_HEADER,
    );
    let [earliest_tree, supported_tree] = [&earliest, &supported].map(|language| {
        let mut parser = Parser::new();
        parser.set_language(language).unwrap();
        parser.parse("x").unwrap().root_node().to_sexp()
    });
    assert_eq!(earliest_tree, supported_tree);
    assert_eq!(earliest.name(), Some("other_abi_versions"));
    let block_table = get_test_language_with_header(
        &name,
        &code.replace(
            ".abi_version = LANGUAGE_VERSION,",
            ".abi_version = 0x57420018, .flags = 0x10,",
        ),
        tree_sitter_generate::PARSER_HEADER,
    );
    assert!(!block_table.is_parseable());
    assert_eq!(
        parser.set_language(&block_table),
        Err(LanguageError::NotParseable)
    );
    for version in [
        13,
        15,
        16,
        MIN_COMPATIBLE_LANGUAGE_VERSION - 1,
        LANGUAGE_VERSION + 1,
    ] {
        let language = get_test_language_with_header(
            &name,
            &code.replace(define, &format!("#define LANGUAGE_VERSION {version}\n")),
            tree_sitter_generate::PARSER_HEADER,
        );
        let error = parser.set_language(&language).unwrap_err();
        assert_eq!(error, LanguageError::Version(version));
        assert_eq!(
            error.to_string(),
            format!(
                "Incompatible language version {version:#x}. Expected {MIN_COMPATIBLE_LANGUAGE_VERSION:#x} to {LANGUAGE_VERSION:#x}"
            )
        );
        assert!(parser.language().is_none());
        assert_eq!(language.name(), None);
        assert!(language.metadata().is_none());
        assert_eq!(language.supertypes(), &[] as &[u16]);
        assert_eq!(language.subtypes_for_supertype(statement), &[] as &[u16]);
    }
}

#[test]
fn test_compact_parsers_preserve_extra_comments() {
    use std::fmt::Write;

    let keywords = (0..24)
        .map(|i| format!("command_{i:02}"))
        .collect::<Vec<_>>();
    let grammar = serde_json::json!({
        "name": "commands_with_comments",
        "word": "identifier",
        "extras": [
            {"type": "PATTERN", "value": "\\s"},
            {"type": "SYMBOL", "name": "comment"}
        ],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "command"}},
            "command": {"type": "SEQ", "members": [
                {"type": "CHOICE", "members": keywords.iter().map(|keyword| serde_json::json!({"type": "STRING", "value": keyword})).collect::<Vec<_>>()},
                {"type": "SYMBOL", "name": "identifier"},
                {"type": "STRING", "value": ";"}
            ]},
            "identifier": {"type": "PATTERN", "value": "[a-z_][a-z_0-9]*"},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "/*"},
                {"type": "PATTERN", "value": "[a-z ]+"},
                {"type": "STRING", "value": "*/"}
            ]}
        }
    });
    let mut source = String::new();
    for keyword in &keywords {
        writeln!(source, "{keyword} value /* gap */;").unwrap();
    }
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let languages = [
        get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm(&name, &code),
    ];
    for language in &languages {
        let mut parser = Parser::new();
        #[cfg(feature = "wasm")]
        if language.is_wasm() {
            parser
                .set_wasm_store(
                    tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                )
                .unwrap();
        }
        parser.set_language(language).unwrap();

        let tree = parser.parse(&source).unwrap();
        let root = tree.root_node();
        assert_eq!(
            root.to_sexp(),
            format!(
                "(source_file{})",
                " (command (identifier) (comment))".repeat(keywords.len())
            )
        );
        assert_eq!(root.byte_range(), 0..source.len());
        assert!(!root.has_error());
        assert_eq!(root.child_count() as usize, keywords.len());

        let source = source.replace("value", "");
        let tree = parser.parse(&source).unwrap();
        let root = tree.root_node();
        assert_eq!(
            root.to_sexp(),
            format!(
                "(source_file (ERROR{}))",
                " (comment)".repeat(keywords.len())
            )
        );
        assert_eq!(root.byte_range(), 0..source.len());
        assert!(root.has_error());
    }
}

#[test]
fn test_keyword_lookup_with_overlapping_unicode_word_prefixes() {
    let keyword = format!("keyword_{}", "x".repeat(80));
    let mut grammar = serde_json::json!({
        "name": "keyword_unicode_word_prefix",
        "word": "identifier",
        "extras": [{"type": "PATTERN", "value": "[\\u200e ]"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "STRING", "value": keyword},
                {"type": "SYMBOL", "name": "identifier"}
            ]}},
            "identifier": {"type": "PATTERN", "value": "[\\u200e ]*[a-z_]+"}
        }
    });
    for immediate in [false, true] {
        grammar["name"] = format!("keyword_unicode_word_prefix_{immediate}").into();
        if immediate {
            grammar["rules"]["identifier"] = serde_json::json!({
                "type": "IMMEDIATE_TOKEN",
                "content": grammar["rules"]["identifier"].clone(),
            });
        }
        for mut parser in parsers_for_grammar(&grammar.to_string()) {
            for prefix in ["\u{200e}", " \u{200e}"] {
                for suffix in ["", " x"] {
                    let source = format!("{prefix}{keyword}{suffix}");
                    let contiguous = parser.parse(&source).unwrap();
                    let streamed = parser
                        .parse_with_options(
                            &mut |byte, _| &source.as_bytes()[byte..(byte + 3).min(source.len())],
                            None,
                        )
                        .unwrap();
                    let utf16 = parser
                        .parse_utf16_le(source.encode_utf16().collect::<Vec<_>>())
                        .unwrap();
                    for tree in [&contiguous, &streamed, &utf16] {
                        assert!(!tree.root_node().has_error());
                        assert_eq!(tree.root_node().child(0).unwrap().kind(), keyword);
                        assert_eq!(
                            tree.root_node().child_count(),
                            if suffix.is_empty() { 1 } else { 2 }
                        );
                    }
                    assert_eq!(
                        contiguous.root_node().to_sexp(),
                        streamed.root_node().to_sexp()
                    );
                    assert_eq!(
                        contiguous.root_node().to_sexp(),
                        utf16.root_node().to_sexp()
                    );
                    assert_eq!(contiguous.root_node().end_byte(), source.len());
                    assert_eq!(streamed.root_node().end_byte(), source.len());
                }
            }
        }
    }
}

#[test]
fn test_unshadowed_parameter_alternatives() {
    let language = get_test_fixture_language("scoped_name_roles");
    let source =
        "type T; fn(int A, int B, int C, int D, int E, int F, int G, int H) { A(j); H(j); }";
    let ((), bytes) = allocations::record_allocated_bytes(|| {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        let function = root.named_child(1).unwrap();
        let parameters = function.named_child(0).unwrap();
        assert_eq!(parameters.named_child_count(), 8);
        for parameter in parameters.named_children(&mut parameters.walk()) {
            assert_eq!(parameter.kind(), "named");
        }
        let block = function.named_child(1).unwrap();
        assert_eq!(block.named_child_count(), 2);
        for statement in block.named_children(&mut block.walk()) {
            assert_eq!(statement.kind(), "call");
        }
    });
    assert!(bytes < 384 * 1024, "allocated {bytes} bytes");
}

#[test]
fn test_nested_parameter_bindings() {
    let language = get_test_fixture_language("scoped_name_roles");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let names = ["T", "U", "V"];
    let cases = (0..names.len().pow(4)).map(|mut index| {
        let [a, b, c, d] = [(); 4].map(|()| {
            let name = names[index % names.len()];
            index /= names.len();
            name
        });
        ([a, b, c, d, "T", "U"], 0, "j", "j")
    });
    for ([a, b, c, d, e, f], blocks, first, second) in cases.chain([
        (["V", "U", "T", "T", "T", "V"], 0, "j", "j"),
        (["V", "U", "T", "T", "T", "T"], 0, "j", "j"),
        (["T", "T", "U", "V", "T", "U"], 2, "j", "j"),
        (["T", "U", "V", "T", "T", "U"], 0, "!", "j"),
        (["T", "U", "V", "T", "T", "U"], 0, "j", "!"),
        (["T", "T", "U", "V", "T", "V"], 0, "j", "!"),
        (["T", "T", "U", "V", "U", "V"], 2, "j", "!"),
    ]) {
        let open = "{".repeat(blocks);
        let close = "}".repeat(blocks);
        let source = format!(
            "type T, U, V;
            fn(int {a}) {{ fn(int {b}) {{ fn(int {c}) {{ fn(int {d}) {{
              fn(int {e}) {{ {open} fn(int {f}) {{ {e}({first}); {f}({second}); }} {close} {e}({first}); }}
              T(!); T(j); U(!); U(j);
            }} }} }} }}"
        );
        let tree = parser.parse(&source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        let mut function = root.named_child(1).unwrap();
        for (i, name) in [a, b, c, d, e, f].into_iter().enumerate() {
            let parameters = function.named_child(0).unwrap();
            let parameter = parameters.named_child(0).unwrap();
            let named = match i {
                4 => first == "j",
                5 => second == "j",
                _ => name == "V" && (f != "V" || second == "j"),
            };
            let expected = if named { "named" } else { "abstract" };
            assert_eq!(parameter.kind(), expected, "{source} at {i}");
            let block = function.named_child(1).unwrap();
            let statements = block
                .named_children(&mut block.walk())
                .map(|node| node.kind())
                .collect::<Vec<_>>();
            let expected: &[&str] = match i {
                3 => &[
                    "function",
                    "declaration",
                    "declaration",
                    "declaration",
                    "declaration",
                ],
                4 if blocks > 0 => &["block", "call"],
                4 if first == "!" => &["function", "declaration"],
                4 => &["function", "call"],
                5 if first == "!" => &["declaration", "call"],
                5 if second == "!" => &["call", "declaration"],
                5 => &["call", "call"],
                _ => &["function"],
            };
            assert_eq!(statements, expected, "{source} at {i}");
            function = block.named_child(0).unwrap();
            while function.kind() == "block" {
                function = function.named_child(0).unwrap();
            }
        }
    }
}

#[test]
fn test_parameter_choices_across_scope_exits() {
    let language = get_test_fixture_language("scoped_name_roles");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let with_reference = |kind| {
        format!(
            "type T, U, V; fn(int T) {{ {kind} T; fn(int T) {{ {kind} T; fn(int T) {{ {kind} T;
             fn(int T) {{ {kind} T; fn(int V) {{ {kind} V; fn(int T) {{ fn(int U) {{ T(j); U(!); }}
             T(j); }} T(!); }} }} }} }} }}"
        )
    };
    for (source, parameter_kind, statement_kind) in [
        ("type T; fn(int T, T) { T(j); }", "abstract", "call"),
        (
            "type A, B; fn(int A, int T, int D, int B) { A(!); T(j); D(!); B(!); }",
            "named",
            "call",
        ),
        (
            "type T; fn(int T) { maybe value T; otherwise T(!); end T(j); }",
            "abstract",
            "declaration",
        ),
        (
            "type T; fn(int T) { T(!); maybe value T; otherwise value T; end T(j); }",
            "abstract",
            "call",
        ),
        (
            "type T; fn(int T) { maybe value T; { unknown U; } end
             fn(int U) { fn(int T) { fn(int U) { fn(int T) { T(j); T(!); } } } } }",
            "abstract",
            "declaration",
        ),
        (
            "type T; fn(int T) { fn(maybe T end) { T(j); } }",
            "named",
            "call",
        ),
        (
            "type T; fn(int T) { fn(maybe T otherwise U end) { T(j); T(!); } }",
            "abstract",
            "declaration",
        ),
        (
            "type T, V; fn(int T) { T(j); fn(int V, int T) { { T(j); }
             fn(int T) { fn(int T) { T(!); } } } }",
            "abstract",
            "declaration",
        ),
        (
            "type T, U; fn(int T, int U) { fn(int T, int U) { T(j); T(j); } T(j); }",
            "named",
            "call",
        ),
        (
            "type T, U; fn(int U, int T) { T(j); fn(int T, int U) { T(!); T(j); } U(?); }",
            "abstract",
            "declaration",
        ),
        (with_reference("apply").as_str(), "named", "call"),
        (with_reference("quote").as_str(), "named", "call"),
    ] {
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        let parameter = source.rfind("int T").unwrap();
        assert_eq!(
            root.descendant_for_byte_range(parameter, parameter + 5)
                .unwrap()
                .kind(),
            parameter_kind
        );
        for (start, text) in source.match_indices("T(j);") {
            assert_eq!(
                root.descendant_for_byte_range(start, start + text.len())
                    .unwrap()
                    .kind(),
                statement_kind,
                "{source} at {start}"
            );
        }
    }

    for prefix in ["fn(int T) { T(j); ", "fn(int T) { { T(j); } "] {
        for (tail, parameter, statement) in [
            ("", "named", "call"),
            ("{{ T(!); }}", "abstract", "declaration"),
        ] {
            let source = format!("type T; {}{tail}{}", prefix.repeat(32), "}".repeat(32));
            let tree = parser.parse(&source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error());
            for (text, expected) in [("int T", parameter), ("T(j);", statement)] {
                for (start, _) in source.match_indices(text) {
                    let node = root
                        .descendant_for_byte_range(start, start + text.len())
                        .unwrap();
                    assert_eq!(node.kind(), expected, "{source} at {start}");
                }
            }
        }
    }

    for (outer, inner) in [
        ("ZYVXUT", "fn(int V) { fn(int Z) { V(j); Z(j); } V(j); }"),
        ("UXTZTUY", "fn(int Z) { fn(int W) { Z(j); W(j); } Z(j); }"),
        ("TUWZZVYU", "fn(int T) { fn(int Y) { T(j); Y(j); } T(j); }"),
        (
            "TYVXUT",
            "fn(int U) { {{ fn(int T) { U(j); T(!); } }} U(j); }",
        ),
        ("TUYVUXU", "fn(int T) { fn(int Y) { T(j); Y(!); } T(j); }"),
    ] {
        let mut source = String::from("type T, U, V, W, X, Y, Z; ");
        for name in outer.chars() {
            source.push_str("fn(int ");
            source.push(name);
            source.push_str(") { ");
        }
        let start = source.len();
        source.push_str(inner);
        let end = source.len();
        source.push_str(" T(!); T(j); U(!); U(j); ");
        source.push_str(&"}".repeat(outer.len()));

        let tree = parser.parse(&source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        for (offset, arg) in source
            .match_indices("(j);")
            .chain(source.match_indices("(!);"))
        {
            let statement = root
                .descendant_for_byte_range(offset - 1, offset + arg.len())
                .unwrap();
            let expected = if (start..end).contains(&offset) && arg == "(j);" {
                "call"
            } else {
                "declaration"
            };
            assert_eq!(statement.kind(), expected, "{source} at {offset}");
        }
    }
}

#[test]
fn test_scoped_name_roles_distinguish_colliding_identifiers() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("scoped_name_roles"))
        .unwrap();
    // These names share the scanner table's 32-bit hash on little-endian targets.
    let tree = parser
        .parse("type A110183; value A110963; A110183(i); A110963(i);")
        .unwrap();
    let root = tree.root_node();
    assert!(!root.has_error(), "{}", root.to_sexp());
    assert_eq!(root.named_child(2).unwrap().kind(), "declaration");
    assert_eq!(root.named_child(3).unwrap().kind(), "call");
}

#[test]
fn test_scoped_name_roles_across_input_encodings() {
    let excluded = "value ΩOMEGA;";
    let source = format!(
        "type ΩOMEGA;{excluded}ΩOMEGA({}); {{ value ΩOMEGA; ΩOMEGA(i); }} ΩOMEGA(?); ΩOMEGA(i);",
        "i ".repeat(64)
    );
    let languages = [
        get_test_fixture_language("scoped_name_roles"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("scoped_name_roles"),
    ];
    for language in languages {
        let mut parser = Parser::new();
        #[cfg(feature = "wasm")]
        if language.is_wasm() {
            parser
                .set_wasm_store(
                    tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                )
                .unwrap();
        }
        parser.set_language(&language).unwrap();
        let verify = |tree: &Tree| {
            let root = tree.root_node();
            assert!(!root.has_error(), "{}", root.to_sexp());
            let kinds: Vec<_> = root
                .named_children(&mut root.walk())
                .map(|node| node.kind())
                .collect();
            assert_eq!(
                kinds,
                [
                    "type_binding",
                    "declaration",
                    "block",
                    "call",
                    "declaration"
                ]
            );
            assert_eq!(
                root.named_child(2).unwrap().named_child(1).unwrap().kind(),
                "call"
            );
        };
        let kept_end = source.find(excluded).unwrap();
        let kept_start = kept_end + excluded.len();
        let ranges = |start: usize, end: usize, length: usize| {
            [
                Range {
                    start_byte: 0,
                    end_byte: start,
                    start_point: Point::new(0, 0),
                    end_point: Point::new(0, start),
                },
                Range {
                    start_byte: end,
                    end_byte: length,
                    start_point: Point::new(0, end),
                    end_point: Point::new(0, length),
                },
            ]
        };
        parser
            .set_included_ranges(&ranges(kept_end, kept_start, source.len()))
            .unwrap();
        verify(&parser.parse(&source).unwrap());
        verify(
            &parser
                .parse_with_options(
                    &mut |offset, _| {
                        source.as_bytes()[offset..(offset + 2).min(source.len())].to_vec()
                    },
                    None,
                )
                .unwrap(),
        );

        let units: Vec<_> = source.encode_utf16().collect();
        parser
            .set_included_ranges(&ranges(
                source[..kept_end].encode_utf16().count() * 2,
                source[..kept_start].encode_utf16().count() * 2,
                units.len() * 2,
            ))
            .unwrap();
        verify(
            &parser
                .parse_utf16_le_with_options(
                    &mut |offset, _| units[offset..(offset + 1).min(units.len())].to_vec(),
                    None,
                )
                .unwrap(),
        );
        let big: Vec<_> = units.iter().map(|x| x.to_be()).collect();
        verify(
            &parser
                .parse_utf16_be_with_options(
                    &mut |offset, _| big[offset..(offset + 1).min(big.len())].to_vec(),
                    None,
                )
                .unwrap(),
        );
        let adjacent = "type TT; TT(i);";
        for cut in [6, 10] {
            parser
                .set_included_ranges(&ranges(cut, cut, adjacent.len()))
                .unwrap();
            let tree = parser.parse(adjacent).unwrap();
            assert_eq!(
                tree.root_node().named_child(1).unwrap().kind(),
                "declaration"
            );
        }
    }
}

#[test]
fn test_generated_keywords_preserve_streaming_utf16_and_included_ranges() {
    for (suffix, extras, separator) in [
        ("ascii", "\\s", " "),
        (
            "unicode",
            "[\\s\\u0085\\u200E\\u200F\\u2028\\u2029]",
            "\u{200e}\u{85}\u{200f}\u{2028}\u{2029}",
        ),
    ] {
        let keyword = format!("keyword_{}", "x".repeat(80));
        let grammar = serde_json::json!({
            "name": format!("keyword_input_boundaries_{suffix}"),
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": extras}],
            "rules": {
                "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "STRING", "value": keyword},
                    {"type": "SYMBOL", "name": "identifier"}
                ]}},
                "identifier": {"type": "PATTERN", "value": "[a-z_éū]+"}
            }
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        assert!(
            code.contains(".keyword_lex_table = ts_keyword_lex_table"),
            "{suffix}"
        );
        let languages = [
            get_test_language(&name, &code, None),
            #[cfg(feature = "wasm")]
            super::helpers::fixtures::get_test_language_wasm(&name, &code),
        ];
        for language in languages {
            let mut parser = Parser::new();
            #[cfg(feature = "wasm")]
            if language.is_wasm() {
                parser
                    .set_wasm_store(
                        tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                    )
                    .unwrap();
            }
            parser.set_language(&language).unwrap();
            let long_ident = format!("{keyword}_{}", "z".repeat(48));
            let high_byte_collision = format!("ū{}", &keyword[1..]);
            let source = format!(
                "{separator}{keyword}{separator}{keyword}_suffix{separator}{keyword}é{separator}{high_byte_collision}{separator}{long_ident}"
            );
            let expected = parser.parse(&source).unwrap();
            assert!(!expected.root_node().has_error());
            let streamed = parser
                .parse_with_options(
                    &mut |byte, _| &source.as_bytes()[byte..(byte + 3).min(source.len())],
                    None,
                )
                .unwrap();
            assert_eq!(
                streamed.root_node().to_sexp(),
                expected.root_node().to_sexp()
            );
            assert_eq!(streamed.root_node().child(0).unwrap().kind(), keyword);
            assert_eq!(streamed.root_node().child(1).unwrap().kind(), "identifier");
            assert_eq!(streamed.root_node().child_count(), 5);
            assert_eq!(streamed.root_node().child(2).unwrap().kind(), "identifier");
            assert_eq!(streamed.root_node().child(3).unwrap().kind(), "identifier");
            assert_eq!(streamed.root_node().child(4).unwrap().kind(), "identifier");
            let utf16 = parser
                .parse_utf16_le(source.encode_utf16().collect::<Vec<_>>())
                .unwrap();
            assert_eq!(utf16.root_node().to_sexp(), expected.root_node().to_sexp());
            assert_eq!(utf16.root_node().child(0).unwrap().kind(), keyword);
            let utf16_be = parser
                .parse_utf16_be(source.encode_utf16().map(u16::to_be).collect::<Vec<_>>())
                .unwrap();
            assert_eq!(
                utf16_be.root_node().to_sexp(),
                expected.root_node().to_sexp()
            );
            assert_eq!(parser.parse(b"").unwrap().root_node().child_count(), 0);
            assert_eq!(
                parser
                    .parse_utf16_le([] as [u16; 0])
                    .unwrap()
                    .root_node()
                    .child_count(),
                0
            );
            assert_eq!(
                parser
                    .parse_utf16_be([] as [u16; 0])
                    .unwrap()
                    .root_node()
                    .child_count(),
                0
            );
            let mut malformed = vec![0xff];
            malformed.extend_from_slice(keyword.as_bytes());
            let recovered = parser.parse(&malformed).unwrap();
            assert!(recovered.root_node().has_error());
            let last = recovered.root_node().child_count() - 1;
            assert_eq!(recovered.root_node().child(last).unwrap().kind(), keyword);
            let split = keyword.len() / 2;
            let excluded = format!("{}@@@@@{}", &keyword[..split], &keyword[split..]);
            parser
                .set_included_ranges(&[
                    Range {
                        start_byte: 0,
                        end_byte: split,
                        start_point: Point::new(0, 0),
                        end_point: Point::new(0, split),
                    },
                    Range {
                        start_byte: split + 5,
                        end_byte: excluded.len(),
                        start_point: Point::new(0, split + 5),
                        end_point: Point::new(0, excluded.len()),
                    },
                ])
                .unwrap();
            let tree = parser.parse(&excluded).unwrap();
            assert!(!tree.root_node().has_error());
            let node = tree.root_node().child(0).unwrap();
            assert_eq!(node.kind(), keyword);
            assert_eq!(node.byte_range(), 0..excluded.len());

            parser
                .set_included_ranges(&[
                    Range {
                        start_byte: 0,
                        end_byte: split * 2,
                        start_point: Point::new(0, 0),
                        end_point: Point::new(0, split * 2),
                    },
                    Range {
                        start_byte: (split + 5) * 2,
                        end_byte: excluded.len() * 2,
                        start_point: Point::new(0, (split + 5) * 2),
                        end_point: Point::new(0, excluded.len() * 2),
                    },
                ])
                .unwrap();
            let excluded_le = parser
                .parse_utf16_le(excluded.encode_utf16().map(u16::to_le).collect::<Vec<_>>())
                .unwrap();
            assert_eq!(excluded_le.root_node().child(0).unwrap().kind(), keyword);
            let excluded_be = parser
                .parse_utf16_be(excluded.encode_utf16().map(u16::to_be).collect::<Vec<_>>())
                .unwrap();
            assert_eq!(excluded_be.root_node().child(0).unwrap().kind(), keyword);

            let mut embedded = String::new();
            let mut ranges = Vec::new();
            let mut expected_tokens = Vec::new();
            for i in 0..64 {
                embedded.push_str("@@@@@");
                let start = embedded.len();
                let token = if i % 2 == 0 {
                    keyword.clone()
                } else {
                    format!("{keyword}_suffix")
                };
                embedded.push_str(&token);
                if i != 63 {
                    embedded.push(' ');
                }
                let end = embedded.len();
                ranges.push(Range {
                    start_byte: start,
                    end_byte: end,
                    start_point: Point::new(0, start),
                    end_point: Point::new(0, end),
                });
                expected_tokens.push((start, token));
            }
            parser.set_included_ranges(&ranges).unwrap();
            let tree = parser.parse(&embedded).unwrap();
            assert!(!tree.root_node().has_error());
            assert_eq!(
                tree.root_node().child_count() as usize,
                expected_tokens.len()
            );
            for (i, (start, token)) in expected_tokens.iter().enumerate() {
                let node = tree.root_node().child(i as u32).unwrap();
                assert_eq!(
                    node.kind(),
                    if i % 2 == 0 { &keyword } else { "identifier" }
                );
                assert_eq!(node.byte_range(), *start..start + token.len());
            }
        }
    }
}

#[test]
fn test_large_generated_lexers_preserve_keywords_and_identifier_boundaries() {
    for (suffix_length, separate_keywords) in [(40, false), (80, false), (80, true)] {
        let keywords = (0..64)
            .map(|i| format!("keyword_{i:04}_{}", "x".repeat(suffix_length)))
            .collect::<Vec<_>>();
        let mut members = keywords
            .iter()
            .map(|word| serde_json::json!({"type": "STRING", "value": word}))
            .collect::<Vec<_>>();
        members.push(serde_json::json!({"type": "SYMBOL", "name": "identifier"}));
        let mut grammar = serde_json::json!({
            "name": format!("large_lexer_{suffix_length}_{separate_keywords}"),
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": members}},
                "identifier": {"type": "PATTERN", "value": "[a-z_][a-z_0-9]*"}
            }
        });
        if separate_keywords {
            grammar
                .as_object_mut()
                .unwrap()
                .insert("word".into(), serde_json::json!("identifier"));
        }
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        assert!(code.contains("static const uint16_t ts_lex_table[]"));
        for section in code.split("\nstatic const uint16_t ").skip(1) {
            if section.starts_with("ts_lex_table[") || section.starts_with("ts_keyword_lex_table[")
            {
                let body = section.split_once("};").unwrap().0;
                assert!(
                    body.len() <= 512 * 1024,
                    "generated lexer table is too large: {} bytes",
                    body.len()
                );
            }
        }
        let languages = [
            get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER),
            #[cfg(feature = "wasm")]
            super::helpers::fixtures::get_test_language_wasm(&name, &code),
        ];
        for language in languages {
            let mut parser = Parser::new();
            #[cfg(feature = "wasm")]
            if language.is_wasm() {
                parser
                    .set_wasm_store(
                        tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                    )
                    .unwrap();
            }
            parser.set_language(&language).unwrap();
            let source = format!(
                "{} {}_suffix {}9",
                keywords.join(" "),
                keywords[0],
                keywords.last().unwrap()
            );
            let tree = parser.parse(&source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error());
            assert_eq!(root.child_count() as usize, keywords.len() + 2);
            assert_eq!(root.to_sexp(), "(source_file (identifier) (identifier))");
            let mut offset = 0;
            for (i, keyword) in keywords.iter().enumerate() {
                let node = root.child(i as u32).unwrap();
                assert_eq!(node.kind(), keyword);
                assert_eq!(node.byte_range(), offset..offset + keyword.len());
                offset += keyword.len() + 1;
            }
            let source = format!("{}_suffix{}", keywords[0], &source[keywords[0].len()..]);
            let tree = parser.parse(&source).unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (identifier) (identifier) (identifier))"
            );
            assert!(!tree.root_node().has_error());
        }
    }
}

#[test]
fn test_wide_generated_lexers_preserve_tokens() {
    // The punctuation tokens make "no transition" the default action of every keyword state, so each
    // state stores all identifier classes as exceptions and the comb outgrows 16-bit bases.
    const PUNCTUATION: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^`{|}~";
    let letter = |i: usize| char::from(b'a' + (i % 26) as u8);
    let keywords = (0..64)
        .map(|i| {
            let suffix = (0..40).map(|j| letter(i + j)).collect::<String>();
            format!("{}{}{suffix}", letter(i / 26), letter(i))
        })
        .collect::<Vec<_>>();
    let mut members = keywords
        .iter()
        .map(|word| serde_json::json!({"type": "STRING", "value": word}))
        .chain(
            PUNCTUATION
                .chars()
                .map(|c| serde_json::json!({"type": "STRING", "value": c})),
        )
        .collect::<Vec<_>>();
    members.push(serde_json::json!({"type": "SYMBOL", "name": "identifier"}));
    let grammar = serde_json::json!({
        "name": "wide_lexer",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": members}},
            "identifier": {"type": "PATTERN", "value": "[a-zé日本語]+"}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let header = code
        .split_once("static const uint16_t ts_lex_table[] = {")
        .unwrap()
        .1
        .split(',')
        .take(7)
        .map(|word| word.trim().parse::<u16>().unwrap())
        .collect::<Vec<_>>();
    assert_ne!(
        header[6] & 0x4000,
        0,
        "the lexer table must use 32-bit comb bases"
    );
    let languages = [
        get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm(&name, &code),
    ];
    let tokens = keywords
        .iter()
        .map(|keyword| (keyword.clone(), keyword.clone()))
        .chain([
            (format!("{}é", keywords[1]), "identifier".to_string()),
            ("(".to_string(), "(".to_string()),
            (
                format!("{}日本語", &keywords[2][..20]),
                "identifier".to_string(),
            ),
            (format!("café{}", keywords[3]), "identifier".to_string()),
        ])
        .collect::<Vec<_>>();
    let source = tokens
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let utf16 = source.encode_utf16().map(u16::to_le).collect::<Vec<_>>();
    for language in languages {
        let mut parser = Parser::new();
        #[cfg(feature = "wasm")]
        if language.is_wasm() {
            parser
                .set_wasm_store(
                    tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                )
                .unwrap();
        }
        parser.set_language(&language).unwrap();
        for (tree, is_utf16) in [
            (parser.parse(&source).unwrap(), false),
            (parser.parse_utf16_le(&utf16).unwrap(), true),
        ] {
            let root = tree.root_node();
            assert!(!root.has_error());
            let mut cursor = root.walk();
            let mut offset = 0;
            for ((text, kind), node) in tokens.iter().zip(root.children(&mut cursor)) {
                let len = if is_utf16 {
                    text.encode_utf16().count() * 2
                } else {
                    text.len()
                };
                assert_eq!(
                    (node.kind(), node.byte_range()),
                    (kind.as_str(), offset..offset + len)
                );
                offset += len + if is_utf16 { 2 } else { 1 };
            }
            assert_eq!(root.child_count() as usize, tokens.len());
        }
    }
}

#[test]
fn test_generated_accepting_loops_preserve_token_boundaries() {
    let grammar = r#"{
        "name": "accepting_loop_boundaries",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "identifier"},
                {"type": "SYMBOL", "name": "number"}
            ]}},
            "identifier": {"type": "PATTERN", "value": "[_\\p{XID_Start}][_\\p{XID_Continue}]*"},
            "number": {"type": "PATTERN", "value": "[0-9]+(\\.[0-9]+)?"}
        }
    }"#;
    let (name, code) = generate_parser(grammar).unwrap();
    let languages = [
        get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm(&name, &code),
    ];
    for language in languages {
        let mut parser = Parser::new();
        #[cfg(feature = "wasm")]
        if language.is_wasm() {
            parser
                .set_wasm_store(
                    tree_sitter::WasmStore::new(&super::helpers::fixtures::ENGINE).unwrap(),
                )
                .unwrap();
        }
        parser.set_language(&language).unwrap();
        let identifier = "café日本語".repeat(64);
        let number = format!("{}.45", "123".repeat(64));
        let source = format!("{identifier} {number}");
        let expected = "(source_file (identifier) (number))";
        let tree = parser.parse(&source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected);
        assert_eq!(
            tree.root_node().named_child(0).unwrap().byte_range(),
            0..identifier.len()
        );
        assert_eq!(
            tree.root_node().named_child(1).unwrap().byte_range(),
            identifier.len() + 1..source.len()
        );
        let utf16 = source.encode_utf16().collect::<Vec<_>>();
        let tree = parser.parse_utf16_le(&utf16).unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected);
        assert_eq!(tree.root_node().end_byte(), utf16.len() * 2);

        for source in ["123.", "123.a", "123.\0"] {
            let tree = parser.parse(source).unwrap();
            assert!(tree.root_node().has_error());
            let number = tree.root_node().named_child(0).unwrap();
            assert_eq!(number.kind(), "number");
            assert_eq!(number.byte_range(), 0..3);
        }

        let source = "abc GAP 123.45";
        parser
            .set_included_ranges(&[
                Range {
                    start_byte: 0,
                    end_byte: 3,
                    start_point: Point::new(0, 0),
                    end_point: Point::new(0, 3),
                },
                Range {
                    start_byte: 7,
                    end_byte: source.len(),
                    start_point: Point::new(0, 7),
                    end_point: Point::new(0, source.len()),
                },
            ])
            .unwrap();
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected);
        assert_eq!(tree.root_node().named_child(0).unwrap().byte_range(), 0..3);
        assert_eq!(
            tree.root_node().named_child(1).unwrap().byte_range(),
            8..source.len()
        );
    }
}

#[test]
fn test_generated_unicode_identifiers_with_utf8_and_utf16() {
    let (name, code) = generate_parser(
        r#"{
        "name": "unicode_identifiers",
        "extras": [],
        "rules": {
            "identifier": {"type": "PATTERN", "value": "[_\\p{XID_Start}][_\\p{XID_Continue}]*"}
        }
    }"#,
    )
    .unwrap();
    let language = get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for source in ["_name", "café", "日本語", "𝔘nicode", "e\u{301}"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(identifier)");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().end_byte(), source.len());
        let source = source.encode_utf16().collect::<Vec<_>>();
        let tree = parser.parse_utf16_le(&source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(identifier)");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().end_byte(), source.len() * 2);
    }
    for source in [b"\0".as_slice(), b"\xff", "😀".as_bytes(), b"~"] {
        assert!(parser.parse(source).unwrap().root_node().has_error());
    }
}

#[test]
fn test_generated_lexer_rejects_malformed_encodings_across_max_codepoint_classes() {
    for (suffix, pattern, valid_sample) in [
        ("non_ascii", "[^\\x00-\\x7f]+", "é\u{10ffff}"),
        ("astral", "[\\U00010000-\\U0010ffff]+", "😀\u{10ffff}"),
        ("non_newline", "[^\\n]+", "ok\u{10ffff}"),
    ] {
        let grammar = serde_json::json!({
            "name": format!("decode_error_{suffix}"),
            "extras": [],
            "rules": {
                "document": {"type": "PATTERN", "value": pattern}
            }
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let language =
            get_test_language_with_header(&name, &code, tree_sitter_generate::PARSER_HEADER);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();

        let valid = parser.parse(valid_sample).unwrap();
        assert!(!valid.root_node().has_error(), "{suffix}");
        assert_eq!(valid.root_node().to_sexp(), "(document)", "{suffix}");
        assert_eq!(valid.root_node().end_byte(), valid_sample.len());

        let mut valid_then_bad = valid_sample.as_bytes().to_vec();
        valid_then_bad.push(0xff);
        for malformed in [
            b"\xff".as_slice(),
            b"\xc3",
            b"\xc0\xaf",
            valid_then_bad.as_slice(),
        ] {
            let tree = parser.parse(malformed).unwrap();
            assert!(
                tree.root_node().has_error(),
                "{suffix} accepted {malformed:?}"
            );
            assert_eq!(tree.root_node().end_byte(), malformed.len());
        }

        struct ErrorDecoder;
        impl tree_sitter::Decode for ErrorDecoder {
            fn decode(bytes: &[u8]) -> (i32, u32) {
                if bytes.is_empty() {
                    (0, 0)
                } else if bytes[0] == 0xff {
                    (-1, 1)
                } else {
                    (0x11_0000, 1)
                }
            }
        }
        for raw in [[0xffu8].as_slice(), [0xfeu8].as_slice()] {
            let tree = parser
                .parse_custom_encoding::<ErrorDecoder, _, _>(
                    &mut |offset, _| raw.get(offset..).unwrap_or(&[]),
                    None,
                )
                .unwrap();
            assert!(
                tree.root_node().has_error(),
                "{suffix} accepted custom {raw:?}"
            );
            assert_eq!(tree.root_node().end_byte(), raw.len());
        }
    }
}

#[test]
fn test_generated_lexer_character_boundaries() {
    let ascii_literals = [
        "z9", "a0", "t8", "b1", "r7", "d2", "p6", "f3", "n5", "h4", "c5", "e6", "g7", "i8", "j9",
        "k0",
    ];
    let mut mixed_literals = ascii_literals.to_vec();
    mixed_literals.extend(["\u{a0}0", "\u{ffff}1", "\u{1f600}2", "\\\0"]);
    for (suffix, literals) in [
        ("mixed", mixed_literals.as_slice()),
        ("ascii", ascii_literals.as_slice()),
    ] {
        let mut alternatives = literals
            .iter()
            .map(|literal| serde_json::json!({"type": "STRING", "value": literal}))
            .collect::<Vec<_>>();
        alternatives.push(serde_json::json!({"type": "SYMBOL", "name": "word"}));
        let grammar = serde_json::json!({
            "name": format!("lexer_character_boundaries_{suffix}"),
            "extras": [],
            "rules": {
                "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "item"}},
                "item": {"type": "CHOICE", "members": alternatives},
                "word": {"type": "PATTERN", "value": "[acegikmoqsuwy\\u0080\\u0100\\u0370\\u2000\\u3042\\U0001f600]+"}
            }
        });
        let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
        let language =
            get_test_language_with_header(&name, &parser_code, tree_sitter_generate::PARSER_HEADER);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();

        for &literal in literals {
            let tree = parser.parse(literal).unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (item))",
                "{literal:?}"
            );
            assert!(!tree.root_node().has_error(), "{literal:?}");
            assert_eq!(tree.root_node().end_byte(), literal.len());
        }
        for word in [
            "acegikmoqsuwy",
            "\u{80}\u{100}\u{370}\u{2000}\u{3042}\u{1f600}",
        ] {
            let expected = "(source_file (item (word)))";
            let tree = parser.parse(word).unwrap();
            assert_eq!(tree.root_node().to_sexp(), expected);
            assert!(!tree.root_node().has_error());
            assert_eq!(tree.root_node().end_byte(), word.len());
            let utf16 = word.encode_utf16().collect::<Vec<_>>();
            let tree = parser.parse_utf16_le(&utf16).unwrap();
            assert_eq!(tree.root_node().to_sexp(), expected);
            assert!(!tree.root_node().has_error());
            assert_eq!(tree.root_node().end_byte(), utf16.len() * 2);
        }
        for invalid in [
            "b",
            "z",
            "\0",
            "\\",
            "\u{7f}",
            "\u{81}",
            "\u{101}",
            "\u{1f601}",
        ] {
            let tree = parser.parse(invalid).unwrap();
            assert!(tree.root_node().has_error(), "{invalid:?}");
        }

        for literal in literals {
            let source = format!("{literal}b1d2f3h4");
            let tree = parser.parse(&source).unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (item) (item) (item) (item) (item))"
            );
            assert!(!tree.root_node().has_error());
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

#[test]
fn test_header_override_does_not_reuse_another_headers_library() {
    let grammar = serde_json::json!({
        "name": "header_override_cache",
        "rules": {"program": {"type": "STRING", "value": "x"}}
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let header = tree_sitter_generate::PARSER_HEADER;
    let mut parser = Parser::new();
    for language in [
        get_test_language(&name, &parser_code, None),
        get_test_language_with_header(&name, &parser_code, header),
    ] {
        parser.set_language(&language).unwrap();
        let tree = parser.parse("x").unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(program)");
        assert!(!tree.root_node().has_error());
    }
    let broken_header = format!("{header}\n#error requested_header_must_be_used\n");
    for _ in 0..2 {
        assert!(
            std::panic::catch_unwind(|| {
                get_test_language_with_header(&name, &parser_code, &broken_header)
            })
            .is_err()
        );
        let language = get_test_language_with_header(&name, &parser_code, header);
        parser.set_language(&language).unwrap();
        assert_eq!(
            parser.parse("x").unwrap().root_node().to_sexp(),
            "(program)"
        );
    }
}

#[test]
fn test_character_set_constants_do_not_shadow_grammar_symbols() {
    let names = [
        "word_character_set_1",
        "word_character_set_1_ascii",
        "ts_lex_sym_word_character_set_1_ascii",
    ];
    let mut rules = serde_json::Map::new();
    rules.insert(
        "source_file".into(),
        serde_json::json!({"type": "REPEAT", "content": {"type": "SYMBOL", "name": "item"}}),
    );
    rules.insert(
        "item".into(),
        serde_json::json!({"type": "CHOICE", "members": std::iter::once("word").chain(names).map(|name| {
            serde_json::json!({"type": "SYMBOL", "name": name})
        }).collect::<Vec<_>>()}),
    );
    rules.insert(
        "word".into(),
        serde_json::json!({"type": "PATTERN", "value": "[acegikmoqsuwy\\u0080\\u0100\\u0370\\u2000\\u3042\\U0001f600]+"}),
    );
    for (name, value) in names.into_iter().zip(["!", "?", "#"]) {
        rules.insert(
            name.into(),
            serde_json::json!({"type": "STRING", "value": value}),
        );
    }
    let grammar =
        serde_json::json!({"name": "character_set_symbol_collision", "extras": [], "rules": rules});
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language =
        get_test_language_with_header(&name, &parser_code, tree_sitter_generate::PARSER_HEADER);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let source = "ace!?#あ😀";
    let tree = parser.parse(source).unwrap();
    let root = tree.root_node();
    assert!(!root.has_error());
    assert_eq!(root.end_byte(), source.len());
    assert_eq!(
        root.to_sexp(),
        "(source_file (item (word)) (item (word_character_set_1)) (item (word_character_set_1_ascii)) (item (ts_lex_sym_word_character_set_1_ascii)) (item (word)))"
    );
}

#[test]
fn test_generated_symbol_identifiers_with_colliding_names_and_suffixes() {
    let names = [
        "α", "u03b12", "u03b1", " α", "u03b122", "u03b12 ", "α ", "  α",
    ];
    let mut rules = serde_json::Map::new();
    rules.insert(
        "program".into(),
        serde_json::json!({
            "type": "SEQ", "members": names.iter().map(|name| serde_json::json!({
                "type": "SYMBOL", "name": name
            })).collect::<Vec<_>>()
        }),
    );
    for (name, value) in names.iter().zip("abcdefgh".chars()) {
        rules.insert(
            (*name).into(),
            serde_json::json!({"type": "STRING", "value": value.to_string()}),
        );
    }
    let grammar = serde_json::json!({"name": "colliding_symbol_identifiers", "rules": rules});
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language(&name, &parser_code, None);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let tree = parser.parse("abcdefgh").unwrap();
    let root = tree.root_node();
    assert!(!root.has_error());
    assert_eq!(root.end_byte(), 8);
    let mut cursor = root.walk();
    assert_eq!(
        root.named_children(&mut cursor)
            .map(|node| node.kind())
            .collect::<Vec<_>>(),
        names
    );
}

#[test]
fn test_anonymous_external_pattern_used_as_extra() {
    for external_count in [1, 2] {
        for with_immediate in [false, true] {
            let externals = ["\\n", "\\s"][..external_count]
                .iter()
                .map(|value| serde_json::json!({"type": "PATTERN", "value": value}))
                .collect::<Vec<_>>();
            let grammar = serde_json::json!({
                "name": format!("anonymous_external_extra_{with_immediate}_{external_count}"),
                "externals": externals,
                "extras": [{"type": "PATTERN", "value": "\\n"}],
                "rules": {
                    "source_file": {"type": "REPEAT", "content": if with_immediate {
                        serde_json::json!({"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "a"}})
                    } else {
                        serde_json::json!({"type": "STRING", "value": "a"})
                    }}
                }
            });
            let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
            let language = get_test_language_with_declining_scanner(&name, &parser_code);
            let mut parser = Parser::new();
            parser.set_language(&language).unwrap();
            for source in ["", "a", "\na\na\n", "\n\n"] {
                let tree = parser.parse(source).unwrap();
                let root = tree.root_node();
                assert_eq!(
                    root.has_error(),
                    with_immediate && source.contains('\n'),
                    "{source:?}"
                );
                assert_eq!(root.end_byte(), source.len(), "{source:?}");
                if !root.has_error() {
                    assert_eq!(
                        root.children(&mut root.walk())
                            .filter(|node| node.kind() == "a")
                            .count(),
                        source.matches('a').count(),
                        "{source:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn test_immediate_token_alternatives_after_extras() {
    let grammar = serde_json::json!({
        "name": "immediate_alternatives_after_extras",
        "extras": [{"type": "PATTERN", "value": "\\s"}, {"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "item"}},
            "item": {"type": "SEQ", "members": [
                {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "word"},
                    {"type": "SYMBOL", "name": "joined"}
                ]},
                {"type": "STRING", "value": ";"}
            ]},
            "word": {"type": "PATTERN", "value": "[a-z]+"},
            "joined": {"type": "IMMEDIATE_TOKEN", "content": {"type": "PATTERN", "value": "[a-z]+!"}},
            "comment": {"type": "CHOICE", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "["},
                    {"type": "STRING", "value": "]"}
                ]}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for prefix in ["", "#", "##", "[]", "[][]", " ", "# "] {
            let tree = parser.parse(format!("{prefix}x!; b;")).unwrap();
            assert_eq!(
                tree.root_node().has_error(),
                !prefix.is_empty(),
                "{prefix:?}"
            );
        }
    }
}

#[test]
fn test_shared_extra_with_mixed_immediate_syntax() {
    let grammar = serde_json::json!({
        "name": "shared_extra_with_mixed_immediate_syntax",
        "externals": [{"type": "PATTERN", "value": "\\n"}],
        "extras": [{"type": "PATTERN", "value": "\\n"}],
        "rules": {
            "source_file": {"type": "SEQ", "members": [
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "x"}},
                {"type": "CHOICE", "members": [{"type": "SYMBOL", "name": "other"}, {"type": "BLANK"}]}
            ]},
            "other": {"type": "PATTERN", "value": "[a-z]+"}
        }
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language_with_declining_scanner(&name, &parser_code);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for source in ["x", "xy", "\nx", "\nxy"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(
            tree.root_node().has_error(),
            source.starts_with('\n'),
            "{source:?}"
        );
        assert_eq!(tree.root_node().end_byte(), source.len());
    }
}

#[test]
fn test_shared_extra_with_immediate_alternative() {
    let grammar = serde_json::json!({
        "name": "shared_extra_with_immediate_alternative",
        "externals": [{"type": "PATTERN", "value": "\\n"}],
        "extras": [{"type": "PATTERN", "value": "\\n"}],
        "rules": {"source_file": {"type": "CHOICE", "members": [
            {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "x"}},
            {"type": "STRING", "value": "y"}
        ]}}
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language_with_declining_scanner(&name, &parser_code);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for (source, has_error) in [("x", false), ("y", false), ("\nx", true), ("\ny", false)] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().has_error(), has_error, "{source:?}");
        assert_eq!(tree.root_node().end_byte(), source.len());
    }
}

#[test]
fn test_external_block_comment_recovery() {
    let grammar = serde_json::json!({
        "name": "comment_recovery",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "externals": [{"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "document": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "statement"},
                {"type": "SYMBOL", "name": "comment"},
                {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "x"},
                    {"type": "STRING", "value": "/"},
                    {"type": "STRING", "value": "x"}
                ]}
            ]}},
            "statement": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "int"},
                {"type": "PATTERN", "value": "[a-z]+"},
                {"type": "STRING", "value": ";"}
            ]}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("scanner.c"),
        r#"
#include "tree_sitter/parser.h"
void *tree_sitter_comment_recovery_external_scanner_create(void) { return NULL; }
void tree_sitter_comment_recovery_external_scanner_destroy(void *p) {}
unsigned tree_sitter_comment_recovery_external_scanner_serialize(void *p, char *b) { return 0; }
void tree_sitter_comment_recovery_external_scanner_deserialize(void *p, const char *b, unsigned n) {}
bool tree_sitter_comment_recovery_external_scanner_scan(void *p, TSLexer *lexer, const bool *valid) {
  while (lexer->lookahead == ' ') lexer->advance(lexer, true);
  if (!valid[0] || lexer->lookahead != '/') return false;
  lexer->advance(lexer, false);
  if (lexer->lookahead != '*') return false;
  lexer->advance(lexer, false);
  bool doc = lexer->lookahead == '*';
  uint32_t stops = TSCommentStopLF | (doc ? TSCommentStopCR | TSCommentStopLS : 0);
  TSBlockCommentResult result = lexer->scan_block_comment(lexer, stops);
  lexer->result_symbol = 0;
  return result == TSBlockCommentClosed || (doc && result == TSBlockCommentUnterminated);
}
"#,
    )
    .unwrap();
    for mut parser in parsers_for_languages([
        get_test_language(&name, &code, Some(directory.path())),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm_with_scanner(
            &name,
            &code,
            Some(directory.path()),
        ),
    ]) {
        let mut previous_reads = 0;
        for count in [512, 1024, 2048] {
            let input = format!("{}\nint kept;", "/* \r".repeat(count));
            let mut reads = 0;
            let tree = parser
                .parse_with_options(
                    &mut |offset, _| {
                        reads += 1;
                        &input.as_bytes()[offset..(offset + 64).min(input.len())]
                    },
                    None,
                )
                .unwrap();
            assert!(tree.root_node().has_error());
            if previous_reads > 0 {
                assert!(
                    reads < 3 * previous_reads,
                    "{count} openers took {reads} reads"
                );
            }
            previous_reads = reads;
        }
        for log in [false, true] {
            if log {
                parser.set_logger(Some(Box::new(|_, _| {})));
            }
            for separator in ['\r', '\u{2028}'] {
                let input = format!(
                    "/*{:300}int first; /**{:32}{separator}int second;{separator}int third;\nint fourth;",
                    "", ""
                );
                let tree = parser.parse(&input).unwrap();
                let root = tree.root_node();
                assert!(root.has_error());
                let statements = root
                    .named_children(&mut root.walk())
                    .filter(|node| node.kind() == "statement")
                    .map(|node| &input[node.byte_range()])
                    .collect::<Vec<_>>();
                assert_eq!(
                    statements,
                    ["int first;", "int second;", "int third;", "int fourth;"],
                    "{}",
                    root.to_sexp()
                );
            }
            let tree = parser.parse("/**bad\nint kept;").unwrap();
            let root = tree.root_node();
            assert!(root.has_error());
            assert_eq!(root.named_child(0).unwrap().byte_range(), 0..6);
            assert_first_named_token(&mut parser, "/**\n***/int kept;", "comment", 0..8);
        }
    }
}

#[test]
fn test_external_extra_updates_scanner_state() {
    let grammar = serde_json::json!({
        "name": "external_extra_updates_state",
        "externals": [
            {"type": "PATTERN", "value": "\\n"},
            {"type": "SYMBOL", "name": "_after_extra"}
        ],
        "extras": [{"type": "PATTERN", "value": "\\n"}],
        "rules": {"source_file": {"type": "SEQ", "members": [
            {"type": "STRING", "value": "a"},
            {"type": "SYMBOL", "name": "_after_extra"}
        ]}}
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language_with_scanner(
        &name,
        &parser_code,
        r#"
#include "tree_sitter/parser.h"
#include <stdlib.h>
void *tree_sitter_GRAMMAR_external_scanner_create(void) { return calloc(1, sizeof(bool)); }
void tree_sitter_GRAMMAR_external_scanner_destroy(void *payload) { free(payload); }
unsigned tree_sitter_GRAMMAR_external_scanner_serialize(void *payload, char *buffer) {
  buffer[0] = *(bool *)payload;
  return 1;
}
void tree_sitter_GRAMMAR_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  *(bool *)payload = length > 0 && buffer[0];
}
bool tree_sitter_GRAMMAR_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  if (valid_symbols[0] && lexer->lookahead == '\n') {
    lexer->advance(lexer, false);
    lexer->mark_end(lexer);
    *(bool *)payload = true;
    lexer->result_symbol = 0;
    return true;
  }
  if (valid_symbols[1] && *(bool *)payload) {
    *(bool *)payload = false;
    lexer->result_symbol = 1;
    return true;
  }
  return false;
}
"#,
    );
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for source in ["\na", "\n\na", "a"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().has_error(), source == "a", "{source:?}");
        assert_eq!(tree.root_node().end_byte(), source.len());
    }
}

#[test]
fn test_literal_token_with_overlapping_external_extra_pattern() {
    let grammar = serde_json::json!({
        "name": "literal_token_with_overlapping_external_extra_pattern",
        "externals": [{"type": "PATTERN", "value": "a"}],
        "extras": [{"type": "PATTERN", "value": "a"}],
        "rules": {"source_file": {"type": "REPEAT", "content": {"type": "STRING", "value": "a"}}}
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language_with_declining_scanner(&name, &parser_code);
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for source in ["a", "aa", "aaa"] {
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source:?}");
        let children = root.children(&mut root.walk()).collect::<Vec<_>>();
        assert_eq!(children.len(), 1, "{source:?}");
        assert_eq!(children[0].kind(), "a");
        assert_eq!(children[0].byte_range(), source.len() - 1..source.len());
        assert_eq!(root.end_byte(), source.len());
    }
}

#[test]
fn test_immediate_token_with_overlapping_external_extra_pattern() {
    let grammar = serde_json::json!({
        "name": "overlapping_anonymous_external_extra",
        "externals": [{"type": "PATTERN", "value": "a"}],
        "extras": [{"type": "PATTERN", "value": "a"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {
                "type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "ab"}
            }}
        }
    });
    let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    for mut parser in parsers_for_languages([
        get_test_language_with_declining_scanner(&name, &parser_code),
        #[cfg(feature = "wasm")]
        get_test_language_wasm_with_declining_scanner(&name, &parser_code),
    ]) {
        for source in ["", "ab", "abab", "aab", "a"] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert_eq!(root.has_error(), source == "aab", "{source:?}");
            assert_eq!(root.end_byte(), source.len(), "{source:?}");
        }
    }
}

#[test]
fn test_immediate_token_with_reused_anonymous_extra_pattern() {
    for with_external in [false, true] {
        let grammar = serde_json::json!({
            "name": format!("reused_anonymous_extra_{with_external}"),
            "externals": if with_external { vec![serde_json::json!({"type": "PATTERN", "value": "\\s"})] } else { vec![] },
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {
                    "type": "SEQ",
                    "members": [
                        {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "x"}},
                        {"type": "CHOICE", "members": [
                            {"type": "PATTERN", "value": "\\s"},
                            {"type": "BLANK"}
                        ]}
                    ]
                }
            }
        });
        let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
        let language = get_test_language_with_declining_scanner(&name, &parser_code);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();

        for source in ["x", "x ", "x\n"] {
            let tree = parser.parse(source).unwrap();
            assert!(!tree.root_node().has_error(), "{source:?}");
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
        for source in [" x", "\tx", "\nx", " x "] {
            let tree = parser.parse(source).unwrap();
            assert!(tree.root_node().has_error(), "{source:?}");
        }
    }
}

const DECLINING_SCANNER: &str = r#"
#include "tree_sitter/parser.h"
void *tree_sitter_GRAMMAR_external_scanner_create(void) { return NULL; }
void tree_sitter_GRAMMAR_external_scanner_destroy(void *payload) {}
unsigned tree_sitter_GRAMMAR_external_scanner_serialize(void *payload, char *buffer) { return 0; }
void tree_sitter_GRAMMAR_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {}
bool tree_sitter_GRAMMAR_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) { return false; }
"#;

fn get_test_language_with_declining_scanner(
    name: &str,
    parser_code: &str,
) -> tree_sitter::Language {
    get_test_language_with_scanner(name, parser_code, DECLINING_SCANNER)
}

#[cfg(feature = "wasm")]
fn get_test_language_wasm_with_declining_scanner(
    name: &str,
    parser_code: &str,
) -> tree_sitter::Language {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scanner.c"),
        DECLINING_SCANNER.replace("GRAMMAR", name),
    )
    .unwrap();
    super::helpers::fixtures::get_test_language_wasm_with_scanner(
        name,
        parser_code,
        Some(fixture.path()),
    )
}

fn get_test_language_with_scanner(
    name: &str,
    parser_code: &str,
    scanner: &str,
) -> tree_sitter::Language {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scanner.c"),
        scanner.replace("GRAMMAR", name),
    )
    .unwrap();
    get_test_language(name, parser_code, Some(fixture.path()))
}

#[test]
fn test_regex_extra_preserves_matching_named_token() {
    for (suffix, token_name) in [("named", "comment"), ("hidden", "_comment")] {
        let grammar = serde_json::json!({
            "name": format!("matching_declared_extra{suffix}"),
            "extras": [
                {"type": "PATTERN", "value": "\\s"},
                {"type": "PATTERN", "value": "#.*"}
            ],
            "rules": {
                "program": {
                    "type": "SEQ",
                    "members": [
                        {"type": "STRING", "value": "x"},
                        {"type": "CHOICE", "members": [
                            {"type": "SYMBOL", "name": token_name},
                            {"type": "BLANK"}
                        ]},
                        {"type": "STRING", "value": "y"}
                    ]
                },
                token_name: {"type": "PATTERN", "value": "#.*"}
            }
        });
        let (name, parser_code) = generate_parser(&grammar.to_string()).unwrap();
        let language = get_test_language(&name, &parser_code, None);
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse("x # hi\ny # there\n").unwrap();
        assert!(!tree.root_node().has_error());
        let expected = if token_name == "comment" {
            "(program (comment) (comment))"
        } else {
            "(program)"
        };
        assert_eq!(tree.root_node().to_sexp(), expected);
    }
}

#[test]
fn test_nonterminal_extras_preserve_eof_gated_reductions() {
    let grammar = serde_json::json!({
        "name": "eof_gated_extra",
        "extras": [{"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "source_file": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "ended"},
                {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "ended"},
                    {"type": "STRING", "value": "b"}
                ]}
            ]},
            "ended": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "a"},
                {"type": "EOF"}
            ]},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "/*"},
                {"type": "STRING", "value": "*/"}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for source in ["a", "a/**/"] {
            let tree = parser.parse(source).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
        }
        for source in ["ab", "a/**/b", "a/**//**/b"] {
            let tree = parser.parse(source).unwrap();
            assert!(tree.root_node().has_error(), "{source}");
        }
    }
}

#[test]
fn test_parsing_empty_input_with_a_named_eof_rule() {
    let grammar = serde_json::json!({
        "name": "named_eof_empty_input",
        "rules": {
            "document": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "("},
                {"type": "SYMBOL", "name": "end"}
            ]},
            "end": {"type": "EOF"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        let tree = parser.parse("").unwrap();
        assert_eq!(tree.root_node().end_byte(), 0);
    }
}

#[test]
fn test_completed_nodes_before_unfinished_nonterminal_extras() {
    let languages = [
        get_test_fixture_language("unfinished_nonterminal_extra"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("unfinished_nonterminal_extra"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for suffix in ["", " */", " */ item x;"] {
            let source = format!("/// documentation\n/* comment{suffix}");
            let tree = parser.parse(&source).unwrap();
            let actual = tree.root_node().to_sexp();
            assert!(
                actual.contains("(documentation (doc_text))"),
                "{source}: {actual}"
            );
            assert_eq!(tree.root_node().has_error(), !suffix.ends_with("item x;"));
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

#[test]
fn test_recovery_allocation_growth_with_repeated_errors() {
    let cases = [
        (
            get_test_fixture_language("recovery_extra_groups"),
            "a{",
            "b:/*{*/?",
            "}tail;",
            "tail",
            "tail;",
        ),
        (
            get_language("c-sharp"),
            "",
            "#pragma warning disable X #:x\n",
            "class C {}",
            "class_declaration",
            "class C {}",
        ),
    ];
    for (language, prefix, fragment, suffix, kind, text) in cases {
        let mut sizes = Vec::new();
        for repetitions in [200, 2_000] {
            let source = format!("{prefix}{}{suffix}", fragment.repeat(repetitions));
            let ((), bytes) = allocations::record_allocated_bytes(|| {
                let mut parser = Parser::new();
                parser.set_language(&language).unwrap();
                let tree = parser.parse(&source).unwrap();
                let root = tree.root_node();
                assert!(root.has_error());
                crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
                let mut cursor = root.walk();
                let sentinel = root
                    .named_children(&mut cursor)
                    .find(|node| node.kind() == kind)
                    .unwrap_or_else(|| panic!("{}", root.to_sexp()));
                assert_eq!(sentinel.utf8_text(source.as_bytes()).unwrap(), text);
                assert!(!sentinel.has_error());
            });
            sizes.push(bytes);
        }
        assert!(sizes[1] < sizes[0] * 20, "allocation sizes: {sizes:?}");
    }
}

#[test]
fn test_recovery_extra_groups_preserve_merged_error_ranges() {
    fn collect_error_token_ranges(
        node: tree_sitter::Node<'_>,
        nested_error: bool,
        token_kind: &str,
        ranges: &mut Vec<(usize, usize)>,
    ) {
        if !node.is_named()
            && node.kind() == token_kind
            && let Some(parent) = node.parent()
            && parent.is_error()
            && (!nested_error || parent.parent().is_some_and(|gp| gp.is_error()))
        {
            ranges.push((node.start_byte(), node.end_byte()));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_error_token_ranges(child, nested_error, token_kind, ranges);
        }
    }

    let languages = [
        get_test_fixture_language("recovery_extra_groups"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("recovery_extra_groups"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for (source, nested_error, token_kind, expected) in [
            ("ab:?/**/:/**/", true, ":", vec![(8, 9)]),
            ("a{?/**/{bx;}tail;", false, "{", vec![(7, 8)]),
            (
                "x/*{*/atail;}a:/**//*{*//**//*{*/a/*{*/a/*{*//**/{",
                true,
                "a",
                vec![(6, 7), (13, 14), (39, 40)],
            ),
        ] {
            let tree = parser.parse(source).unwrap();
            let mut ranges = Vec::new();
            collect_error_token_ranges(tree.root_node(), nested_error, token_kind, &mut ranges);
            assert_eq!(ranges, expected, "{}", tree.root_node().to_sexp());
            crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        }
    }
}

#[test]
fn test_recovery_extra_groups_with_multibyte_text_keep_consistent_sizes() {
    let languages = [
        get_test_fixture_language("recovery_extra_groups"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("recovery_extra_groups"),
    ];
    for mut parser in parsers_for_languages(languages) {
        let fragment = "b:/*é*/?";
        for first in ["b:x;", "b:/*漢*/?", "b:/*é*/]", fragment] {
            let source = format!("a{{{first}{}}}tail;", fragment.repeat(63));
            let tree = parser.parse(&source).unwrap();
            crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        }
    }
}

#[test]
fn test_parsing_text_around_nonterminal_extras() {
    let languages = [
        get_test_fixture_language("nonterminal_extra_append"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("nonterminal_extra_append"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for initial in ["c&#\n", "c&!hé\n", "c&first&#\n", "c&!one\n#two\n"] {
            let mut source = initial.to_string();
            for appended in ["", "e", "&f", "&!漢\ng"] {
                source.push_str(appended);
                let tree = parser.parse(&source).unwrap();
                assert!(
                    !tree.root_node().has_error(),
                    "{}",
                    tree.root_node().to_sexp()
                );
                crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
            }
        }
        let source = "a& #x\n a#\n&\n!\na";
        let tree = parser.parse(source).unwrap();
        assert!(!tree.root_node().has_error());
        crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
        let source = "a& #x\n a#\na\n!\na";
        let tree = parser.parse(source).unwrap();
        crate::fuzz::corpus_test::check_consistent_sizes(&tree, source.as_bytes());
    }
}

#[test]
fn test_recovery_through_many_nonterminal_extras() {
    let language = get_test_fixture_language("recovery_extra_chain");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let line = "#pragma warning disable x #:x\n";
    let measure = |parser: &mut Parser, count: usize, blocks: usize| {
        let source = format!("{}x;", line.repeat(count)).repeat(blocks);
        fastest_thread_time_per_run(Duration::from_millis(100), || {
            let tree = parser.parse(&source).unwrap();
            let root = tree.root_node();
            assert!(root.has_error());
            assert_eq!(root.named_child_count(), (count + 1) * blocks);
            assert_eq!(
                root.named_child(((count + 1) * blocks - 1) as u32)
                    .unwrap()
                    .kind(),
                "statement"
            );
            assert_eq!(root.end_byte(), source.len());
        })
    };
    for blocks in [1, 2, 3] {
        let small = measure(&mut parser, 1000, blocks);
        let large = measure(&mut parser, 10_000, blocks);
        assert!(
            large < small * 30,
            "blocks: {blocks}, small: {small:?}, large: {large:?}"
        );
    }
}

fn fastest_thread_time_per_run(window: Duration, mut run: impl FnMut()) -> Duration {
    (0..3)
        .map(|_| thread_time_per_run(window, &mut run))
        .min()
        .unwrap()
}

fn thread_time_per_run(window: Duration, mut run: impl FnMut()) -> Duration {
    let started = cpu_time::ThreadTime::now();
    let mut samples = 0;
    loop {
        run();
        samples += 1;
        let elapsed = started.elapsed();
        if elapsed >= window {
            return elapsed / samples;
        }
    }
}

#[test]
fn test_closing_blocks_before_trailing_whitespace_stays_linear() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("scanner_state_at_block_end"))
        .unwrap();
    let mut parse = |depth: usize| {
        let source = format!("{}a();{}", "{".repeat(depth), "\n".repeat(100 * depth));
        fastest_thread_time_per_run(Duration::from_millis(50), || {
            assert!(parser.parse(&source).unwrap().root_node().has_error());
        })
    };
    let (short, long) = (parse(400), parse(1600));
    assert!(long < short * 8, "short={short:?}, long={long:?}");
}

#[test]
fn test_merging_versions_with_many_ambiguities_stays_linear() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("ambiguous_stack_merge"))
        .unwrap();
    let mut parse = |item_count: usize| {
        let source = format!("p;{}z", " x x x".repeat(item_count));
        fastest_thread_time_per_run(Duration::from_millis(50), || {
            assert!(!parser.parse(&source).unwrap().root_node().has_error());
        })
    };
    let (short, long) = (parse(8), parse(16));
    assert!(long < short * 8, "short={short:?}, long={long:?}");
}

#[test]
fn test_recovery_before_malformed_nonterminal_extra() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("incremental_extra_recovery"))
        .unwrap();
    for prefix in ["a ", "a /*gap*/ ", "a #pragma warning disable y\n "] {
        for (directive, has_error) in [("warning", false), (" arning", true)] {
            let source = format!("{prefix}#pragma {directive} disable x\n b;");
            for tree in parse_utf8_and_utf16(&mut parser, &source) {
                assert_eq!(tree.root_node().has_error(), has_error, "{source:?}");
            }
        }
    }
}

#[test]
fn test_recovery_with_ambiguous_lookahead() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("ambiguous_reuse"))
        .unwrap();
    for source in [
        "{switch(x){f\ny+;}return;}",
        "{switch(x)#else\n{f\ny+;}return;}",
    ] {
        for tree in parse_utf8_and_utf16(&mut parser, source) {
            assert!(tree.root_node().has_error(), "{source:?}");
        }
    }
}

fn parse_utf8_and_utf16(parser: &mut Parser, source: &str) -> [Tree; 2] {
    [
        parser.parse(source).unwrap(),
        parser
            .parse_utf16_le(source.encode_utf16().collect::<Vec<_>>())
            .unwrap(),
    ]
}

#[test]
fn test_lexing_after_nonterminal_extra() {
    let language = get_test_fixture_language("incremental_nonterminal_extra");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let tree = parser
        .parse("main :: () {}\n// comment\n#import \"Basic\";\n")
        .unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(program (block_decl (identifier) (function (block))) (comment) (import (string)))"
    );
}

#[test]
fn test_parsing_simple_string() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let tree = parser
        .parse(
            "
        struct Stuff {}
        fn main() {}
    ",
        )
        .unwrap();

    let root_node = tree.root_node();
    assert_eq!(root_node.kind(), "source_file");

    assert_eq!(
        root_node.to_sexp(),
        concat!(
            "(source_file ",
            "(struct_item name: (type_identifier) body: (field_declaration_list)) ",
            "(function_item name: (identifier) parameters: (parameters) body: (block)))"
        )
    );

    let struct_node = root_node.child(0).unwrap();
    assert_eq!(struct_node.kind(), "struct_item");
}

#[test]
fn test_parsing_keeps_distinct_states_until_the_suffix_selects_one() {
    let mut rules = serde_json::Map::new();
    let mut alternatives = Vec::new();
    let mut conflict = Vec::new();
    for i in 0..66 {
        let name = format!("prefix{i}");
        rules.insert(
            name.clone(),
            serde_json::json!({"type": "STRING", "value": "a"}),
        );
        conflict.push(name.clone());
        alternatives.push(serde_json::json!({"type": "SEQ", "members": [
            {"type": "SYMBOL", "name": name},
            {"type": "STRING", "value": "b"},
            {"type": "STRING", "value": format!("c{i}")},
            {"type": "STRING", "value": ";"}
        ]}));
    }
    let mut ordered_rules = serde_json::Map::new();
    ordered_rules.insert(
        "source_file".into(),
        serde_json::json!({"type": "REPEAT", "content": {"type": "CHOICE", "members": [
            {"type": "SYMBOL", "name": "item"}, {"type": "SYMBOL", "name": "annotation"}
        ]}}),
    );
    ordered_rules.insert(
        "item".into(),
        serde_json::json!({"type": "CHOICE", "members": alternatives}),
    );
    ordered_rules.extend(rules);
    let value_roles = serde_json::json!({
        "identifiers": ["prefix0"], "uses": {"value": "prefix0"}, "bindings": []
    });
    for (grammar_name, name_roles, eof_sensitive) in [
        ("ambiguous_prefixes", serde_json::Value::Null, false),
        ("ambiguous_prefixes_with_roles", value_roles.clone(), false),
        ("ambiguous_prefixes_with_eof", value_roles, true),
    ] {
        let mut close = serde_json::json!({"type": "STRING", "value": "*/"});
        let mut annotation_end = serde_json::json!({"type": "STRING", "value": "!"});
        if eof_sensitive {
            close = serde_json::json!({"type": "CHOICE", "members": [
                close,
                {"type": "PREC", "value": 1, "content": {"type": "SEQ", "members": [
                    {"type": "ALIAS", "value": "eof_close", "named": true, "content": close},
                    {"type": "EOF"}
                ]}}
            ]});
            annotation_end = serde_json::json!({"type": "CHOICE", "members": [
                annotation_end, {"type": "EOF"}
            ]});
        }
        ordered_rules.insert(
            "comment".into(),
            serde_json::json!({"type": "SEQ", "members": [
                {"type": "STRING", "value": "/*"},
                {"type": "CHOICE", "members": [
                    {"type": "PATTERN", "value": "[a-z]+"}, {"type": "SYMBOL", "name": "comment"}
                ]}, close
            ]}),
        );
        ordered_rules.insert(
            "annotation".into(),
            serde_json::json!({"type": "SEQ", "members": [
                {"type": "SYMBOL", "name": "comment"}, annotation_end
            ]}),
        );
        let grammar = serde_json::json!({
            "name": grammar_name,
            "name_roles": name_roles,
            "extras": [{"type": "SYMBOL", "name": "comment"}],
            "conflicts": [conflict],
            "rules": ordered_rules
        });
        let (name, code) = generate_parser(&grammar.to_string()).unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&name, &code, None))
            .unwrap();
        let depth = 64;
        let nested_comment = format!("{}text{}", "/*".repeat(depth), "*/".repeat(depth));
        let nested_source = format!("/*start*/!ab{nested_comment}c4;");
        let nested_tree = parser.parse(nested_source).unwrap();
        assert!(!nested_tree.root_node().has_error());
        assert!(nested_tree.root_node().to_sexp().contains("(prefix4)"));
        let malformed = format!("ab{nested_comment}c;");
        assert!(parser.parse(malformed).unwrap().root_node().has_error());
        for i in 0..66 {
            for (prefix, expected_prefix, extra, expected_extra) in [
                ("", "", "", ""),
                ("b", " (ERROR)", "", ""),
                ("", "", "/*text*/", " (comment)"),
                (
                    "",
                    "",
                    "/*/*/*inner*/word/*/*another*/*/*/*/",
                    " (comment (comment (comment) (comment (comment))))",
                ),
                (
                    "/*start*/!",
                    " (annotation (comment))",
                    "/*text*/",
                    " (comment)",
                ),
            ] {
                let source = format!("{prefix}ab{extra}c{i};");
                let tree = parser.parse(&source).unwrap();
                assert_eq!(
                    tree.root_node().to_sexp(),
                    format!("(source_file{expected_prefix} (item (prefix{i}){expected_extra}))"),
                    "{source}"
                );
            }
        }
    }
}

#[test]
fn test_parsing_with_logging() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let mut messages = Vec::new();
    // SAFETY: the logger borrows `messages` and is only invoked during the
    // `parse` call below while `messages` is in scope.
    unsafe {
        parser.set_logger_unchecked(Some(Box::new(|log_type, message| {
            messages.push((log_type, message.to_string()));
        })));
    }

    parser
        .parse(
            "
        struct Stuff {}
        fn main() {}
    ",
        )
        .unwrap();

    assert!(messages.iter().any(|(kind, message)| {
        *kind == LogType::Parse && message.starts_with("reduce sym:struct_item, child_count:")
    }));
    assert!(messages.contains(&(LogType::Lex, "skip character:' '".to_string())));

    let mut row_starts_from_0 = false;
    for (_, m) in &messages {
        if m.contains("row:0") {
            row_starts_from_0 = true;
            break;
        }
    }
    assert!(row_starts_from_0);
}

#[test]
fn test_parsing_with_debug_graph_enabled() {
    use std::io::{BufRead, BufReader, Seek};

    let has_zero_indexed_row = |s: &str| s.contains("position: 0,");

    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    let mut debug_graph_file = tempfile::tempfile().unwrap();
    parser.print_dot_graphs(&debug_graph_file);
    parser.parse("const zero = 0").unwrap();

    debug_graph_file.rewind().unwrap();
    let log_reader = BufReader::new(debug_graph_file)
        .lines()
        .map(|l| l.expect("Failed to read line from graph log"));
    for line in log_reader {
        assert!(
            !has_zero_indexed_row(&line),
            "Graph log output includes zero-indexed row: {line}",
        );
    }
}

#[test]
fn test_parsing_with_custom_utf8_input() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let lines = &["pub fn foo() {", "  1", "}"];

    let tree = parser
        .parse_with_options(
            &mut |_, position| {
                let row = position.row;
                let column = position.column;
                if row < lines.len() {
                    if column < lines[row].len() {
                        &lines[row].as_bytes()[column..]
                    } else {
                        b"\n"
                    }
                } else {
                    &[]
                }
            },
            None,
        )
        .unwrap();

    let root = tree.root_node();
    assert_eq!(
        root.to_sexp(),
        concat!(
            "(source_file ",
            "(function_item ",
            "(visibility_modifier) ",
            "name: (identifier) ",
            "parameters: (parameters) ",
            "body: (block (integer_literal))))"
        )
    );
    assert_eq!(root.kind(), "source_file");
    assert!(!root.has_error());
    assert_eq!(root.child(0).unwrap().kind(), "function_item");
}

#[test]
fn test_parsing_utf8_with_short_input_chunks() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    for source in [
        "π;\n変;𐐀;\n\"€😀\";".as_bytes(),
        b"\"\xf0\x9f\x98", // Truncated character at EOF.
        b"\xc0\xaf;\n\xe2\x82;\n\xed\xa0\x80;\n\xf4\x90\x80\x80;", // Invalid UTF-8.
    ] {
        let expected = parser.parse(source).unwrap();
        for size in 1..=4 {
            let actual = parser
                .parse_with_options(
                    &mut |offset, point| {
                        let prefix = &source[..offset];
                        let mut lines = prefix.rsplit(|&byte| byte == b'\n');
                        let column = lines.next().unwrap().len();
                        let row = lines.count();
                        assert_eq!(point, Point::new(row, column));
                        // Owned chunks exercise buffer replacement on each read.
                        source[offset..source.len().min(offset + size)].to_vec()
                    },
                    None,
                )
                .unwrap();
            assert_eq!(actual.root_node().to_sexp(), expected.root_node().to_sexp());
            assert_eq!(actual.root_node().range(), expected.root_node().range());
        }
    }
}

#[test]
fn test_parsing_utf16_with_short_input_chunks() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    let mut lone_surrogates = "\"x".encode_utf16().collect::<Vec<_>>();
    lone_surrogates.extend([0xD83D, ';' as u16, '\n' as u16, 0xD83E]);

    for units in [
        "π;\n変;𐐀;𝒜;\n\"€😀\";".encode_utf16().collect::<Vec<_>>(),
        lone_surrogates,
    ] {
        let le_units = units.iter().copied().map(u16::to_le).collect::<Vec<_>>();
        let be_units = units.iter().copied().map(u16::to_be).collect::<Vec<_>>();
        let expected_le = parser.parse_utf16_le(&le_units).unwrap();
        let expected_be = parser.parse_utf16_be(&be_units).unwrap();
        assert_eq!(
            expected_le.root_node().to_sexp(),
            expected_be.root_node().to_sexp()
        );

        for size in 1..=3 {
            let actual_le = parser
                .parse_utf16_le_with_options(
                    &mut |offset, point| {
                        let prefix = &units[..offset];
                        let mut lines = prefix.rsplit(|&unit| unit == '\n' as u16);
                        let column = lines.next().unwrap().len();
                        let row = lines.count();
                        assert_eq!(point, Point::new(row, column));
                        le_units[offset..le_units.len().min(offset + size)].to_vec()
                    },
                    None,
                )
                .unwrap();
            assert_eq!(
                actual_le.root_node().to_sexp(),
                expected_le.root_node().to_sexp()
            );
            assert_eq!(
                actual_le.root_node().range(),
                expected_le.root_node().range()
            );

            let actual_be = parser
                .parse_utf16_be_with_options(
                    &mut |offset, point| {
                        let prefix = &units[..offset];
                        let mut lines = prefix.rsplit(|&unit| unit == '\n' as u16);
                        let column = lines.next().unwrap().len();
                        let row = lines.count();
                        assert_eq!(point, Point::new(row, column));
                        be_units[offset..be_units.len().min(offset + size)].to_vec()
                    },
                    None,
                )
                .unwrap();
            assert_eq!(
                actual_be.root_node().to_sexp(),
                expected_be.root_node().to_sexp()
            );
            assert_eq!(
                actual_be.root_node().range(),
                expected_be.root_node().range()
            );
        }
    }
}

#[test]
fn test_parsing_with_custom_utf16le_input() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let lines = ["pub fn foo() {", "  1", "}"]
        .iter()
        .map(|s| s.encode_utf16().map(u16::to_le).collect::<Vec<_>>())
        .collect::<Vec<_>>();

    let newline = [('\n' as u16).to_le()];

    let tree = parser
        .parse_utf16_le_with_options(
            &mut |_, position| {
                let row = position.row;
                let column = position.column;
                if row < lines.len() {
                    if column < lines[row].len() {
                        &lines[row][column..]
                    } else {
                        &newline
                    }
                } else {
                    &[]
                }
            },
            None,
        )
        .unwrap();

    let root = tree.root_node();
    assert_eq!(
        root.to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (integer_literal))))"
    );
    assert_eq!(root.kind(), "source_file");
    assert!(!root.has_error());
    assert_eq!(root.child(0).unwrap().kind(), "function_item");
}

#[test]
fn test_parsing_with_custom_utf16_be_input() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let lines: Vec<Vec<u16>> = ["pub fn foo() {", "  1", "}"]
        .iter()
        .map(|s| s.encode_utf16().collect::<Vec<_>>())
        .map(|v| v.iter().map(|u| u.to_be()).collect())
        .collect();

    let newline = [('\n' as u16).to_be()];

    let tree = parser
        .parse_utf16_be_with_options(
            &mut |_, position| {
                let row = position.row;
                let column = position.column;
                if row < lines.len() {
                    if column < lines[row].len() {
                        &lines[row][column..]
                    } else {
                        &newline
                    }
                } else {
                    &[]
                }
            },
            None,
        )
        .unwrap();
    let root = tree.root_node();
    assert_eq!(
        root.to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (integer_literal))))"
    );
    assert_eq!(root.kind(), "source_file");
    assert!(!root.has_error());
    assert_eq!(root.child(0).unwrap().kind(), "function_item");
}

#[test]
fn test_utf16_decodes_surrogate_pairs() {
    let mut parser = Parser::new();
    let language = get_test_fixture_language("utf16_surrogate_oob");
    parser.set_language(&language).unwrap();

    let le = [0xD83D_u16.to_le(), 0xDE00_u16.to_le()];
    let tree = parser.parse_utf16_le(le).unwrap();
    assert_eq!(tree.root_node().to_sexp(), "(program (supplementary))");

    let be = [0xD83D_u16.to_be(), 0xDE00_u16.to_be()];
    let tree = parser.parse_utf16_be(be).unwrap();
    assert_eq!(tree.root_node().to_sexp(), "(program (supplementary))");
}

#[test]
fn test_utf16_decode_does_not_read_oob() {
    // Test for a buffer over-read in ts_decode_utf16_le/be when a lead surrogate
    // is the last code unit in a chunk. The test grammar's external scanner
    // distinguishes surrogate code points from supplementary-plane characters,
    // making the over-read directly observable in the parse tree.
    //
    // Buffer layout:
    //   buf[0] = 0xD83E  (lead surrogate)
    //   buf[1] = 0xDD8B  (POISON: fake trail surrogate, adjacent in memory)
    //
    // The callback returns only buf[0..1] (one code unit = 2 bytes).
    //
    // If the decoder reads the "poison" fake trail surrogate past these 2 bytes, the
    // scanner sees a supplementary token.
    let mut parser = Parser::new();
    let language = get_test_fixture_language("utf16_surrogate_oob");
    parser.set_language(&language).unwrap();

    let buf = vec![
        0xD83E, // lead surrogate (the only "visible" code unit)
        0xDD8B, // POISON: adjacent in Vec memory, past the chunk
    ];
    assert_eq!("🦋", String::from_utf16(&buf).unwrap());

    let mut callback = |offset: usize, _position: Point| -> &[u16] {
        // only expose buf[0], never buf[1]
        if offset >= 1 {
            return [].as_slice();
        }
        &buf[0..1]
    };

    // Use the parse function matching the host endianness, since the
    // buffer contains native u16 values.
    #[cfg(target_endian = "little")]
    let tree = parser
        .parse_utf16_le_with_options(&mut callback, None)
        .unwrap();
    #[cfg(target_endian = "big")]
    let tree = parser
        .parse_utf16_be_with_options(&mut callback, None)
        .unwrap();

    let root = tree.root_node();

    // Correct: scanner sees raw surrogate (0xD83E) -> `surrogate` node
    // Incorrect: scanner sees supplementary (U+1F98B, aka 🦋) -> `supplementary` node
    assert_eq!(
        root.to_sexp(),
        "(program (surrogate))",
        "buffer over-read: decoder read past chunk boundary and formed a \
         supplementary character from OOB adjacent memory"
    );
}

#[test]
fn test_parsing_with_callback_returning_owned_strings() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let text = b"pub fn foo() { 1 }";

    let tree = parser
        .parse_with_options(
            &mut |i, _| String::from_utf8(text[i..].to_vec()).unwrap(),
            None,
        )
        .unwrap();

    let root = tree.root_node();
    assert_eq!(
        root.to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (integer_literal))))"
    );
}

#[test]
fn test_parsing_text_with_byte_order_mark() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    // Parse UTF16 text with a BOM
    let tree = parser
        .parse_utf16_le(
            "\u{FEFF}fn a() {}"
                .encode_utf16()
                .map(u16::to_le)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)))"
    );
    assert_eq!(tree.root_node().start_byte(), 2);

    // Parse UTF8 text with a BOM
    let tree = parser.parse("\u{FEFF}fn a() {}").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)))"
    );
    assert_eq!(tree.root_node().start_byte(), 3);

    // When a character precedes the BOM, the BOM is an error.
    let tree = parser.parse(" \u{FEFF}fn a() {}").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (ERROR (UNEXPECTED 65279)) (function_item name: (identifier) parameters: (parameters) body: (block)))"
    );
    assert_eq!(tree.root_node().start_byte(), 1);
}

#[test]
fn test_eof_extras_preserve_immediate_token_longest_match() {
    for precedence in [-1, 0, 1] {
        let immediate = |value| {
            serde_json::json!({
                "type": "IMMEDIATE_TOKEN",
                "content": {"type": "PREC", "value": precedence, "content": {"type": "STRING", "value": value}}
            })
        };
        let grammar = serde_json::json!({
            "name": format!("eof_immediate_{}", precedence + 1),
            "extras": [{"type": "STRING", "value": "a"}],
            "rules": {
                "source": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "short"},
                    {"type": "SYMBOL", "name": "long"}
                ]}},
                "short": immediate("a"),
                "long": immediate("ab")
            }
        });
        for mut parser in parsers_for_grammar(&grammar.to_string()) {
            for (source, expected) in [
                ("a", "(source (short))"),
                ("ab", "(source (long))"),
                ("aab", "(source (short) (long))"),
            ] {
                let tree = parser.parse(source).unwrap();
                assert_eq!(
                    tree.root_node().to_sexp(),
                    expected,
                    "precedence={precedence} {source:?}"
                );
            }
        }
    }
}

#[test]
fn test_complete_continuation_extras_at_eof() {
    for mut parser in parsers_for_languages([
        get_test_fixture_language("continuation_eof"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("continuation_eof"),
    ]) {
        for statement in ["int value;", r"\u0061;", "int λ;"] {
            for ending in ["\n", "\r", "\r\n", "\n\r"] {
                let source = format!("{statement}\\{ending}");
                let expected_end = match ending {
                    "\r" => Point::new(0, source.len()),
                    "\n\r" => Point::new(1, 1),
                    _ => Point::new(1, 0),
                };
                for chunk in [1, 7, 256] {
                    let tree = parser
                        .parse_with_options(
                            &mut |offset, _| {
                                &source.as_bytes()[offset..source.len().min(offset + chunk)]
                            },
                            None,
                        )
                        .unwrap();
                    assert_eq!(
                        tree.root_node().to_sexp(),
                        "(source_file (identifier))",
                        "{source:?}, chunk={chunk}"
                    );
                    assert_eq!(tree.root_node().end_byte(), source.len());
                    assert_eq!(tree.root_node().end_position(), expected_end);
                }
                let utf16 = source.encode_utf16().collect::<Vec<_>>();
                for tree in [
                    parser
                        .parse_utf16_le(utf16.iter().copied().map(u16::to_le).collect::<Vec<_>>())
                        .unwrap(),
                    parser
                        .parse_utf16_be(utf16.iter().copied().map(u16::to_be).collect::<Vec<_>>())
                        .unwrap(),
                ] {
                    assert_eq!(tree.root_node().to_sexp(), "(source_file (identifier))");
                    assert_eq!(tree.root_node().end_byte(), utf16.len() * 2);
                    let end_column = if ending == "\r" {
                        utf16.len() * 2
                    } else {
                        expected_end.column * 2
                    };
                    assert_eq!(
                        tree.root_node().end_position(),
                        Point::new(expected_end.row, end_column)
                    );
                }
            }
        }
        let ordinary = parser.parse("int value;\n").unwrap();
        assert_eq!(ordinary.root_node().to_sexp(), "(source_file (identifier))");
        assert_eq!(ordinary.root_node().end_position(), Point::new(1, 0));
        for source in ["", "\\\n", "\\\r", "\\\r\n", "\\\n\r"] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().to_sexp(), "(source_file)");
        }
        let tree = parser.parse("int value;\\\nint next;").unwrap();
        assert_eq!(
            tree.root_node().to_sexp(),
            "(source_file (identifier) (identifier))"
        );
        for source in [r"int value;\", r"int value;\u", r"int value;\u000"] {
            assert!(parser.parse(source).unwrap().root_node().has_error());
        }
    }
}

#[test]
fn test_parsing_invalid_chars_at_eof() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();
    let tree = parser.parse(b"\xdf").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(document (ERROR (UNEXPECTED INVALID)))"
    );
}

#[test]
fn test_parsing_unexpected_null_characters_within_source() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let tree = parser.parse(b"var \0 something;").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(program (variable_declaration (ERROR (UNEXPECTED '\\0')) (variable_declarator name: (identifier))))"
    );
}

#[test]
fn test_parsing_ends_when_input_callback_returns_empty() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let mut i = 0;
    let source = b"abcdefghijklmnoqrs";
    let tree = parser
        .parse_with_options(
            &mut |offset, _| {
                i += 1;
                if offset >= 6 {
                    b""
                } else {
                    &source[offset..usize::min(source.len(), offset + 3)]
                }
            },
            None,
        )
        .unwrap();
    assert_eq!(tree.root_node().end_byte(), 6);
}

#[test]
fn test_parsing_keyword_context_reaches_end_of_input() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("keyword_reuse"))
        .unwrap();
    let source = "\"``\"&while'';esacif;then;elif;then``;fi";
    let tree = parser.parse(source).unwrap();
    assert_eq!(tree.root_node().end_byte(), source.len());
}

#[test]
fn test_parsing_multibyte_characters_after_an_identifier() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    // U+200B cannot continue an identifier and U+200C can.
    let tree = parser.parse("a\u{200B}b;").unwrap();
    assert!(tree.root_node().has_error());
    let tree = parser.parse("a\u{200C}b;").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(program (expression_statement (identifier)))"
    );
}

#[test]
fn test_keyword_relex_preserves_linear_column_replay() {
    for mut parser in column_keyword_parsers() {
        assert_keyword_relex_is_linear(&mut parser);
    }
}

fn assert_keyword_relex_is_linear(parser: &mut Parser) {
    for word in ["x", "whilex", "while", "λx", "😀x"] {
        for ending in ["\r", "\n", "\r\n"] {
            for chunk_size in [1, 7, 64, 256] {
                let mut previous_reads = 0;
                for count in [250, 500, 1000] {
                    let source = format!("{word} = 1{ending}").repeat(count);
                    let (tree, reads) =
                        parse_column_keyword_input(parser, source.as_bytes(), chunk_size);
                    assert!(!tree.root_node().has_error(), "{word:?} {ending:?}");
                    assert_eq!(tree.root_node().named_child_count(), count);
                    let fresh = parser.parse(&source).unwrap();
                    assert_eq!(tree.root_node().to_sexp(), fresh.root_node().to_sexp());
                    assert!(
                        reads < source.len() * 8,
                        "{word:?} {ending:?} chunk={chunk_size} count={count}: {reads} reads for {} bytes",
                        source.len(),
                    );
                    if previous_reads > 0 {
                        assert!(
                            reads < previous_reads * 3,
                            "{word:?} chunk={chunk_size}: {reads}"
                        );
                    }
                    previous_reads = reads;
                }
            }
        }
    }
}

#[test]
fn test_keyword_relex_column_checkpoints_with_included_ranges() {
    for mut parser in column_keyword_parsers() {
        for word in ["x", "λx", "whilex"] {
            let body = format!("{word} = 1\r").repeat(512);
            let source = format!("{body}EXCLUDED\n{body}");
            let second_start = body.len() + "EXCLUDED\n".len();
            parser
                .set_included_ranges(&[
                    Range {
                        start_byte: 0,
                        end_byte: body.len(),
                        start_point: Point::new(0, 0),
                        end_point: Point::new(0, body.len()),
                    },
                    Range {
                        start_byte: second_start,
                        end_byte: source.len(),
                        start_point: Point::new(1, 0),
                        end_point: Point::new(1, body.len()),
                    },
                ])
                .unwrap();
            let (tree, reads) = parse_column_keyword_input(&mut parser, source.as_bytes(), 7);
            let fresh = parser.parse(&source).unwrap();
            assert!(!tree.root_node().has_error());
            assert_eq!(tree.root_node().to_sexp(), fresh.root_node().to_sexp());
            assert_eq!(tree.root_node().range(), fresh.root_node().range());
            assert!(reads < source.len() * 8, "{word}: {reads}");
            parser.set_included_ranges(&[]).unwrap();
            let (replacement, reads) = parse_column_keyword_input(&mut parser, body.as_bytes(), 7);
            assert!(!replacement.root_node().has_error());
            assert_eq!(replacement.root_node().named_child_count(), 512);
            assert!(reads < body.len() * 8, "{word}: {reads}");
        }
    }
}

#[test]
fn test_column_replay_after_leading_whitespace_is_linear() {
    for mut parser in column_keyword_parsers() {
        for word in ["x", "whilex", "while", "λx", "😀x", "dx", "sx"] {
            for chunk_size in [1, 7, 256] {
                for count in [128, 256, 512] {
                    let source = format!("{word} = 1\r").repeat(count);
                    for source in [format!(" {source}"), source] {
                        let (tree, reads) =
                            parse_column_keyword_input(&mut parser, source.as_bytes(), chunk_size);
                        assert!(!tree.root_node().has_error());
                        assert!(
                            reads < source.len() * 8,
                            "{word:?} chunk={chunk_size}: {reads}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn test_keyword_relex_column_checkpoints_with_utf16_input() {
    for mut parser in column_keyword_parsers() {
        for word in ["x", "whilex", "while", "λx", "😀x", "dx", "sx"] {
            let source = format!("{word} = 1\r").repeat(500);
            let expected = parser.parse(&source).unwrap();
            for big_endian in [false, true] {
                let units = source
                    .encode_utf16()
                    .map(|unit| {
                        if big_endian {
                            unit.to_be()
                        } else {
                            unit.to_le()
                        }
                    })
                    .collect::<Vec<_>>();
                for chunk_size in [1, 7, 256] {
                    let (tree, reads) = parse_column_keyword_utf16_input(
                        &mut parser,
                        &units,
                        chunk_size,
                        big_endian,
                    );
                    assert!(
                        !tree.root_node().has_error(),
                        "{word}: {}",
                        tree.root_node().to_sexp()
                    );
                    assert_eq!(tree.root_node().to_sexp(), expected.root_node().to_sexp());
                    assert!(
                        reads < units.len() * 8,
                        "{word} endian={big_endian} chunk={chunk_size}: {reads}"
                    );
                }
            }
        }
    }
}

fn parse_column_keyword_utf16_input(
    parser: &mut Parser,
    units: &[u16],
    chunk_size: usize,
    big_endian: bool,
) -> (Tree, usize) {
    let mut reads = 0;
    let mut read = |offset, _| {
        let remaining = units.get(offset..).unwrap_or_default();
        let mut size = remaining.len().min(chunk_size);
        if size > 0 {
            let last = if big_endian {
                u16::from_be(remaining[size - 1])
            } else {
                u16::from_le(remaining[size - 1])
            };
            if (0xd800..=0xdbff).contains(&last) && size < remaining.len() {
                size += 1;
            }
        }
        reads += size;
        &remaining[..size]
    };
    let tree = if big_endian {
        parser.parse_utf16_be_with_options(&mut read, None)
    } else {
        parser.parse_utf16_le_with_options(&mut read, None)
    }
    .unwrap();
    (tree, reads)
}

fn column_keyword_parsers() -> impl Iterator<Item = Parser> {
    parsers_for_languages([
        get_test_fixture_language("column_keyword_rewind"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("column_keyword_rewind"),
    ])
}

fn parse_column_keyword_input(
    parser: &mut Parser,
    source: &[u8],
    chunk_size: usize,
) -> (Tree, usize) {
    let mut reads = 0;
    let tree = parser
        .parse_with_options(
            &mut |offset, _| {
                let remaining = source.get(offset..).unwrap_or_default();
                let chunk = &remaining[..remaining.len().min(chunk_size)];
                reads += chunk.len();
                chunk
            },
            None,
        )
        .unwrap();
    (tree, reads)
}

#[test]
fn test_position_dependent_scanners() {
    for reader in ["get_position", "get_mark_end"] {
        for field in ["bytes", "row", "column"] {
            for failed_scan in [false, true] {
                for mut parser in position_dependent_parsers(reader, field, failed_scan) {
                    for included in [false, true] {
                        let body = if field == "column" {
                            "x x x x x x"
                        } else {
                            "x\nx\nx\nx\nx\nx"
                        };
                        let source = if included {
                            format!("@{body}@{body}@")
                        } else {
                            body.to_owned()
                        };
                        let prefix = if field == "row" { "\n" } else { " " };
                        for source in [format!("{prefix}{source}"), source] {
                            let source = source.into_bytes();
                            parser
                                .set_included_ranges(&if included {
                                    position_test_ranges(&source)
                                } else {
                                    Vec::new()
                                })
                                .unwrap();
                            let tree = parser.parse(&source).unwrap();
                            assert!(
                                !tree.root_node().has_error(),
                                "{reader} {field} failed={failed_scan} included={included}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn test_position_checkpoint_restore_scanner() {
    for mut parser in position_dependent_parsers("restore", "bytes", false) {
        for included in [false, true] {
            let body = " x".repeat(128);
            let source = if included {
                format!(" @{body}@{body}@")
            } else {
                body
            };
            for source in [
                format!("\t{}", &source[1..]),
                format!(" {source}"),
                format!("\n{source}"),
                source,
            ] {
                let source = source.into_bytes();
                parser
                    .set_included_ranges(&if included {
                        position_test_ranges(&source)
                    } else {
                        Vec::new()
                    })
                    .unwrap();
                let tree = parser.parse(&source).unwrap();
                assert!(!tree.root_node().has_error(), "included={included}");
            }
        }
    }
}

fn position_dependent_parsers(
    reader: &str,
    field: &str,
    failed_scan: bool,
) -> impl Iterator<Item = Parser> {
    let name = format!("position_{reader}_{field}_{}", u8::from(failed_scan));
    let directory = tempfile::tempdir().unwrap();
    let read_position = match reader {
        "get_position" => {
            "lexer->get_position(lexer, &position); lexer->advance(lexer, false); lexer->mark_end(lexer);"
        }
        "get_mark_end" => {
            "lexer->advance(lexer, false); lexer->mark_end(lexer); lexer->get_mark_end(lexer, &position);"
        }
        "restore" => {
            "lexer->get_checkpoint(lexer, &start); lexer->advance(lexer, false); lexer->mark_end(lexer); lexer->get_mark_end_checkpoint(lexer, &end); if (!lexer->eof(lexer)) lexer->advance(lexer, false); lexer->mark_start(lexer, &start); lexer->mark_end_at(lexer, &end);"
        }
        _ => unreachable!(),
    };
    let scanner = r#"
        #include "tree_sitter/parser.h"
        void *tree_sitter_NAME_external_scanner_create(void) { return NULL; }
        void tree_sitter_NAME_external_scanner_destroy(void *p) {}
        unsigned tree_sitter_NAME_external_scanner_serialize(void *p, char *b) { return 0; }
        void tree_sitter_NAME_external_scanner_deserialize(void *p, const char *b, unsigned n) {}
        bool tree_sitter_NAME_external_scanner_scan(void *p, TSLexer *lexer, const bool *valid) {
            while (lexer->lookahead == ' ' || lexer->lookahead == '\t' || lexer->lookahead == '\n') lexer->advance(lexer, true);
            if (lexer->lookahead != 'x') return false;
            DECLARATIONS
            READ_POSITION
            REJECT
            lexer->result_symbol = RESULT;
            return true;
        }
    "#;
    std::fs::write(
        directory.path().join("scanner.c"),
        scanner
            .replace("NAME", &name)
            .replace(
                "DECLARATIONS",
                if reader == "restore" {
                    "TSLexerCheckpoint start, end;"
                } else {
                    "TSLexerPosition position;"
                },
            )
            .replace("READ_POSITION", read_position)
            .replace(
                "REJECT",
                if failed_scan {
                    "if (position.FIELD % 2 == 0) return false;"
                } else {
                    ""
                },
            )
            .replace("FIELD", field)
            .replace(
                "RESULT",
                if reader == "restore" {
                    "0"
                } else {
                    "position.FIELD % 2"
                },
            )
            .replace("FIELD", field),
    )
    .unwrap();
    let grammar = serde_json::json!({
        "name": name,
        "extras": [{"type": "PATTERN", "value": "[ \\t\\n]"}],
        "externals": [{"type": "SYMBOL", "name": "even_position"}, {"type": "SYMBOL", "name": "odd_position"}],
        "rules": {
            "document": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "even_position"}, {"type": "SYMBOL", "name": "odd_position"}, {"type": "SYMBOL", "name": "fallback"}
            ]}},
            "fallback": {"type": "STRING", "value": "x"}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    parsers_for_languages([
        get_test_language(&name, &code, Some(directory.path())),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_language_wasm_with_scanner(
            &name,
            &code,
            Some(directory.path()),
        ),
    ])
}

fn position_test_ranges(source: &[u8]) -> Vec<Range> {
    let boundaries = source
        .iter()
        .enumerate()
        .filter_map(|(index, &byte)| (byte == b'@').then_some(index))
        .collect::<Vec<_>>();
    boundaries
        .windows(2)
        .map(|pair| {
            let point = |index: usize| {
                let prefix = &source[..index];
                Point::new(
                    memchr::memchr_iter(b'\n', prefix).count(),
                    prefix
                        .iter()
                        .rposition(|&byte| byte == b'\n')
                        .map_or(index, |newline| index - newline - 1),
                )
            };
            Range {
                start_byte: pair[0] + 1,
                end_byte: pair[1],
                start_point: point(pair[0] + 1),
                end_point: point(pair[1]),
            }
        })
        .collect()
}

#[test]
fn test_column_replay_work_is_linear_after_scanner_lookahead() {
    let language = get_test_fixture_language("column_replay");
    for separator in ["\r", "\n", "\rλ😀\t"] {
        let mut previous_reads = 0;
        for count in [500, 1000, 2000] {
            let source = format!("x{separator}").repeat(count);
            let mut parser = Parser::new();
            parser.set_language(&language).unwrap();
            let mut reads = 0;
            let tree = parser
                .parse_with_options(
                    &mut |offset, _| {
                        let chunk = &source.as_bytes()[offset..(offset + 64).min(source.len())];
                        reads += chunk.len();
                        chunk
                    },
                    None,
                )
                .unwrap();
            assert!(!tree.root_node().has_error(), "{separator:?}");
            assert_eq!(tree.root_node().named_child_count(), count);
            assert!(reads < source.len() * 8, "{separator:?}: {reads}");
            if previous_reads > 0 {
                assert!(reads < previous_reads * 3, "{separator:?}: {reads}");
            }
            previous_reads = reads;
        }
    }
}

#[test]
fn test_column_replay_work_is_linear_when_versions_alternate() {
    let language = get_test_fixture_language("column_replay");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for unit in ["x # ", "x # x ", "x = = "] {
        let mut count_reads = |count: usize| {
            let source = unit.repeat(count);
            let mut reads = 0;
            let tree = parser
                .parse_with_options(
                    &mut |offset, _| {
                        let chunk = &source.as_bytes()[offset..(offset + 64).min(source.len())];
                        reads += chunk.len();
                        chunk
                    },
                    None,
                )
                .unwrap();
            assert!(tree.root_node().has_error());
            reads
        };
        let small = count_reads(500);
        let large = count_reads(2000);
        assert!(large < small * 6, "{unit:?}: {small} to {large} bytes");
    }
}

#[test]
fn test_repeated_skips_to_the_same_token_are_linear() {
    // `&` keeps `number` out of the error state and `:=` keeps that state's lexer apart, so each number is lexed as a
    // token by the versions that insert `:` and is only skippable text for the version that recovers after it. `three`
    // makes each try read over the next two numbers, so versions that start one number apart try different positions.
    let grammar = serde_json::json!({
        "name": "repeated_skips",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "program": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "label"},
                {"type": "SYMBOL", "name": "assignment"},
            ]}},
            "label": {"type": "SEQ", "members": [
                {"type": "SYMBOL", "name": "number"}, {"type": "STRING", "value": ":"},
            ]},
            "assignment": {"type": "SEQ", "members": [
                {"type": "SYMBOL", "name": "name"}, {"type": "STRING", "value": ":="},
                {"type": "SYMBOL", "name": "name"}, {"type": "STRING", "value": "&"},
                {"type": "SYMBOL", "name": "name"}, {"type": "SYMBOL", "name": "three"},
            ]},
            "number": {"type": "PATTERN", "value": "[0-9]+|&h[0-9]+"},
            "three": {"type": "TOKEN", "content": {"type": "PATTERN", "value": "(1 ){2}X"}},
            "name": {"type": "PATTERN", "value": "[a-z]+"},
        },
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let language = get_test_language(&name, &code, None);
    let count_lexer_calls = |count: usize| {
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let logged_calls = calls.clone();
        parser.set_logger(Some(Box::new(move |_, message| {
            if message.starts_with("lex_internal") {
                logged_calls.fetch_add(1, Ordering::Relaxed);
            }
        })));
        let tree = parser.parse("1 ".repeat(count)).unwrap();
        assert!(tree.root_node().has_error());
        calls.load(Ordering::Relaxed)
    };
    let small = count_lexer_calls(1600);
    let large = count_lexer_calls(6400);
    assert!(large < small * 8, "{small} to {large} calls");
}

#[test]
fn test_column_replay_preserves_unicode_columns() {
    let language = get_test_fixture_language("column_replay");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for (source, expected) in [
        ("λ😀x\rx", vec!["even_column", "even_column"]),
        ("\u{feff}x\rλx", vec!["even_column", "odd_column"]),
        (
            "x\tλ😀x\nλx",
            vec!["even_column", "even_column", "odd_column"],
        ),
    ] {
        for encoding in ["utf8", "utf16le", "utf16be"] {
            let tree =
                match encoding {
                    "utf16le" => parser
                        .parse_utf16_le(source.encode_utf16().map(u16::to_le).collect::<Vec<_>>()),
                    "utf16be" => parser
                        .parse_utf16_be(source.encode_utf16().map(u16::to_be).collect::<Vec<_>>()),
                    _ => parser.parse(source),
                }
                .unwrap();
            assert!(!tree.root_node().has_error(), "{source:?} {encoding}");
            let kinds = tree
                .root_node()
                .named_children(&mut tree.walk())
                .map(|node| node.kind())
                .collect::<Vec<_>>();
            assert_eq!(kinds, expected, "{source:?} {encoding}");
        }
    }
}

#[test]
fn test_column_replay_across_row_changing_range_gaps() {
    let language = get_test_fixture_language("column_replay");
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    for (source, first_end, second_start, expected) in [
        ("x  \n x", 3, 4, vec!["even_column", "odd_column"]),
        ("x  \nx", 3, 4, vec!["even_column", "even_column"]),
        ("a@\nx x", 1, 3, vec!["even_column", "even_column"]),
    ] {
        parser
            .set_included_ranges(&[
                Range {
                    start_byte: 0,
                    end_byte: first_end,
                    start_point: Point::new(0, 0),
                    end_point: Point::new(0, first_end),
                },
                Range {
                    start_byte: second_start,
                    end_byte: source.len(),
                    start_point: Point::new(1, 0),
                    end_point: Point::new(1, source.len() - second_start),
                },
            ])
            .unwrap();
        let tree = parser.parse(source).unwrap();
        assert!(!tree.root_node().has_error(), "{source:?}");
        let kinds = tree
            .root_node()
            .named_children(&mut tree.walk())
            .map(|node| node.kind())
            .collect::<Vec<_>>();
        assert_eq!(kinds, expected, "{source:?}");
    }
}

#[test]
fn test_column_query_replay_preserves_included_range_provenance() {
    for mut parser in parsers_for_languages([
        get_test_fixture_language("column_replay"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("column_replay"),
    ]) {
        for (segment, expected, shared_origin_second) in [
            ("x", "even_column", "odd_column"),
            ("dx", "odd_column", "odd_column"),
            ("ex", "odd_column", "odd_column"),
            ("sx", "odd_column", "odd_column"),
            ("tx", "odd_column", "odd_column"),
            ("ux", "odd_column", "odd_column"),
            ("fx", "odd_column", "odd_column"),
            ("\tλ😀x", "odd_column", "odd_column"),
            ("\tλ😀dx", "odd_column", "odd_column"),
            ("\tλ😀sx", "even_column", "odd_column"),
        ] {
            let source = [segment; 3].join("XX");
            let stride = segment.len() + 2;
            for (index, columns) in [[0, 0, 0], [0, 0, stride * 2], [0, stride, 0]]
                .into_iter()
                .enumerate()
            {
                let ranges = columns
                    .into_iter()
                    .enumerate()
                    .map(|(index, column)| Range {
                        start_byte: index * stride,
                        end_byte: index * stride + segment.len(),
                        start_point: Point::new(0, column),
                        end_point: Point::new(0, column + segment.len()),
                    })
                    .collect::<Vec<_>>();
                parser.set_included_ranges(&ranges).unwrap();
                let tree = parser.parse(&source).unwrap();
                assert!(!tree.root_node().has_error(), "{segment:?} {columns:?}");
                let kinds = tree
                    .root_node()
                    .named_children(&mut tree.walk())
                    .map(|node| node.kind())
                    .collect::<Vec<_>>();
                let second = if index == 2 {
                    shared_origin_second
                } else {
                    expected
                };
                assert_eq!(
                    kinds,
                    vec![expected, second, expected],
                    "{segment:?} {columns:?}"
                );
                parser.set_included_ranges(&[]).unwrap();
                let replacement = parser.parse(segment).unwrap();
                assert!(!replacement.root_node().has_error());
                assert_eq!(
                    replacement.root_node().named_child(0).unwrap().kind(),
                    expected
                );
            }
        }
    }
}

#[test]
fn test_column_query_replay_in_row_changing_ranges() {
    for mut parser in parsers_for_languages([
        get_test_fixture_language("column_replay"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("column_replay"),
    ]) {
        parser
            .set_included_ranges(&[
                Range {
                    start_byte: 0,
                    end_byte: 2,
                    start_point: Point::new(1, 2),
                    end_point: Point::new(1, 4),
                },
                Range {
                    start_byte: 4,
                    end_byte: 6,
                    start_point: Point::new(2, 3),
                    end_point: Point::new(2, 5),
                },
            ])
            .unwrap();
        let tree = parser.parse("axXXax").unwrap();
        assert_eq!(
            tree.root_node().to_sexp(),
            "(document (odd_column) (even_column))"
        );
    }
}

#[test]
fn test_scalar_column_replay_preserves_active_display_width() {
    for mut parser in parsers_for_languages([
        get_test_fixture_language("column_display_replay"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("column_display_replay"),
    ]) {
        parser
            .set_included_ranges(&[
                Range {
                    start_byte: 1,
                    end_byte: 15,
                    start_point: Point::new(0, 1),
                    end_point: Point::new(0, 15),
                },
                Range {
                    start_byte: 20,
                    end_byte: 22,
                    start_point: Point::new(1, 13),
                    end_point: Point::new(1, 15),
                },
            ])
            .unwrap();
        let source = b"abc \t\tbb\t \t\r\t\tbXXXXXc  ";
        for chunk in [1, 7, 256] {
            let tree = parser
                .parse_with_options(
                    &mut |offset, _| &source[offset..source.len().min(offset + chunk)],
                    None,
                )
                .unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(document (even_column) (odd_column))"
            );
        }
    }
}

#[test]
fn test_column_dependent_token_after_balancing_repeat() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("column_dependent_repeat"))
        .unwrap();
    let tree = parser.parse("\nax\na").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(document (newline) (word) (tail) (newline) (word))"
    );
    let tree = parser.parse("\na\nx\na").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(document (newline) (word) (newline) (head) (newline) (word))"
    );
}

#[test]
fn test_parsing_on_multiple_threads() {
    let this_file_source = include_str!("parser_test.rs");

    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();
    let tree = parser.parse(this_file_source).unwrap();

    let mut parse_threads = Vec::new();
    for thread_id in 1..5 {
        parse_threads.push(thread::spawn(move || {
            let mut prepended_source = String::new();
            for _ in 0..thread_id {
                prepended_source += "struct X {}\n\n";
            }
            prepended_source += this_file_source;

            let mut parser = Parser::new();
            parser.set_language(&get_language("rust")).unwrap();
            parser.parse(&prepended_source).unwrap()
        }));
    }

    let trees = parse_threads
        .into_iter()
        .map(|thread| thread.join().unwrap());
    let child_count_differences = trees
        .map(|t| t.root_node().child_count() - tree.root_node().child_count())
        .collect::<Vec<_>>();

    assert_eq!(child_count_differences, &[1, 2, 3, 4]);
}

#[test]
fn test_parsing_cancelled_by_another_thread() {
    let cancellation_flag = std::sync::Arc::new(AtomicUsize::new(0));
    let flag = cancellation_flag.clone();
    let callback = &mut |_: &ParseState| {
        if cancellation_flag.load(Ordering::SeqCst) != 0 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };

    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    // Long input - parsing succeeds
    let tree = parser.parse_with_options(
        &mut |offset, _| {
            if offset == 0 {
                " [".as_bytes()
            } else if offset >= 20000 {
                "".as_bytes()
            } else {
                "0,".as_bytes()
            }
        },
        Some(ParseOptions::new().progress_callback(callback)),
    );
    assert!(tree.is_some());

    let cancel_thread = thread::spawn(move || {
        thread::sleep(time::Duration::from_millis(100));
        flag.store(1, Ordering::SeqCst);
    });

    // Infinite input
    let tree = parser.parse_with_options(
        &mut |offset, _| {
            thread::yield_now();
            thread::sleep(time::Duration::from_millis(10));
            if offset == 0 { b" [" } else { b"0," }
        },
        Some(ParseOptions::new().progress_callback(callback)),
    );

    // Parsing returns None because it was cancelled.
    cancel_thread.join().unwrap();
    assert!(tree.is_none());
}

#[test]
fn test_parsing_with_a_timeout() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();
    let mut read_end = 0;
    let mut read = |offset: usize, _| {
        let chunk = match offset {
            0 => b" [".as_slice(),
            1 => b"[".as_slice(),
            _ if offset.is_multiple_of(2) => b",0".as_slice(),
            _ => b"0,".as_slice(),
        };
        read_end = read_end.max(offset + chunk.len());
        chunk
    };

    for timeout_micros in [1000, 5000] {
        let start_time = time::Instant::now();
        let tree = parser.parse_with_options(
            &mut read,
            Some(ParseOptions::new().progress_callback(&mut |_| {
                if start_time.elapsed().as_micros() > timeout_micros {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })),
        );
        assert!(tree.is_none());
        let elapsed = start_time.elapsed();
        assert!(elapsed.as_micros() > timeout_micros);
        assert!(elapsed < time::Duration::from_secs(1));
    }

    let source = format!(" [{}]", ",0".repeat(read_end / 2 + 1));
    let tree = parser.parse(source.as_bytes()).unwrap();
    let fresh = parser.parse(source.as_bytes()).unwrap();
    assert_eq!(tree.root_node().to_sexp(), fresh.root_node().to_sexp());
    assert_eq!(tree.root_node().child(0).unwrap().kind(), "array");
}

// The change in the first token keeps the offsets of all other tokens.
const CANCELED_SOURCE: &str = "[\"ok\", 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]";
const CHANGED_SOURCE: &str = "[null, 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]";

#[test]
fn test_canceled_parse_resumes_until_reset() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();

    assert!(cancel_parse(&mut parser).is_none());

    // Without calling reset, the parser continues from where it left off, so
    // it does not see the changes to the beginning of the source code.
    let tree = parser.parse(CHANGED_SOURCE).unwrap();
    assert_eq!(
        tree.root_node()
            .named_child(0)
            .unwrap()
            .named_child(0)
            .unwrap()
            .kind(),
        "string"
    );

    assert!(cancel_parse(&mut parser).is_none());

    // By calling reset, we force the parser to start over from scratch so
    // that it sees the changes to the beginning of the source code.
    parser.reset();
    let tree = parser.parse(CHANGED_SOURCE).unwrap();
    assert_eq!(
        tree.root_node()
            .named_child(0)
            .unwrap()
            .named_child(0)
            .unwrap()
            .kind(),
        "null"
    );
}

#[test]
fn test_changing_language_resets_canceled_parse() {
    allocations::record(|| {
        let mut parser = Parser::new();
        parser.set_language(&get_language("javascript")).unwrap();

        assert!(cancel_parse(&mut parser).is_none());

        // Changing the parser's language implicitly resets, discarding
        // the previous partial parse.
        parser.set_language(&get_language("json")).unwrap();
        let tree = parser.parse(CHANGED_SOURCE).unwrap();
        assert_eq!(
            tree.root_node()
                .named_child(0)
                .unwrap()
                .named_child(0)
                .unwrap()
                .kind(),
            "null"
        );
    });
}

#[test]
fn test_dropping_parser_with_canceled_parse() {
    allocations::record(|| {
        let mut parser = Parser::new();
        parser.set_language(&get_language("javascript")).unwrap();

        assert!(cancel_parse(&mut parser).is_none());

        // drop the parser when it has an unfinished parse
    });
}

fn cancel_parse(parser: &mut Parser) -> Option<Tree> {
    parser.parse_with_options(
        &mut |offset, _| CANCELED_SOURCE.as_bytes().get(offset..).unwrap_or_default(),
        Some(ParseOptions::new().progress_callback(&mut |_| ControlFlow::Break(()))),
    )
}

#[test]
fn test_parsing_cancellation_limits_acceptance_allocation() {
    let language = get_language("typescript/typescript");
    let source = format!("{}]", "a<b<".repeat(1000));
    let ((), complete_bytes) = allocations::record_allocated_bytes(|| {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(&source).unwrap();
        assert!(tree.root_node().has_error());
    });
    let ((), canceled_bytes) = allocations::record_allocated_bytes(|| {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse_with_options(
            &mut |offset, _| source.as_bytes().get(offset..).unwrap_or_default(),
            Some(ParseOptions::new().progress_callback(&mut |state| {
                if state.current_byte_offset() == source.len() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })),
        );
        assert!(tree.is_none());
    });
    assert!(
        canceled_bytes < complete_bytes / 2,
        "canceled parse allocated {canceled_bytes} bytes; complete parse allocated {complete_bytes}"
    );
}

#[test]
fn test_resumed_parse_recovers_like_an_uninterrupted_one() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    // The progress callback runs after a fixed number of operations, so the number of statements shifts the cancellations.
    for statement_count in 0..100 {
        let source = format!(
            "{}class A {{\n  b() {{\n    c(1",
            "a;\n".repeat(statement_count)
        );
        let expected = parser.parse(&source).unwrap().root_node().to_sexp();
        let mut read = |offset, _| source.as_bytes().get(offset..).unwrap_or_default();
        let resumed = (0..source.len() * 100).find_map(|_| {
            let mut cancel = |_: &ParseState| ControlFlow::Break(());
            parser.parse_with_options(
                &mut read,
                Some(ParseOptions::new().progress_callback(&mut cancel)),
            )
        });
        assert_eq!(
            resumed.unwrap().root_node().to_sexp(),
            expected,
            "{statement_count} statements"
        );
    }
}

#[test]
fn test_parsing_cancellation_resumes_acceptance() {
    let language = get_language("typescript/typescript");
    let source = format!("{}]", "a<b<".repeat(1000));
    allocations::record(|| {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let expected = parser.parse(&source).unwrap().root_node().to_sexp();
        let end_checks = Cell::new(0);
        let mut callback = |state: &ParseState| {
            if state.current_byte_offset() == source.len() {
                end_checks.set(end_checks.get() + 1);
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let mut read = |offset, _| source.as_bytes().get(offset..).unwrap_or_default();
        assert!(
            parser
                .parse_with_options(
                    &mut read,
                    Some(ParseOptions::new().progress_callback(&mut callback))
                )
                .is_none()
        );
        let mut completed = None;
        for _ in 0..source.len() * 2 {
            completed = parser.parse_with_options(
                &mut read,
                Some(ParseOptions::new().progress_callback(&mut callback)),
            );
            if completed.is_some() {
                break;
            }
        }
        assert_eq!(completed.unwrap().root_node().to_sexp(), expected);
        assert!(end_checks.get() > 1);

        let mut uninterrupted_checks = 0;
        let tree = parser
            .parse_with_options(
                &mut read,
                Some(ParseOptions::new().progress_callback(&mut |state| {
                    if state.current_byte_offset() == source.len() {
                        uninterrupted_checks += 1;
                    }
                    ControlFlow::Continue(())
                })),
            )
            .unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected);
        drop(tree);
        for stop_after in (1..uninterrupted_checks).step_by((uninterrupted_checks / 32).max(1)) {
            let mut checks = 0;
            let tree = parser.parse_with_options(
                &mut read,
                Some(ParseOptions::new().progress_callback(&mut |state| {
                    if state.current_byte_offset() == source.len() {
                        checks += 1;
                    }
                    if checks >= stop_after {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })),
            );
            assert!(tree.is_none());
            parser.reset();
            let tree = parser.parse("const valid = 1;").unwrap();
            assert!(!tree.root_node().has_error());
        }

        assert!(
            parser
                .parse_with_options(
                    &mut read,
                    Some(ParseOptions::new().progress_callback(&mut callback))
                )
                .is_none()
        );
    });
}

#[test]
fn test_parsing_with_timeout_during_balancing() {
    allocations::record(|| {
        let mut parser = Parser::new();
        parser.set_language(&get_language("javascript")).unwrap();

        let function_count: u32 = 4000;

        let code = "function() {}\n".repeat(function_count as usize);
        let mut current_byte_offset = 0;
        let mut in_balancing = false;
        let tree = parser.parse_with_options(
            &mut |offset, _| {
                if offset >= code.len() {
                    &[]
                } else {
                    &code.as_bytes()[offset..]
                }
            },
            Some(ParseOptions::new().progress_callback(&mut |state| {
                // The parser will call the progress_callback during parsing, and at the very end
                // during tree-balancing. For very large trees, this balancing act can take quite
                // some time, so we want to verify that timing out during this operation is
                // possible.
                //
                // We verify this by checking the current byte offset, as this number will *not* be
                // updated during tree balancing. If we see the same offset twice, we know that we
                // are in the balancing phase.
                if state.current_byte_offset() != current_byte_offset {
                    current_byte_offset = state.current_byte_offset();
                    ControlFlow::Continue(())
                } else {
                    in_balancing = true;
                    ControlFlow::Break(())
                }
            })),
        );

        assert!(tree.is_none());
        assert!(in_balancing);

        // This should not cause an assertion failure.
        parser.reset();
        let tree = parser.parse_with_options(
            &mut |offset, _| {
                if offset >= code.len() {
                    &[]
                } else {
                    &code.as_bytes()[offset..]
                }
            },
            Some(ParseOptions::new().progress_callback(&mut |state| {
                if state.current_byte_offset() != current_byte_offset {
                    current_byte_offset = state.current_byte_offset();
                    ControlFlow::Continue(())
                } else {
                    in_balancing = true;
                    ControlFlow::Break(())
                }
            })),
        );

        assert!(tree.is_none());
        assert!(in_balancing);

        // If we resume parsing (implying we didn't call `parser.reset()`), we should be able to
        // finish parsing the tree, continuing from where we left off.
        let tree = parser
            .parse_with_options(
                &mut |offset, _| {
                    if offset >= code.len() {
                        &[]
                    } else {
                        &code.as_bytes()[offset..]
                    }
                },
                Some(ParseOptions::new().progress_callback(&mut |state| {
                    // Because we've already finished parsing, we should only be resuming the
                    // balancing phase.
                    assert_eq!(state.current_byte_offset(), current_byte_offset);
                    ControlFlow::Continue(())
                })),
            )
            .unwrap();
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().child_count(), function_count);
    });
}

#[test]
fn test_parsing_with_timeout_when_error_detected() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();

    // Parse an infinitely-long array, but insert an error after 1000 characters.
    let mut offset = 0;
    let erroneous_code = "!,";
    let tree = parser.parse_with_options(
        &mut |i, _| match i {
            0 => "[",
            1..=1000 => "0,",
            _ => erroneous_code,
        },
        Some(ParseOptions::new().progress_callback(&mut |state| {
            offset = state.current_byte_offset();
            if state.has_error() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })),
    );

    // The callback is called at the end of parsing, however, what we're asserting here is that
    // parsing ends immediately as the error is detected. This is verified by checking the offset
    // of the last byte processed is the length of the erroneous code we inserted, aka, 1002, or
    // 1000 + the length of the erroneous code.
    assert_eq!(offset, 1000 + erroneous_code.len());
    assert!(tree.is_none());
}

#[test]
fn test_reusing_included_ranges() {
    use tree_sitter::ffi;

    let ranges = [0, 2, 4].map(|start| Range {
        start_byte: start,
        end_byte: start + 1,
        start_point: Point::new(0, start),
        end_point: Point::new(0, start + 1),
    });
    let mut parser = Parser::new();
    parser.set_included_ranges(&ranges).unwrap();
    for offset in [0, 1] {
        let raw = parser.into_raw();
        let mut count = 0;
        // The Rust getter copies the ranges. Only the C API exposes the parser's own list.
        unsafe {
            let current = ffi::ts_parser_included_ranges(raw, &raw mut count);
            parser = Parser::from_raw(raw);
            assert_eq!(count, 3);
            assert!(ffi::ts_parser_set_included_ranges(
                raw,
                current.add(offset),
                count - offset as u32,
            ));
        }
        assert_eq!(parser.included_ranges(), &ranges[offset..]);
    }
}

#[test]
fn test_parsing_with_one_included_range() {
    let source_code = "<span>hi</span><script>console.log('sup');</script>";

    let mut parser = Parser::new();
    parser.set_language(&get_language("html")).unwrap();
    let html_tree = parser.parse(source_code).unwrap();
    let script_content_node = html_tree.root_node().child(1).unwrap().child(1).unwrap();
    assert_eq!(script_content_node.kind(), "raw_text");

    assert_eq!(
        parser.included_ranges(),
        &[Range {
            start_byte: 0,
            end_byte: u32::MAX as usize,
            start_point: Point::new(0, 0),
            end_point: Point::new(u32::MAX as usize, u32::MAX as usize),
        }]
    );
    parser
        .set_included_ranges(&[script_content_node.range()])
        .unwrap();
    assert_eq!(parser.included_ranges(), &[script_content_node.range()]);
    parser.set_language(&get_language("javascript")).unwrap();
    let js_tree = parser.parse(source_code).unwrap();

    assert_eq!(
        js_tree.root_node().to_sexp(),
        concat!(
            "(program (expression_statement (call_expression ",
            "function: (member_expression object: (identifier) property: (property_identifier)) ",
            "arguments: (arguments (string (string_fragment))))))",
        )
    );
    assert_eq!(
        js_tree.root_node().start_position(),
        Point::new(0, source_code.find("console").unwrap())
    );
    assert_eq!(js_tree.included_ranges(), &[script_content_node.range()]);
}

#[test]
fn test_contiguous_included_ranges_preserve_javascript_expressions() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    for source in [
        "foo(bar)",
        "a + b",
        "x.y(z)",
        "function f() { return value; }",
    ] {
        parser.set_included_ranges(&[]).unwrap();
        let expected = parser.parse(source).unwrap().root_node().to_sexp();
        for split in 1..source.len() {
            let ranges = [
                Range {
                    start_byte: 0,
                    end_byte: split,
                    start_point: Point::new(0, 0),
                    end_point: Point::new(0, split),
                },
                Range {
                    start_byte: split,
                    end_byte: source.len(),
                    start_point: Point::new(0, split),
                    end_point: Point::new(0, source.len()),
                },
            ];
            let with_empty = [
                Range {
                    end_byte: 0,
                    end_point: Point::new(0, 0),
                    ..ranges[0]
                },
                ranges[0],
                Range {
                    end_byte: split,
                    end_point: Point::new(0, split),
                    ..ranges[1]
                },
                ranges[1],
            ];
            for ranges in [&ranges[..], &with_empty[..]] {
                parser.set_included_ranges(ranges).unwrap();
                let tree = parser.parse(source).unwrap();
                assert_eq!(
                    tree.root_node().to_sexp(),
                    expected,
                    "{source:?} at {split}"
                );
                assert_eq!(tree.included_ranges(), ranges);
            }
        }
    }
}

#[test]
fn test_empty_included_ranges_preserve_disjoint_statement_boundaries() {
    let range = |start, end| Range {
        start_byte: start,
        end_byte: end,
        start_point: Point::new(0, start),
        end_point: Point::new(0, end),
    };
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let ranges = [range(0, 3), range(6, 11)];
    parser.set_included_ranges(&ranges).unwrap();
    let expected = parser.parse("foo   (bar)   ").unwrap();
    assert_eq!(
        expected.root_node().to_sexp(),
        "(program (expression_statement (identifier)) (expression_statement (parenthesized_expression (identifier))))"
    );
    for ranges in [
        vec![range(0, 3), range(4, 4), range(6, 11)],
        vec![
            range(0, 0),
            range(0, 3),
            range(3, 3),
            range(4, 4),
            range(5, 5),
            range(6, 11),
            range(13, 13),
        ],
    ] {
        parser.set_included_ranges(&ranges).unwrap();
        let tree = parser.parse("foo   (bar)   ").unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected.root_node().to_sexp());
        let root = tree.root_node();
        assert_eq!(root.named_child(0).unwrap().byte_range(), 0..3);
        let expression = root.named_child(1).unwrap().named_child(0).unwrap();
        assert_eq!(expression.byte_range(), 6..11);
        assert_eq!(tree.included_ranges(), ranges);
    }
}

#[test]
fn test_parsing_with_empty_included_ranges_and_parser_reuse() {
    let source = "// header\n[0, // first\n1, // second\n2] // footer\n";
    let ranges = ["[0, ", "1, ", "2]"]
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let start_byte = source.find(text).unwrap();
            Range {
                start_byte,
                end_byte: start_byte + text.len(),
                start_point: Point::new(i + 1, 0),
                end_point: Point::new(i + 1, text.len()),
            }
        })
        .collect::<Vec<_>>();
    let empty_range = |byte, point| Range {
        start_byte: byte,
        end_byte: byte,
        start_point: point,
        end_point: point,
    };
    let mut ranges_with_empty = vec![empty_range(0, Point::new(0, 0))];
    for range in &ranges {
        ranges_with_empty.extend([
            empty_range(range.start_byte, range.start_point),
            *range,
            empty_range(range.end_byte, range.end_point),
        ]);
    }
    ranges_with_empty.push(empty_range(source.len(), Point::new(4, 0)));

    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();
    for included_ranges in [&ranges, &ranges_with_empty, &ranges] {
        parser.set_included_ranges(included_ranges).unwrap();
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        assert_eq!(
            root.to_sexp(),
            "(document (array (number) (number) (number)))"
        );
        let array = root.named_child(0).unwrap();
        for (i, range) in ranges.iter().enumerate() {
            let number = array.named_child(i as u32).unwrap();
            let start = range.start_byte + usize::from(i == 0);
            assert_eq!(number.start_byte(), start);
            assert_eq!(number.end_byte(), start + 1);
            assert_eq!(
                number.start_position(),
                Point::new(i + 1, usize::from(i == 0))
            );
        }
    }

    parser
        .set_included_ranges(&[
            empty_range(0, Point::new(0, 0)),
            empty_range(ranges[0].start_byte, ranges[0].start_point),
            empty_range(source.len(), Point::new(4, 0)),
        ])
        .unwrap();
    let tree = parser.parse(source).unwrap();
    assert_eq!(tree.root_node().to_sexp(), "(document)");
    assert_eq!(tree.root_node().start_byte(), source.len());
    assert_eq!(tree.root_node().end_byte(), source.len());
}

#[test]
fn test_parsing_with_multiple_included_ranges() {
    let source_code = "html `<div>Hello, ${name.toUpperCase()}, it's <b>${now()}</b>.</div>`";

    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let js_tree = parser.parse(source_code).unwrap();
    let template_string_node = js_tree
        .root_node()
        .descendant_for_byte_range(
            source_code.find("`<").unwrap(),
            source_code.find(">`").unwrap(),
        )
        .unwrap();
    assert_eq!(template_string_node.kind(), "template_string");

    let open_quote_node = template_string_node.child(0).unwrap();
    let interpolation_node1 = template_string_node.child(2).unwrap();
    let interpolation_node2 = template_string_node.child(4).unwrap();
    let close_quote_node = template_string_node.child(6).unwrap();

    parser.set_language(&get_language("html")).unwrap();
    let html_ranges = &[
        Range {
            start_byte: open_quote_node.end_byte(),
            start_point: open_quote_node.end_position(),
            end_byte: interpolation_node1.start_byte(),
            end_point: interpolation_node1.start_position(),
        },
        Range {
            start_byte: interpolation_node1.end_byte(),
            start_point: interpolation_node1.end_position(),
            end_byte: interpolation_node2.start_byte(),
            end_point: interpolation_node2.start_position(),
        },
        Range {
            start_byte: interpolation_node2.end_byte(),
            start_point: interpolation_node2.end_position(),
            end_byte: close_quote_node.start_byte(),
            end_point: close_quote_node.start_position(),
        },
    ];
    parser.set_included_ranges(html_ranges).unwrap();
    let html_tree = parser.parse(source_code).unwrap();

    assert_eq!(
        html_tree.root_node().to_sexp(),
        concat!(
            "(document (element",
            " (start_tag (tag_name))",
            " (text)",
            " (element (start_tag (tag_name)) (end_tag (tag_name)))",
            " (text)",
            " (end_tag (tag_name))))",
        )
    );
    assert_eq!(html_tree.included_ranges(), html_ranges);

    let div_element_node = html_tree.root_node().child(0).unwrap();
    let hello_text_node = div_element_node.child(1).unwrap();
    let b_element_node = div_element_node.child(2).unwrap();
    let b_start_tag_node = b_element_node.child(0).unwrap();
    let b_end_tag_node = b_element_node.child(1).unwrap();

    assert_eq!(hello_text_node.kind(), "text");
    assert_eq!(
        hello_text_node.start_byte(),
        source_code.find("Hello").unwrap()
    );
    assert_eq!(
        hello_text_node.end_byte(),
        source_code.find(" <b>").unwrap()
    );

    assert_eq!(b_start_tag_node.kind(), "start_tag");
    assert_eq!(
        b_start_tag_node.start_byte(),
        source_code.find("<b>").unwrap()
    );
    assert_eq!(
        b_start_tag_node.end_byte(),
        source_code.find("${now()}").unwrap()
    );

    assert_eq!(b_end_tag_node.kind(), "end_tag");
    assert_eq!(
        b_end_tag_node.start_byte(),
        source_code.find("</b>").unwrap()
    );
    assert_eq!(
        b_end_tag_node.end_byte(),
        source_code.find(".</div>").unwrap()
    );
}

#[test]
fn test_long_failed_ascii_lookahead_is_lexed_in_linear_time() {
    let grammar = serde_json::json!({
        "name": "unfinished_links",
        "extras": [],
        "rules": {
            "document": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "link"},
                {"type": "SYMBOL", "name": "text"},
                {"type": "STRING", "value": "\n"},
            ]}},
            "link": {"type": "TOKEN", "content": {"type": "PATTERN", "value": "\\[\\[[^\\]\\n]*\\]\\]"}},
            "text": {"type": "TOKEN", "content": {"type": "CHOICE", "members": [
                {"type": "STRING", "value": "["},
                {"type": "STRING", "value": "]"},
                {"type": "PATTERN", "value": "[^\\[\\]\\n]+"},
            ]}},
        },
    })
    .to_string();
    let (name, code) = generate_parser(&grammar).unwrap();
    let language = get_test_language(&name, &code, None);
    for included_range in [false, true] {
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let mut measure_fastest = |count: usize| {
            let source = format!("{}\nafter\n", "[[draft ".repeat(count));
            if included_range {
                parser
                    .set_included_ranges(&[Range {
                        start_byte: 0,
                        end_byte: source.len(),
                        start_point: Point::new(0, 0),
                        end_point: Point::new(2, 0),
                    }])
                    .unwrap();
            }
            fastest_thread_time_per_run(Duration::from_millis(50), || {
                assert!(!parser.parse(&source).unwrap().root_node().has_error());
            })
        };
        let t_small = measure_fastest(400);
        let t_large = measure_fastest(3200);
        // Eight times the input takes about eight times as long; rescanning each unfinished link takes 64 times.
        assert!(
            t_large < t_small * 18,
            "included_range={included_range}: small={t_small:?}, large={t_large:?}"
        );
    }
}

#[test]
fn test_empty_token_at_later_included_range_start_ends_at_previous_range_end() {
    let source_code = "`EXCLUDED`   ";
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("nullable_regex_parts"))
        .unwrap();
    parser
        .set_included_ranges(&[
            Range {
                start_byte: 0,
                end_byte: 1,
                start_point: Point::new(0, 0),
                end_point: Point::new(0, 1),
            },
            Range {
                start_byte: 9,
                end_byte: 13,
                start_point: Point::new(0, 9),
                end_point: Point::new(0, 13),
            },
        ])
        .unwrap();
    let tree = parser.parse(source_code).unwrap();
    let content = tree.root_node().child(1).unwrap();
    assert_eq!(content.kind(), "raw_content");
    assert_eq!(content.byte_range(), 1..1);
}

#[test]
fn test_skipped_errors_stay_inside_their_included_ranges() {
    let mut parser = Parser::new();
    let mut error_and_next_range = |language, source: &str, first_end, second_start, end| {
        parser.set_language(&language).unwrap();
        let position = |byte: usize| {
            let line_start = source[..byte].rfind('\n').map_or(0, |i| i + 1);
            Point::new(source[..byte].matches('\n').count(), byte - line_start)
        };
        let range = |start_byte, end_byte| Range {
            start_byte,
            end_byte,
            start_point: position(start_byte),
            end_point: position(end_byte),
        };
        parser
            .set_included_ranges(&[range(0, first_end), range(second_start, end)])
            .unwrap();
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert_eq!(root.child_count(), 2, "{}", root.to_sexp());
        [root.child(0).unwrap(), root.child(1).unwrap()].map(|node| {
            assert_eq!(node.start_position(), position(node.start_byte()));
            assert_eq!(node.end_position(), position(node.end_byte()));
            node.byte_range()
        })
    };

    // The error ends with the first range. The scanner then returns an empty token at the start of the second one.
    let scanner_language = get_test_fixture_language("external_unicode_column_alignment");
    assert_eq!(
        error_and_next_range(scanner_language, "x\n-", 1, 2, 3),
        [0..1, 1..3]
    );
    // Only a separator precedes the error in the first range.
    assert_eq!(
        error_and_next_range(get_language("json"), " \n/* gap */\n@1", 1, 12, 14),
        [12..13, 13..14]
    );
}

#[test]
fn test_parsing_with_included_range_containing_mismatched_positions() {
    let source_code = "<div>test</div>{_ignore_this_part_}";

    let mut parser = Parser::new();
    parser.set_language(&get_language("html")).unwrap();

    let end_byte = source_code.find("{_ignore_this_part_").unwrap();

    let range_to_parse = Range {
        start_byte: 0,
        start_point: Point {
            row: 10,
            column: 12,
        },
        end_byte,
        end_point: Point {
            row: 10,
            column: 12 + end_byte,
        },
    };

    parser.set_included_ranges(&[range_to_parse]).unwrap();

    let html_tree = parser
        .parse_with_options(&mut chunked_input(source_code, 3), None)
        .unwrap();

    assert_eq!(html_tree.root_node().range(), range_to_parse);

    assert_eq!(
        html_tree.root_node().to_sexp(),
        "(document (element (start_tag (tag_name)) (text) (end_tag (tag_name))))"
    );
}

#[test]
fn test_parsing_error_in_invalid_included_ranges() {
    let mut parser = Parser::new();

    // Ranges are not ordered
    let error = parser
        .set_included_ranges(&[
            Range {
                start_byte: 23,
                end_byte: 29,
                start_point: Point::new(0, 23),
                end_point: Point::new(0, 29),
            },
            Range {
                start_byte: 0,
                end_byte: 5,
                start_point: Point::new(0, 0),
                end_point: Point::new(0, 5),
            },
            Range {
                start_byte: 50,
                end_byte: 60,
                start_point: Point::new(0, 50),
                end_point: Point::new(0, 60),
            },
        ])
        .unwrap_err();
    assert_eq!(error, IncludedRangesError(1));

    // Range ends before it starts
    let error = parser
        .set_included_ranges(&[Range {
            start_byte: 10,
            end_byte: 5,
            start_point: Point::new(0, 10),
            end_point: Point::new(0, 5),
        }])
        .unwrap_err();
    assert_eq!(error, IncludedRangesError(0));
}

#[test]
fn test_parsing_utf16_code_with_errors_at_the_end_of_an_included_range() {
    let source_code = "<script>a.</script>";
    let utf16_source_code = source_code
        .encode_utf16()
        .map(u16::to_le)
        .collect::<Vec<_>>();

    let start_byte = 2 * source_code.find("a.").unwrap();
    let end_byte = 2 * source_code.find("</script>").unwrap();

    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    parser
        .set_included_ranges(&[Range {
            start_byte,
            end_byte,
            start_point: Point::new(0, start_byte),
            end_point: Point::new(0, end_byte),
        }])
        .unwrap();
    let tree = parser.parse_utf16_le(&utf16_source_code).unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        concat!(
            "(program (expression_statement (member_expression ",
            "object: (identifier) property: (MISSING property_identifier))))"
        )
    );
}

#[test]
fn test_parsing_with_external_scanner_that_uses_included_range_boundaries() {
    let source_code = "a <%= b() %> c <% d() %>";
    let range1_start_byte = source_code.find(" b() ").unwrap();
    let range1_end_byte = range1_start_byte + " b() ".len();
    let range2_start_byte = source_code.find(" d() ").unwrap();
    let range2_end_byte = range2_start_byte + " d() ".len();

    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    parser
        .set_included_ranges(&[
            Range {
                start_byte: range1_start_byte,
                end_byte: range1_end_byte,
                start_point: Point::new(0, range1_start_byte),
                end_point: Point::new(0, range1_end_byte),
            },
            Range {
                start_byte: range2_start_byte,
                end_byte: range2_end_byte,
                start_point: Point::new(0, range2_start_byte),
                end_point: Point::new(0, range2_end_byte),
            },
        ])
        .unwrap();

    let tree = parser.parse(source_code).unwrap();
    let root = tree.root_node();
    let statement1 = root.child(0).unwrap();
    let statement2 = root.child(1).unwrap();

    assert_eq!(
        root.to_sexp(),
        concat!(
            "(program",
            " (expression_statement (call_expression function: (identifier) arguments: (arguments)))",
            " (expression_statement (call_expression function: (identifier) arguments: (arguments))))"
        )
    );

    assert_eq!(statement1.start_byte(), source_code.find("b()").unwrap());
    assert_eq!(statement1.end_byte(), source_code.find(" %> c").unwrap());
    assert_eq!(statement2.start_byte(), source_code.find("d()").unwrap());
    assert_eq!(statement2.end_byte(), source_code.len() - " %>".len());
}

#[test]
fn test_parsing_with_included_ranges_and_missing_tokens() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "test_leading_missing_token",
            "rules": {
                "program": {
                    "type": "SEQ",
                    "members": [
                        {"type": "SYMBOL", "name": "A"},
                        {"type": "SYMBOL", "name": "b"},
                        {"type": "SYMBOL", "name": "c"},
                        {"type": "SYMBOL", "name": "A"},
                        {"type": "SYMBOL", "name": "b"},
                        {"type": "SYMBOL", "name": "c"}
                    ]
                },
                "A": {"type": "SYMBOL", "name": "a"},
                "a": {"type": "STRING", "value": "a"},
                "b": {"type": "STRING", "value": "b"},
                "c": {"type": "STRING", "value": "c"}
            }
        }"#,
    )
    .unwrap();

    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();

    // There's a missing `a` token at the beginning of the code. It must be inserted
    // at the beginning of the first included range, not at {0, 0}.
    let source_code = "__bc__bc__";
    parser
        .set_included_ranges(&[
            Range {
                start_byte: 2,
                end_byte: 4,
                start_point: Point::new(0, 2),
                end_point: Point::new(0, 4),
            },
            Range {
                start_byte: 6,
                end_byte: 8,
                start_point: Point::new(0, 6),
                end_point: Point::new(0, 8),
            },
        ])
        .unwrap();

    let tree = parser.parse(source_code).unwrap();
    let root = tree.root_node();
    assert_eq!(
        root.to_sexp(),
        "(program (A (MISSING a)) (b) (c) (A (MISSING a)) (b) (c))"
    );
    assert_eq!(root.start_byte(), 2);
    assert_eq!(root.child(3).unwrap().start_byte(), 4);
}

#[test]
fn test_keyword_guard_preserves_trailing_input() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "keyword_guard_trailing_input",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "SEQ", "members": [
                        {"type": "SYMBOL", "name": "_m"},
                        {"type": "SYMBOL", "name": "_m"}
                    ]}
                ]},
                "_m": {"type": "IMMEDIATE_TOKEN", "content": {
                    "type": "PREC", "value": 2,
                    "content": {"type": "STRING", "value": "mat"}
                }},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"}
            }
        }"#,
    )
    .unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();

    for source in ["at at", "at box", "box box", "matmat box"] {
        let tree = parser.parse(source).unwrap();
        assert!(tree.root_node().has_error(), "{source}");
        assert_eq!(tree.root_node().end_byte(), source.len(), "{source}");
    }
    for source in ["at", "matmat", "at ", "matmat \n"] {
        let tree = parser.parse(source).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
    }
}

#[test]
fn test_keyword_boundary_after_reduction() {
    let (parser_name, parser_code) = generate_parser(
        r##"{
            "name": "keyword_boundary_after_reduction",
            "word": "word",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "comparison"},
                    {"type": "SYMBOL", "name": "collision"},
                    {"type": "SYMBOL", "name": "word"}
                ]},
                "comparison": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "if"},
                    {"type": "SYMBOL", "name": "operand"},
                    {"type": "TOKEN", "content": {"type": "PREC", "value": 1, "content": {"type": "PATTERN", "value": "is(?:b)?"}}},
                    {"type": "CHOICE", "members": [
                        {"type": "STRING", "value": "#"}, {"type": "BLANK"}
                    ]},
                    {"type": "SYMBOL", "name": "word"}
                ]},
                "operand": {"type": "CHOICE", "members": [
                    {"type": "SEQ", "members": [
                        {"type": "STRING", "value": "("},
                        {"type": "SYMBOL", "name": "word"},
                        {"type": "STRING", "value": ")"}
                    ]},
                    {"type": "SEQ", "members": [
                        {"type": "STRING", "value": "a:"},
                        {"type": "SYMBOL", "name": "immediate_identifier"}
                    ]}
                ]},
                "collision": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "choose"},
                    {"type": "CHOICE", "members": [
                        {"type": "TOKEN", "content": {"type": "PREC", "value": 1, "content": {"type": "PATTERN", "value": "is(?:b)?"}}},
                        {"type": "SYMBOL", "name": "immediate_identifier"}
                    ]},
                    {"type": "STRING", "value": ";"}
                ]},
                "immediate_identifier": {"type": "IMMEDIATE_TOKEN", "content": {
                    "type": "PATTERN", "value": "[a-zA-Z_0-9#]+"
                }},
                "word": {"type": "PATTERN", "value": "[a-zA-Z_][a-zA-Z_0-9#]*"}
            }
        }"##,
    )
    .unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();

    for source in [
        "if (value) is# other",
        "if (value) isb# other",
        "if a:value is# other",
        "if (value) is other",
    ] {
        let tree = parser.parse(source).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{source}: {}",
            tree.root_node().to_sexp()
        );
        assert_eq!(
            tree.root_node().named_child(0).unwrap().kind(),
            "comparison"
        );
    }
    for source in ["is#name", "isb#name", "isother"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(program (word))");
        assert_eq!(
            tree.root_node().named_child(0).unwrap().end_byte(),
            source.len()
        );
    }
}

#[test]
fn test_keyword_boundary_with_negative_precedence() {
    for prec in [0, -1] {
        let (parser_name, parser_code) = generate_parser(&format!(
            r#"{{
            "name": "test_keyword_boundary_with_negative_precedence_{}",
            "word": "word",
            "rules": {{
                "program": {{"type": "CHOICE", "members": [
                    {{"type": "SYMBOL", "name": "word"}},
                    {{"type": "SEQ", "members": [{{"type": "SYMBOL", "name": "kw"}}, {{"type": "SYMBOL", "name": "word"}}]}},
                    {{"type": "SEQ", "members": [{{"type": "SYMBOL", "name": "word"}}, {{"type": "CHOICE", "members": [{{"type": "SYMBOL", "name": "kw"}}, {{"type": "STRING", "value": "a-"}}]}}]}},
                    {{"type": "SEQ", "members": [{{"type": "STRING", "value": "!"}}, {{"type": "SYMBOL", "name": "kw"}}, {{"type": "STRING", "value": "b"}}]}}
                ]}},
                "kw": {{"type": "TOKEN", "content": {{"type": "PREC", "value": 1, "content": {{"type": "STRING", "value": "a"}}}}}},
                "word": {{"type": "TOKEN", "content": {{"type": "PREC", "value": {prec}, "content": {{"type": "PATTERN", "value": "[a-z]+"}}}}}}
            }}
        }}"#, if prec < 0 {"neg"} else {"zero"}
        )).unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&parser_name, &parser_code, None))
            .unwrap();
        let t = parser.parse("!ab").unwrap();
        assert!(
            t.root_node().has_error(),
            "prec={prec}: {}",
            t.root_node().to_sexp()
        );
    }
}

#[test]
fn test_nonkeyword_preserves_wrapped_token_immediacy() {
    let mut languages = HashMap::new();
    for (expression, allows_space) in [
        ("token(token.immediate('if'))", false),
        ("token(prec(2, token.immediate('if')))", true),
        ("token(token(prec(2, token.immediate('if'))))", true),
        ("token.immediate(prec(2, 'if'))", false),
    ] {
        for nonkeyword in [false, true] {
            let expression = if nonkeyword {
                format!("token.nonkeyword({expression})")
            } else {
                expression.to_string()
            };
            let grammar = format!(
                "module.exports = grammar({{ name: 'wrapped_token_immediacy', rules: {{ source_file: _ => seq('p', {expression}, 'x') }} }});"
            );
            let temporary_root =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
            std::fs::create_dir_all(&temporary_root).unwrap();
            let file = tempfile::Builder::new()
                .suffix(".js")
                .tempfile_in(temporary_root)
                .unwrap();
            std::fs::write(file.path(), grammar).unwrap();
            let json = load_grammar_file(file.path(), None).unwrap();
            for mut parser in parsers_for_variant(&mut languages, &json) {
                for (source, valid) in [("pifx", true), ("p ifx", allows_space)] {
                    let tree = parser.parse(source).unwrap();
                    let root = tree.root_node();
                    assert_eq!(
                        !root.has_error(),
                        valid,
                        "{expression}: {source:?}: {}",
                        root.to_sexp()
                    );
                    assert_eq!(root.end_byte(), source.len());
                }
            }
        }
    }
}

#[test]
fn test_nonkeyword_preserves_other_keyword_boundaries() {
    let long_keyword = format!("iffy{}", "z".repeat(4200));
    let long_input = format!("{long_keyword}name");
    for (raw, keyword, raw_input) in [
        ("do", "if", "doname"),
        ("if", "if", "ifname"),
        ("if", "iffy", "iffyname"),
        ("if", long_keyword.as_str(), long_input.as_str()),
    ] {
        let (keyword_expression, keyword_definition) = if keyword == long_keyword {
            (
                "$.long_keyword".to_owned(),
                format!("long_keyword: _ => '{keyword}',"),
            )
        } else {
            (format!("'{keyword}'"), String::new())
        };
        let grammar = format!(
            r"module.exports = grammar({{
            name: 'nonkeyword_shared_state', word: $ => $.identifier, extras: _ => [/[\s\u2003]/],
            rules: {{ source_file: $ => choice($.ordinary, $.raw),
                ordinary: $ => seq({keyword_expression}, $.identifier),
                {keyword_definition}
                raw: $ => seq(token.nonkeyword('{raw}'), $.identifier),
                identifier: _ => /[a-zé]+/ }}
        }});"
        );
        let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
        std::fs::create_dir_all(&temporary_root).unwrap();
        let file = tempfile::Builder::new()
            .suffix(".js")
            .tempfile_in(temporary_root)
            .unwrap();
        std::fs::write(file.path(), grammar).unwrap();
        let json = load_grammar_file(file.path(), None).unwrap();
        for mut parser in parsers_for_grammar(&json) {
            for prefix in ["", " ", "\u{2003}"] {
                if raw == "do" {
                    let source = format!("{prefix}ifname");
                    let tree = parser.parse(&source).unwrap();
                    assert!(
                        tree.root_node().has_error(),
                        "{source}: {}",
                        tree.root_node().to_sexp()
                    );
                }
                for (source, kind) in [
                    (format!("{prefix}{keyword} name"), "ordinary"),
                    (format!("{prefix}{raw_input}"), "raw"),
                ] {
                    for encoding in ["utf8", "utf16le", "utf16be"] {
                        let (tree, start, end) = match encoding {
                            "utf16le" => (
                                parser
                                    .parse_utf16_le(
                                        source.encode_utf16().map(u16::to_le).collect::<Vec<_>>(),
                                    )
                                    .unwrap(),
                                prefix.encode_utf16().count() * 2,
                                source.encode_utf16().count() * 2,
                            ),
                            "utf16be" => (
                                parser
                                    .parse_utf16_be(
                                        source.encode_utf16().map(u16::to_be).collect::<Vec<_>>(),
                                    )
                                    .unwrap(),
                                prefix.encode_utf16().count() * 2,
                                source.encode_utf16().count() * 2,
                            ),
                            _ => (parser.parse(&source).unwrap(), prefix.len(), source.len()),
                        };
                        let root = tree.root_node();
                        assert!(!root.has_error(), "{source}: {}", root.to_sexp());
                        assert_eq!(root.end_byte(), end);
                        let statement = root.named_child(0).unwrap();
                        assert_eq!(statement.kind(), kind, "{source}");
                        let length = if kind == "raw" {
                            raw.len()
                        } else {
                            keyword.len()
                        } * if encoding == "utf8" { 1 } else { 2 };
                        assert_eq!(
                            statement.child(0).unwrap().byte_range(),
                            start..start + length
                        );
                    }
                }
            }
            if raw == "if" && keyword == "iffy" {
                for (source, split, raw_end) in [("if@@fyname", 2, 2), ("i@@ffyname", 1, 4)] {
                    parser
                        .set_included_ranges(&[
                            Range {
                                start_byte: 0,
                                end_byte: split,
                                start_point: Point::new(0, 0),
                                end_point: Point::new(0, split),
                            },
                            Range {
                                start_byte: split + 2,
                                end_byte: source.len(),
                                start_point: Point::new(0, split + 2),
                                end_point: Point::new(0, source.len()),
                            },
                        ])
                        .unwrap();
                    let tree = parser.parse(source).unwrap();
                    assert!(
                        !tree.root_node().has_error(),
                        "{}",
                        tree.root_node().to_sexp()
                    );
                    let statement = tree.root_node().named_child(0).unwrap();
                    assert_eq!(statement.kind(), "raw");
                    assert_eq!(statement.child(0).unwrap().byte_range(), 0..raw_end);
                }
            }
        }
    }
}

#[test]
fn test_nonkeyword_fallback_bounds_streamed_lookahead() {
    let grammar = serde_json::json!({
        "name": "bounded_nonkeyword_lookahead",
        "word": "identifier",
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "NONKEYWORD_TOKEN", "content": {"type": "STRING", "value": "if"}},
                {"type": "NONKEYWORD_TOKEN", "content": {"type": "STRING", "value": "fy"}},
                {"type": "STRING", "value": "iffy"}
            ]}},
            "identifier": {"type": "PATTERN", "value": "[a-z]+"}
        }
    });
    let repetitions = 512;
    let source = "iffy".repeat(repetitions);
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        let mut reads = 0;
        let tree = parser
            .parse_with_options(
                &mut |byte, _| {
                    reads += 1;
                    &source.as_bytes()[byte..(byte + 1).min(source.len())]
                },
                None,
            )
            .unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        assert_eq!(root.byte_range(), 0..source.len());
        assert_eq!(
            root.child_count(),
            u32::try_from(repetitions * 2 - 1).unwrap()
        );
        assert_eq!(
            root.child(0).unwrap().utf8_text(source.as_bytes()).unwrap(),
            "if"
        );
        assert_eq!(
            root.child(1).unwrap().utf8_text(source.as_bytes()).unwrap(),
            "fy"
        );
        assert_eq!(
            root.child(root.child_count() - 1)
                .unwrap()
                .utf8_text(source.as_bytes())
                .unwrap(),
            "iffy"
        );
        assert!(
            reads < source.len() * 16,
            "{reads} reads for {} bytes",
            source.len()
        );
    }
}

#[test]
fn test_nonkeyword_fallback_respects_lexical_precedence() {
    for (raw_precedence, keyword_precedence, expected) in
        [(2, 1, "raw"), (1, 2, "ordinary"), (0, 0, "ordinary")]
    {
        let grammar = format!(
            r"module.exports = grammar({{
            name: 'nonkeyword_fallback_precedence', word: $ => $.identifier,
            rules: {{ source_file: $ => choice($.ordinary, $.raw, $.raw_long),
                ordinary: $ => seq(token(prec({keyword_precedence}, 'iffy')), '!'),
                raw: $ => seq(token.nonkeyword(prec({raw_precedence}, 'if')), $.identifier, '!'),
                raw_long: $ => seq(token.nonkeyword(prec(-1, 'iff')), $.identifier, '!'),
                identifier: _ => /[a-z]+/ }}
        }});"
        );
        let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
        std::fs::create_dir_all(&temporary_root).unwrap();
        let file = tempfile::Builder::new()
            .suffix(".js")
            .tempfile_in(temporary_root)
            .unwrap();
        std::fs::write(file.path(), grammar).unwrap();
        let json = load_grammar_file(file.path(), None).unwrap();
        for mut parser in parsers_for_grammar(&json) {
            for (source, branch) in [("iffy!", expected), ("iffyname!", "raw")] {
                let tree = parser.parse(source).unwrap();
                let root = tree.root_node();
                assert!(
                    !root.has_error(),
                    "{raw_precedence}/{keyword_precedence} {source}: {}",
                    root.to_sexp()
                );
                assert_eq!(root.named_child(0).unwrap().kind(), branch);
                assert_eq!(
                    root.named_child(0).unwrap().child(0).unwrap().byte_range(),
                    0..if branch == "raw" { 2 } else { 4 }
                );
            }
        }
    }
}

#[test]
fn test_nonkeyword_fallback_preserves_accepted_word_token() {
    let grammar = r"
        module.exports = grammar({
            name: 'nonkeyword_accepted_word', word: $ => $.identifier,
            rules: {
                source_file: $ => choice($.ident_stmt, $.raw_stmt, $.kw_stmt, $.after_bang),
                ident_stmt: $ => seq($.identifier, '?'),
                raw_stmt: $ => seq(token.nonkeyword('if'), $.identifier, '?'),
                kw_stmt: $ => seq(token(prec(1, 'iffy')), $.exclaim),
                after_bang: _ => seq('!', choice(token(prec(1, 'iffy')), token.nonkeyword('if')), ';'),
                identifier: _ => /[a-z]+/,
                exclaim: _ => /[a-z]+!/,
            },
        });
    ";
    let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&temporary_root).unwrap();
    let file = tempfile::Builder::new()
        .suffix(".js")
        .tempfile_in(temporary_root)
        .unwrap();
    for immediate in [false, true] {
        for precedence in [-1, 0, 2] {
            let raw = if immediate {
                format!("token.nonkeyword(token.immediate(prec({precedence}, 'if')))")
            } else {
                format!("token.nonkeyword(prec({precedence}, 'if'))")
            };
            let grammar = grammar.replace("token.nonkeyword('if')", &raw);
            std::fs::write(file.path(), grammar).unwrap();
            let json = load_grammar_file(file.path(), None).unwrap();
            for mut parser in parsers_for_grammar(&json) {
                for (source, kind) in [
                    (
                        "iffyz?",
                        if precedence > 1 {
                            "raw_stmt"
                        } else {
                            "ident_stmt"
                        },
                    ),
                    (
                        "ifx?",
                        if precedence > 1 {
                            "raw_stmt"
                        } else {
                            "ident_stmt"
                        },
                    ),
                    (
                        " ifx?",
                        if precedence > 1 && !immediate {
                            "raw_stmt"
                        } else {
                            "ident_stmt"
                        },
                    ),
                    ("iz?", "ident_stmt"),
                    ("!if;", "after_bang"),
                ] {
                    let tree = parser.parse(source).unwrap();
                    let root = tree.root_node();
                    assert!(!root.has_error(), "{source}: {}", root.to_sexp());
                    assert_eq!(root.end_byte(), source.len());
                    assert_eq!(root.named_child(0).unwrap().kind(), kind, "{source}");
                }
            }
        }
    }
}

#[test]
fn test_immediate_word_preserves_identifiers_during_keyword_recovery() {
    let grammar = serde_json::json!({
        "name": "immediate_word_keyword_recovery",
        "word": "identifier",
        "extras": [],
        "rules": {
            "source_file": {"type": "SEQ", "members": [
                {"type": "STRING", "value": ";"},
                {"type": "STRING", "value": "is"}
            ]},
            "identifier": {"type": "IMMEDIATE_TOKEN", "content": {
                "type": "PATTERN", "value": "[a-z]+"
            }}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        let tree = parser.parse(";is").unwrap();
        assert!(!tree.root_node().has_error());
        for source in ["is", "name", ";a", "x"] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert!(root.has_error(), "{source}: {}", root.to_sexp());
            assert_eq!(root.named_child_count(), 1, "{source}: {}", root.to_sexp());
            let identifier = root.named_child(0).unwrap();
            assert_eq!(
                identifier.kind(),
                "identifier",
                "{source}: {}",
                root.to_sexp()
            );
            let start = usize::from(source.starts_with(';'));
            assert_eq!(identifier.byte_range(), start..source.len());
        }
    }
}

#[test]
fn test_ordinary_keywords_after_named_extras_with_immediate_word() {
    for immediate in [false, true] {
        for (extra, named) in [("#", false), ("#", true), ("#!", true)] {
            let comment = if extra == "#" {
                serde_json::json!({"type": "TOKEN", "content": {"type": "STRING", "value": "#"}})
            } else {
                serde_json::json!({"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "comment_text"}
                ]})
            };
            let grammar = serde_json::json!({
                "name": "immediate_word_named_extra",
                "word": "identifier",
                "extras": [if named { serde_json::json!({"type": "SYMBOL", "name": "comment"}) } else { serde_json::json!({"type": "STRING", "value": "#"}) }],
                "rules": {
                    "source_file": {"type": "CHOICE", "members": [
                        {"type": "SYMBOL", "name": "keyword_use"},
                        {"type": "SYMBOL", "name": "identifier_use"}
                    ]},
                    "keyword_use": {"type": "SEQ", "members": [
                        {"type": "STRING", "value": "do"}, {"type": "STRING", "value": "?"}
                    ]},
                    "identifier_use": {"type": "SEQ", "members": [
                        {"type": "SYMBOL", "name": "identifier"}, {"type": "STRING", "value": "?"}
                    ]},
                    "identifier": {"type": if immediate { "IMMEDIATE_TOKEN" } else { "TOKEN" },
                        "content": {"type": "PATTERN", "value": "[a-z]+"}},
                    "comment": comment,
                    "comment_text": {"type": "TOKEN", "content": {"type": "STRING", "value": "#!"}}
                }
            });
            for mut parser in parsers_for_grammar(&grammar.to_string()) {
                for (source, has_error, kind) in [
                    ("do?".to_string(), false, "keyword_use"),
                    (format!("{extra}do?"), false, "keyword_use"),
                    (format!("{extra}name?"), immediate, "identifier_use"),
                    (format!("{extra}dox?"), immediate, "identifier_use"),
                ] {
                    let tree = parser.parse(&source).unwrap();
                    let root = tree.root_node();
                    assert_eq!(
                        root.has_error(),
                        has_error,
                        "{source:?}, immediate={immediate}: {}",
                        root.to_sexp()
                    );
                    assert_eq!(root.end_byte(), source.len());
                    if !has_error {
                        assert_eq!(
                            root.named_children(&mut root.walk()).last().unwrap().kind(),
                            kind
                        );
                    }
                    if extra == "#!" && source.starts_with(extra) {
                        let comment = root.named_child(0).unwrap();
                        assert_eq!(comment.kind(), "comment");
                        let text = comment.named_child(0).unwrap();
                        assert_eq!(text.kind(), "comment_text");
                        assert_eq!(text.utf8_text(source.as_bytes()).unwrap(), extra);
                    }
                }
            }
        }
    }
}

#[test]
fn test_retained_keyword_after_named_extra_with_immediate_word_stays_unguarded() {
    let grammar = serde_json::json!({
        "name": "retained_keyword_after_named_extra",
        "word": "identifier",
        "extras": [{"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "source_file": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "keyword_use"},
                {"type": "SYMBOL", "name": "exclaim"}
            ]},
            "keyword_use": {"type": "SEQ", "members": [
                {"type": "TOKEN", "content": {"type": "PREC", "value": 1,
                    "content": {"type": "STRING", "value": "iffy"}}},
                {"type": "SYMBOL", "name": "exclaim"},
                {"type": "STRING", "value": "?"}
            ]},
            "identifier": {"type": "IMMEDIATE_TOKEN", "content": {
                "type": "PATTERN", "value": "[a-z]+"
            }},
            "exclaim": {"type": "PATTERN", "value": "[a-z]+!"},
            "comment": {"type": "STRING", "value": "#"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for (source, expected) in [
            ("iffyname!?", "(source_file (keyword_use (exclaim)))"),
            (
                "#iffyname!?",
                "(source_file (comment) (keyword_use (exclaim)))",
            ),
        ] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().to_sexp(), expected, "{source}");
        }
    }
}

#[test]
fn test_nonkeyword_fallback_after_immediate_word_is_filtered() {
    let grammar = r"
        module.exports = grammar({
            name: 'nonkeyword_immediate_word', word: $ => $.identifier,
            extras: $ => [$.comment],
            rules: {
                source_file: $ => choice($.ident_stmt, $.raw_stmt, $.kw_stmt, $.other_keyword_stmt,
                    seq('A', choice($.raw_stmt, $.kw_stmt))),
                ident_stmt: $ => seq($.identifier, '?'),
                other_keyword_stmt: _ => seq('do', '?'),
                raw_stmt: $ => seq(token.nonkeyword(prec(PRECEDENCE, 'if')), $.identifier, '?'),
                kw_stmt: $ => seq(token(prec(1, 'iffy')), $.exclaim),
                identifier: _ => WORD,
                exclaim: _ => /[a-z]+!/,
                comment: _ => '#',
            },
        });
    ";
    let directory = tempfile::Builder::new()
        .prefix("immediate-word-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let path = directory.path().join("grammar.js");
    for immediate in [false, true] {
        for precedence in [-1, 0, 2] {
            let grammar = grammar
                .replace("PRECEDENCE", &precedence.to_string())
                .replace(
                    "WORD",
                    if immediate {
                        "token.immediate(/[a-z]+/)"
                    } else {
                        "/[a-z]+/"
                    },
                );
            std::fs::write(&path, grammar).unwrap();
            let json = load_grammar_file(&path, None).unwrap();
            for mut parser in parsers_for_grammar(&json) {
                for source in ["iffyname?", "#iffyname?", "A#iffyname?"] {
                    let tree = parser.parse(source).unwrap();
                    let root = tree.root_node();
                    assert!(!root.has_error(), "{source}: {}", root.to_sexp());
                    assert_eq!(root.byte_range(), 0..source.len());
                    let raw = precedence > 1
                        || source.starts_with('A')
                        || (immediate && source.starts_with('#'));
                    let mut cursor = root.walk();
                    let statement = root.named_children(&mut cursor).last().unwrap();
                    assert_eq!(
                        statement.kind(),
                        if raw { "raw_stmt" } else { "ident_stmt" },
                        "{source}"
                    );
                    assert_eq!(
                        statement
                            .named_child(0)
                            .unwrap()
                            .utf8_text(source.as_bytes())
                            .unwrap(),
                        if raw { "fyname" } else { "iffyname" }
                    );
                }
                for source in std::iter::once("do?").chain((!immediate).then_some("#do?")) {
                    let tree = parser.parse(source).unwrap();
                    assert!(
                        !tree.root_node().has_error(),
                        "{source}: {}",
                        tree.root_node().to_sexp()
                    );
                    let mut cursor = tree.walk();
                    assert_eq!(
                        tree.root_node()
                            .named_children(&mut cursor)
                            .last()
                            .unwrap()
                            .kind(),
                        "other_keyword_stmt"
                    );
                }
                for source in ["#name?", "#dox?"] {
                    let tree = parser.parse(source).unwrap();
                    assert_eq!(tree.root_node().has_error(), immediate);
                }
            }
        }
    }
}

#[test]
fn test_nonkeyword_word_guard_preserves_lower_precedence_content() {
    let grammar = r#"{
        "name": "nonkeyword_guard_content",
        "word": "identifier",
        "rules": {
            "source_file": {"type": "CHOICE", "members": [
                {"type": "SEQ", "members": [{"type": "STRING", "value": "if"}, {"type": "SYMBOL", "name": "identifier"}]},
                {"type": "SEQ", "members": [{"type": "NONKEYWORD_TOKEN", "content": {"type": "STRING", "value": "do"}}, {"type": "SYMBOL", "name": "identifier"}]},
                {"type": "REPEAT1", "content": {"type": "SYMBOL", "name": "content"}}
            ]},
            "identifier": {"type": "PATTERN", "value": "[a-z/]+"},
            "content": {"type": "TOKEN", "content": {"type": "PREC", "value": -1, "content": {"type": "PATTERN", "value": "[a-z/']+"}}}
        }
    }"#;
    for mut parser in parsers_for_grammar(grammar) {
        for source in ["/'/", "/'/''/"] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert_eq!(root.to_sexp(), "(source_file (content))");
            assert_eq!(root.named_child(0).unwrap().byte_range(), 0..source.len());
        }
    }
}

#[test]
fn test_nonkeyword_preserves_wrapped_lexical_precedence() {
    let mut languages = HashMap::new();
    for (ordinary, nonkeyword, expected) in [
        (
            "token.immediate(token(prec(2, 'if')))",
            "token.immediate(token.nonkeyword(prec(2, 'if')))",
            "identifier",
        ),
        (
            "token(prec(2, token.immediate('if')))",
            "token.nonkeyword(prec(2, token.immediate('if')))",
            "keyword",
        ),
        (
            "token.immediate(prec(2, 'if'))",
            "token.nonkeyword(token.immediate(prec(2, 'if')))",
            "keyword",
        ),
    ] {
        for expression in [ordinary, nonkeyword] {
            let grammar = format!(
                "module.exports = grammar({{ name: 'wrapped_lexical_precedence', rules: {{ source_file: $ => seq('p', choice(alias({expression}, $.keyword), $.identifier)), identifier: _ => token(prec(1, /[a-z]+/)) }} }});"
            );
            let temporary_root =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
            std::fs::create_dir_all(&temporary_root).unwrap();
            let file = tempfile::Builder::new()
                .suffix(".js")
                .tempfile_in(temporary_root)
                .unwrap();
            std::fs::write(file.path(), grammar).unwrap();
            let json = load_grammar_file(file.path(), None).unwrap();
            for mut parser in parsers_for_variant(&mut languages, &json) {
                let tree = parser.parse("pif").unwrap();
                let root = tree.root_node();
                assert!(!root.has_error(), "{expression}: {}", root.to_sexp());
                assert_eq!(root.end_byte(), 3);
                assert_eq!(
                    root.named_child(0).unwrap().kind(),
                    expected,
                    "{expression}"
                );
            }
        }
    }
}

#[test]
fn test_nonkeyword_fallback_preserves_other_substituted_keywords() {
    let grammar = r"
        module.exports = grammar({
            name: 'mixed_keyword_fallback', word: $ => $.identifier,
            rules: {
                document: $ => choice($.list1, $.list2),
                list1: $ => seq('1', repeat1(choice(alias(token.nonkeyword('do'), $.raw), $.identifier))),
                list2: $ => seq('2', repeat1(choice('fy', alias(token.nonkeyword(prec(PRECEDENCE, 'fy')), $.raw), seq(alias(token.nonkeyword(prec(PRECEDENCE, 'fy')), $.raw), 'x'), 'do'))),
                identifier: _ => /[a-z]+/,
            },
        });
    ";
    let directory = tempfile::Builder::new()
        .prefix("mixed-keyword-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let path = directory.path().join("grammar.js");
    for precedence in [-1, 0, 1, 2] {
        std::fs::write(
            &path,
            grammar.replace("PRECEDENCE", &precedence.to_string()),
        )
        .unwrap();
        let json = load_grammar_file(&path, None).unwrap();
        for mut parser in parsers_for_grammar(&json) {
            for source in ["2do", "2fydo", "2fyfy", "2 do", "2fy do", "2fyx"] {
                let tree = parser.parse(source).unwrap();
                let root = tree.root_node();
                assert!(
                    !root.has_error(),
                    "{precedence} {source}: {}",
                    root.to_sexp()
                );
                assert_eq!(root.byte_range(), 0..source.len());
                assert_eq!(root.named_child(0).unwrap().kind(), "list2");
            }
            for source in ["2dox", "2fyxy"] {
                assert!(parser.parse(source).unwrap().root_node().has_error());
            }
        }
    }
}

#[test]
fn test_nonkeyword_reserved_named_declaration() {
    let grammar = r"
        module.exports = grammar({
            name: 'reserved_nonkeyword_name', word: $ => $.identifier,
            reserved: { kw: $ => [$.raw_if] },
            rules: {
                source_file: $ => seq('S', reserved('kw', alias($.raw_if, $.prefix)), $.identifier),
                raw_if: _ => token.nonkeyword('if'),
                identifier: _ => /[a-z]+/,
            },
        });
    ";
    let directory = tempfile::Builder::new()
        .prefix("reserved-nonkeyword-")
        .tempdir_in(super::helpers::fixtures::scratch_dir())
        .unwrap();
    let path = directory.path().join("grammar.js");
    std::fs::write(&path, grammar).unwrap();
    let json = load_grammar_file(&path, None).unwrap();
    for mut parser in parsers_for_grammar(&json) {
        let tree = parser.parse("Sifname").unwrap();
        let root = tree.root_node();
        assert_eq!(root.to_sexp(), "(source_file (prefix) (identifier))");
        assert!(!root.has_error());
        assert_eq!(root.byte_range(), 0..7);
        assert_eq!(root.named_child(0).unwrap().byte_range(), 1..3);
        assert_eq!(root.named_child(1).unwrap().byte_range(), 3..7);
    }
    std::fs::write(
        &path,
        grammar.replace("kw: $ => [$.raw_if]", "kw: _ => ['if']"),
    )
    .unwrap();
    let json = load_grammar_file(&path, None).unwrap();
    assert!(generate_parser(&json).is_err());
}

#[test]
fn test_nonkeyword_tokens_preserve_context_and_composition() {
    let grammar = r"
        module.exports = grammar({
            name: 'nonkeyword_tokens',
            word: $ => $.identifier,
            extras: _ => [/\s/, token(token.nonkeyword('!'))],
            reserved: { global: _ => [], kw: _ => [token.nonkeyword('if'), token.nonkeyword(token.immediate(prec(2, 'if'))), token(token.nonkeyword('if')), token(token.nonkeyword(token.immediate('if'))), token(prec(2, token.nonkeyword('if')))] },
            rules: {
                document: $ => choice($.ordinary, $.raw, $.immediate, $.outer_immediate, $.precedence, $.wrapped, $.wrapped_immediate, $.reserved_raw, $.reserved_immediate, $.reserved_wrapped, $.reserved_wrapped_immediate, $.reserved_wrapped_precedence, $.extra, $.identifier),
                ordinary: $ => seq('N', 'if', $.identifier),
                raw: $ => seq('R', alias(token.nonkeyword('if'), $.prefix), $.identifier),
                immediate: $ => seq('I', alias(token.nonkeyword(token.immediate(prec(2, 'if'))), $.prefix), $.identifier),
                outer_immediate: $ => seq('O', alias(token.immediate(token.nonkeyword(prec(2, 'if'))), $.prefix), $.identifier),
                precedence: $ => seq('P', choice(seq(alias(token.nonkeyword(prec(2, 'if')), $.prefix), $.identifier), $.identifier)),
                wrapped: $ => seq('W', alias(token(prec(2, token.nonkeyword('if'))), $.prefix), $.identifier),
                wrapped_immediate: $ => seq('M', alias(token(prec(2, token.nonkeyword(token.immediate('if')))), $.prefix), $.identifier),
                reserved_raw: $ => seq('S', reserved('kw', alias(token.nonkeyword('if'), $.prefix)), $.identifier),
                reserved_immediate: $ => seq('T', reserved('kw', alias(token.nonkeyword(token.immediate(prec(2, 'if'))), $.prefix)), $.identifier),
                reserved_wrapped: $ => seq('U', reserved('kw', alias(token(token.nonkeyword('if')), $.prefix)), $.identifier),
                reserved_wrapped_immediate: $ => seq('V', reserved('kw', alias(token(token.nonkeyword(token.immediate('if'))), $.prefix)), $.identifier),
                reserved_wrapped_precedence: $ => seq('Z', reserved('kw', alias(token(prec(2, token.nonkeyword('if'))), $.prefix)), $.identifier),
                extra: _ => seq('E', token(token.nonkeyword('!')), 'x'),
                identifier: _ => /[a-z]+/,
            },
        });
    ";
    let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&temporary_root).unwrap();
    let file = tempfile::Builder::new()
        .suffix(".js")
        .tempfile_in(temporary_root)
        .unwrap();
    std::fs::write(file.path(), grammar).unwrap();
    let json = load_grammar_file(file.path(), None).unwrap();
    for mut parser in parsers_for_grammar(&json) {
        for (source, kind) in [
            ("N if x", "ordinary"),
            ("R ifx", "raw"),
            ("Iifx", "immediate"),
            ("Oifx", "outer_immediate"),
            ("Pifx", "precedence"),
            ("Wifx", "wrapped"),
            ("Mifx", "wrapped_immediate"),
            ("M ifx", "wrapped_immediate"),
            ("Sifx", "reserved_raw"),
            ("Tifx", "reserved_immediate"),
            ("Uifx", "reserved_wrapped"),
            ("U ifx", "reserved_wrapped"),
            ("Vifx", "reserved_wrapped_immediate"),
            ("Z ifx", "reserved_wrapped_precedence"),
        ] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error(), "{source}: {}", root.to_sexp());
            assert_eq!(root.end_byte(), source.len());
            let statement = root.named_child(0).unwrap();
            assert_eq!(statement.kind(), kind);
            if kind != "ordinary" {
                let prefix = statement.named_child(0).unwrap();
                assert_eq!(prefix.kind(), "prefix");
                assert_eq!(prefix.utf8_text(source.as_bytes()).unwrap(), "if");
                assert_eq!(
                    statement
                        .named_child(1)
                        .unwrap()
                        .utf8_text(source.as_bytes())
                        .unwrap(),
                    "x"
                );
            }
        }
        for source in ["E!x", "!E!x!"] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(tree.root_node().to_sexp(), "(document (extra))");
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
        for source in ["N ifx", "I ifx", "O ifx", "T ifx", "V ifx", "I!ifx"] {
            let tree = parser.parse(source).unwrap();
            assert!(
                tree.root_node().has_error(),
                "{source}: {}",
                tree.root_node().to_sexp()
            );
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

#[test]
fn test_keyword_precedence_with_word() {
    for (word_pattern, word_precedence, permits_call) in [
        ("[a-z0-9,]+", -1, true),
        ("[a-z0-9,]+", 0, true),
        ("[a-z0-9,]+", 1, true),
        ("[a-z0-9(,]+", 0, false),
    ] {
        let (parser_name, parser_code) = generate_parser(
        &r#"{
            "name": "keyword_precedence_with_word",
            "word": "word",
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "word"},
                    {"type": "SEQ", "members": [
                        {"type": "SYMBOL", "name": "rgb"},
                        {"type": "STRING", "value": "("},
                        {"type": "STRING", "value": "1"},
                        {"type": "STRING", "value": ")"}
                    ]},
                    {"type": "SEQ", "members": [
                        {"type": "SYMBOL", "name": "word"},
                        {"type": "CHOICE", "members": [
                            {"type": "SYMBOL", "name": "rgb"},
                            {"type": "STRING", "value": "rgb-"}
                        ]}
                    ]}
                ]},
                "rgb": {"type": "TOKEN", "content": {"type": "PREC", "value": 2, "content": {"type": "STRING", "value": "rgb"}}},
                "word": {"type": "TOKEN", "content": {
                    "type": "PREC", "value": WORD_PRECEDENCE, "content": {
                        "type": "PATTERN", "value": "WORD_PATTERN"
                    }
                }}
            }
        }"#.replace("WORD_PRECEDENCE", &word_precedence.to_string())
        .replace("WORD_PATTERN", word_pattern)
        .replace("keyword_precedence_with_word", &format!("keyword_precedence_with_word_{}_{}", word_precedence + 1, permits_call)),
    )
    .unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&parser_name, &parser_code, None))
            .unwrap();

        let rgb = parser.parse("rgb(1)").unwrap();
        assert_eq!(
            !rgb.root_node().has_error(),
            permits_call,
            "word={word_pattern}, precedence={word_precedence}: {}",
            rgb.root_node().to_sexp()
        );
        if permits_call {
            assert_eq!(rgb.root_node().to_sexp(), "(program (rgb))");
        }
        let word = parser.parse("otherxyz").unwrap();
        assert_eq!(word.root_node().to_sexp(), "(program (word))");
    }
}

#[test]
fn test_keyword_boundary_for_immediate_with_word() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "keyword_boundary_for_immediate_with_word",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "SYMBOL", "name": "statement"}
                ]},
                "statement": {"type": "SEQ", "members": [
                    {"type": "IMMEDIATE_TOKEN", "content": {"type": "PREC", "value": 2, "content": {"type": "STRING", "value": "match"}}},
                    {"type": "SYMBOL", "name": "identifier"}
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"}
            }
        }"#,
    ).unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    for source in ["matchbox", " matchbox"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(program (identifier))");
        assert_eq!(
            tree.root_node().named_child(0).unwrap().end_byte(),
            source.len()
        );
    }
    let tree = parser.parse("match box").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(program (statement (identifier)))"
    );
    assert!(!tree.root_node().has_error());
}

#[test]
fn test_keyword_boundary_with_retained_immediate_prefix() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "keyword_boundary_with_retained_immediate_prefix",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "."},
                    {"type": "CHOICE", "members": [
                        {"type": "SEQ", "members": [
                            {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "othermatch"}},
                            {"type": "SYMBOL", "name": "identifier"}
                        ]},
                        {"type": "SEQ", "members": [
                            {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "other"}},
                            {"type": "STRING", "value": "("},
                            {"type": "SYMBOL", "name": "identifier"},
                            {"type": "STRING", "value": ")"}
                        ]}
                    ]}
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z][a-z(]*"}
            }
        }"#,
    ).unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    for source in ["value.othermatch box", "value.other(box)"] {
        let tree = parser.parse(source).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{source}: {}",
            tree.root_node().to_sexp()
        );
    }
    let tree = parser.parse("value.othermatchbox").unwrap();
    assert!(
        tree.root_node().has_error(),
        "{}",
        tree.root_node().to_sexp()
    );
}

#[test]
fn test_keyword_boundary_preserves_competing_precedence() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "keyword_boundary_preserves_competing_precedence",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "SYMBOL", "name": "raw_statement"},
                    {"type": "SYMBOL", "name": "keyword_statement"}
                ]},
                "raw_statement": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "raw"},
                    {"type": "SYMBOL", "name": "identifier"}
                ]},
                "keyword_statement": {"type": "SEQ", "members": [
                    {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "othermatch"}},
                    {"type": "SYMBOL", "name": "identifier"}
                ]},
                "raw": {"type": "TOKEN", "content": {"type": "PREC", "value": 3, "content": {"type": "PATTERN", "value": "other[0-9]?"}}},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"}
            }
        }"#,
    ).unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    for source in ["othermatchbox", "other1matchbox", "other box"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(
            tree.root_node().to_sexp(),
            "(program (raw_statement (raw) (identifier)))"
        );
        assert!(!tree.root_node().has_error());
        let raw = tree
            .root_node()
            .named_child(0)
            .unwrap()
            .named_child(0)
            .unwrap();
        assert_eq!(raw.start_byte(), 0);
        assert_eq!(
            raw.end_byte(),
            if source.starts_with("other1") { 6 } else { 5 }
        );
    }
}

#[test]
fn test_keyword_boundary_for_reserved_immediate() {
    let (parser_name, parser_code) = generate_parser(
        r#"{
            "name": "keyword_boundary_for_reserved_immediate",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "reserved": {"global": [
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "match"}}
            ]},
            "rules": {
                "program": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "."},
                    {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "match"}},
                    {"type": "SYMBOL", "name": "identifier"}
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z]+"}
            }
        }"#,
    )
    .unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    let valid = parser.parse("value.match box").unwrap();
    assert_eq!(
        valid.root_node().to_sexp(),
        "(program (identifier) (identifier))"
    );
    for source in ["value.matchbox", "match.match box"] {
        let tree = parser.parse(source).unwrap();
        assert!(
            tree.root_node().has_error(),
            "{source}: {}",
            tree.root_node().to_sexp()
        );
    }
}

#[test]
fn test_keyword_reserved_immediate() {
    for immediate_precedence in [0, 2] {
        let (parser_name, parser_code) = generate_parser(
        &r#"{
            "name": "keyword_reserved_immediate",
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "reserved": {"global": [
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "match"}}
            ]},
            "rules": {
                "program": {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "definition"},
                    {"type": "SYMBOL", "name": "match_expression"},
                    {"type": "SYMBOL", "name": "dot_match"},
                    {"type": "SYMBOL", "name": "dot_keyword"}
                ]},
                "definition": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "def"},
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "="},
                    {"type": "SYMBOL", "name": "identifier"}
                ]},
                "match_expression": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "operand"},
                    {"type": "STRING", "value": "match"},
                    {"type": "STRING", "value": "{}"}
                ]},
                "operand": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": "("},
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": ")"}
                ]},
                "dot_match": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "."},
                    {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "match"}},
                    {"type": "CHOICE", "members": [
                        {"type": "STRING", "value": "{}"},
                        {"type": "SYMBOL", "name": "identifier"}
                    ]}
                ]},
                "dot_keyword": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "identifier"},
                    {"type": "STRING", "value": "."},
                    {"type": "CHOICE", "members": [
                        {"type": "SEQ", "members": [
                            {"type": "IMMEDIATE_TOKEN", "content": {"type": "PREC", "value": IMMEDIATE_PRECEDENCE, "content": {"type": "STRING", "value": "keyword"}}},
                            {"type": "SYMBOL", "name": "identifier"}
                        ]},
                        {"type": "SEQ", "members": [
                            {"type": "IMMEDIATE_TOKEN", "content": {"type": "PREC", "value": 1, "content": {"type": "STRING", "value": "other"}}},
                            {"type": "STRING", "value": "("},
                            {"type": "SYMBOL", "name": "identifier"},
                            {"type": "STRING", "value": ")"}
                        ]}
                    ]}
                ]},
                "identifier": {"type": "PATTERN", "value": "[a-z][a-z(]*"}
            }
        }"#.replace("IMMEDIATE_PRECEDENCE", &immediate_precedence.to_string())
        .replace("keyword_reserved_immediate", &format!("keyword_reserved_immediate_{immediate_precedence}")),
    )
    .unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&parser_name, &parser_code, None))
            .unwrap();

        for (source, has_error) in [
            ("(value) match {}", false),
            ("value.match {}", false),
            ("value.match box", false),
            ("value.matchbox", true),
            ("value.keyword box", false),
            ("value.other(box)", false),
            ("value.keywordbox", true),
            ("value. keyword box", true),
            ("def value = matcher", false),
            ("def match = value", true),
            ("def value = match", true),
        ] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(
                tree.root_node().has_error(),
                has_error,
                "{source}: {}",
                tree.root_node().to_sexp()
            );
        }
        for source in ["value. match {}", "value.\nmatch {}"] {
            let tree = parser.parse(source).unwrap();
            assert!(tree.root_node().has_error(), "{source}");
        }
    }
}

#[test]
fn test_grammars_that_can_hang_on_eof() {
    let (parser_name, parser_code) = generate_parser(
        r#"
        {
            "name": "test_single_null_char_regex",
            "rules": {
                "source_file": {
                    "type": "SEQ",
                    "members": [
                        { "type": "STRING", "value": "\"" },
                        { "type": "PATTERN", "value": "[\\x00]*" },
                        { "type": "STRING", "value": "\"" }
                    ]
                }
            },
            "extras": [ { "type": "PATTERN", "value": "\\s" } ]
        }
        "#,
    )
    .unwrap();

    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    parser.parse("\"").unwrap();

    let (parser_name, parser_code) = generate_parser(
        r#"
        {
            "name": "test_null_char_with_next_char_regex",
            "rules": {
                "source_file": {
                    "type": "SEQ",
                    "members": [
                        { "type": "STRING", "value": "\"" },
                        { "type": "PATTERN", "value": "[\\x00-\\x01]*" },
                        { "type": "STRING", "value": "\"" }
                    ]
                }
            },
            "extras": [ { "type": "PATTERN", "value": "\\s" } ]
        }
        "#,
    )
    .unwrap();

    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    parser.parse("\"").unwrap();

    let (parser_name, parser_code) = generate_parser(
        r#"
        {
            "name": "test_null_char_with_range_regex",
            "rules": {
                "source_file": {
                    "type": "SEQ",
                    "members": [
                        { "type": "STRING", "value": "\"" },
                        { "type": "PATTERN", "value": "[\\x00-\\x7F]*" },
                        { "type": "STRING", "value": "\"" }
                    ]
                }
            },
            "extras": [ { "type": "PATTERN", "value": "\\s" } ]
        }
        "#,
    )
    .unwrap();

    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    parser.parse("\"").unwrap();

    // Two lex states that advance to each other on NUL, each with enough single-character
    // transitions for an advance map.
    let (parser_name, parser_code) = generate_parser(
        r#"
        {
            "name": "test_null_char_cycle_regex",
            "rules": {
                "source_file": {
                    "type": "SEQ",
                    "members": [
                        { "type": "STRING", "value": "\"" },
                        { "type": "PATTERN", "value": "(\\x00(\\x00|[bdfhjlnp])|[bdfhjlnp]x)*" },
                        { "type": "STRING", "value": "\"" }
                    ]
                }
            },
            "extras": [ { "type": "PATTERN", "value": "\\s" } ]
        }
        "#,
    )
    .unwrap();

    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    parser.parse("\"").unwrap();
}

#[test]
fn test_parsing_null_characters_in_character_classes_containing_them() {
    let (parser_name, parser_code) = generate_parser(
        r##"
        {
            "name": "test_null_chars_in_classes",
            "rules": {
                "source_file": {
                    "type": "SEQ",
                    "members": [
                        { "type": "REPEAT", "content": { "type": "SYMBOL", "name": "string" } },
                        {
                            "type": "CHOICE",
                            "members": [
                                { "type": "SYMBOL", "name": "comment" },
                                { "type": "BLANK" }
                            ]
                        }
                    ]
                },
                "string": {
                    "type": "SEQ",
                    "members": [
                        { "type": "STRING", "value": "\"" },
                        {
                            "type": "REPEAT",
                            "content": {
                                "type": "CHOICE",
                                "members": [
                                    { "type": "SYMBOL", "name": "fragment" },
                                    { "type": "SYMBOL", "name": "escape" }
                                ]
                            }
                        },
                        { "type": "STRING", "value": "\"" }
                    ]
                },
                "fragment": { "type": "PATTERN", "value": "[^\"\\\\\\n]+" },
                "escape": { "type": "PATTERN", "value": "\\\\[\\x00acegikmo]" },
                "comment": { "type": "PATTERN", "value": "#[\\s\\S]*" }
            },
            "extras": []
        }
        "##,
    )
    .unwrap();

    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();

    let tree = parser.parse("\"a\0b\\\0\"#c\0d").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (string (fragment) (escape)) (comment))"
    );

    // The lookahead is also 0 at the end of the input, which none of the classes may match.
    for source in ["\"a", "\"\\"] {
        let tree = parser.parse(source).unwrap();
        let sexp = tree.root_node().to_sexp();
        assert!(
            tree.root_node().has_error(),
            "source: {source:?}, tree: {sexp}"
        );
        assert!(!sexp.contains("escape"), "source: {source:?}, tree: {sexp}");
    }
}

#[test]
fn test_parsing_end_of_input_as_null_terminator() {
    // As in the Go grammar: the newline token keeps the lex state after an identifier from
    // merging with the start state, which accepts the end of the input, and the operators give it
    // enough single-character transitions for an advance map.
    let grammar = r#"
        {
            "name": "NAME",
            "rules": {
                "source_file": {
                    "type": "REPEAT",
                    "content": { "type": "SYMBOL", "name": "statement" }
                },
                "statement": {
                    "type": "SEQ",
                    "members": [
                        { "type": "SYMBOL", "name": "identifier" },
                        {
                            "type": "REPEAT",
                            "content": {
                                "type": "SEQ",
                                "members": [
                                    {
                                        "type": "CHOICE",
                                        "members": [
                                            { "type": "STRING", "value": "+" },
                                            { "type": "STRING", "value": "-" },
                                            { "type": "STRING", "value": "*" },
                                            { "type": "STRING", "value": "/" },
                                            { "type": "STRING", "value": "%" },
                                            { "type": "STRING", "value": "&" },
                                            { "type": "STRING", "value": "|" },
                                            { "type": "STRING", "value": "^" }
                                        ]
                                    },
                                    { "type": "SYMBOL", "name": "identifier" }
                                ]
                            }
                        },
                        {
                            "type": "CHOICE",
                            "members": [
                                { "type": "STRING", "value": "\n" },
                                { "type": "STRING", "value": ";" },
                                NULL_TERMINATOR
                            ]
                        }
                    ]
                },
                "identifier": { "type": "PATTERN", "value": "[a-z]+" }
            },
            "extras": [ { "type": "PATTERN", "value": "\\s" } ]
        }
        "#;
    let language = |name: &str, null_terminator: &str| {
        let grammar = grammar
            .replace("NAME", name)
            .replace("NULL_TERMINATOR", null_terminator);
        let (parser_name, parser_code) = generate_parser(&grammar).unwrap();
        get_test_language(&parser_name, &parser_code, None)
    };
    let mut parser = Parser::new();

    parser
        .set_language(&language(
            "test_null_terminator",
            r#"{ "type": "STRING", "value": "\u0000" }"#,
        ))
        .unwrap();
    for (source, expected) in [
        ("", "(source_file)"),
        (
            "a+b\n",
            "(source_file (statement (identifier) (identifier)))",
        ),
        ("a+b", "(source_file (statement (identifier) (identifier)))"),
        (
            "a;b*c",
            "(source_file (statement (identifier)) (statement (identifier) (identifier)))",
        ),
        (
            "a\0b",
            "(source_file (statement (identifier)) (statement (identifier)))",
        ),
    ] {
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert_eq!(root.to_sexp(), expected, "source: {source:?}");
        assert!(!root.has_error(), "source: {source:?}");
        assert_eq!(root.end_byte(), source.len(), "source: {source:?}");
    }

    // The `+` operator splits NUL out of this class into a transition of its own, which still
    // must not match the end of the input.
    parser
        .set_language(&language(
            "test_null_class_terminator",
            r#"{ "type": "PATTERN", "value": "[\\x00+]" }"#,
        ))
        .unwrap();
    let tree = parser.parse("a\0b\n").unwrap();
    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (statement (identifier)) (statement (identifier)))"
    );
    let tree = parser.parse("a+b").unwrap();
    assert!(
        tree.root_node().has_error(),
        "{}",
        tree.root_node().to_sexp()
    );
}

#[test]
fn test_parsing_with_scanner_logging() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("external_tokens"))
        .unwrap();

    let mut found = false;
    // SAFETY: the logger borrows `found` and is only invoked during the `parse`
    // call below, while `found` is in scope.
    unsafe {
        parser.set_logger_unchecked(Some(Box::new(|log_type, message| {
            if log_type == LogType::Lex && message == "Found a percent string" {
                found = true;
            }
        })));
    }

    let source_code = "x + %(sup (external) scanner?)";

    parser.parse(source_code).unwrap();
    assert!(found);
}

const UNIT_SCANNER: &str = r#"
#include "tree_sitter/parser.h"
#include <string.h>
void *tree_sitter_GRAMMAR_external_scanner_create(void) { return NULL; }
void tree_sitter_GRAMMAR_external_scanner_destroy(void *payload) {}
unsigned tree_sitter_GRAMMAR_external_scanner_serialize(void *payload, char *buffer) { return 0; }
void tree_sitter_GRAMMAR_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {}
static bool member(int32_t c) { return (c >= 'a' && c <= 'z') || c == ' ' || c == '\t' || c == '\n'; }
bool tree_sitter_GRAMMAR_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
    if (!member(lexer->lookahead)) return false;
    // The run's kind holds the parities of the display column and of the column after it, both tracked from here on.
    lexer->get_display_column(lexer, 8);
    lexer->get_column(lexer);
    bool read = false;
    while (member(lexer->lookahead)) {
        uint32_t count = 0, size = 0;
        const char *units = READ_UNITS ? lexer->peek_units(lexer, &count, &size) : NULL;
        // With READ_UNITS 2, a run is a token only when its first peek hands out all of a ten-unit run.
        if (READ_UNITS == 2 && !read && count < 10) return false;
        if (!count) {
            lexer->advance(lexer, false);
            continue;
        }
        read = true;
        uint32_t length = 0, line_feeds = 0, line = 0;
        for (; length < count; length++) {
            uint16_t unit = (uint8_t)units[length];
            if (size == 2) memcpy(&unit, units + 2 * length, 2);
            if (!member(unit)) break;
            if (unit == '\n') {
                line_feeds++;
                line = length + 1;
            }
        }
        lexer->advance_units(lexer, length, line_feeds, length - line);
    }
    lexer->mark_end(lexer);
    lexer->result_symbol = (lexer->get_display_column(lexer, 8) & 1) | (lexer->get_column(lexer) & 1) << 1;
    return true;
}
"#;

#[test]
fn test_external_scanner_units_match_characters() {
    let grammar = serde_json::json!({
        "name": "scanner_units",
        "extras": [],
        "externals": [
            {"type": "SYMBOL", "name": "run_a"},
            {"type": "SYMBOL", "name": "run_b"},
            {"type": "SYMBOL", "name": "run_c"},
            {"type": "SYMBOL", "name": "run_d"}
        ],
        "rules": {
            "program": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "run_a"},
                {"type": "SYMBOL", "name": "run_b"},
                {"type": "SYMBOL", "name": "run_c"},
                {"type": "SYMBOL", "name": "run_d"},
                {"type": "SYMBOL", "name": "other"}
            ]}},
            "other": {"type": "PATTERN", "value": "[^a-z \\t\\n]+"}
        }
    });
    let (_, parser_code) = generate_parser(&grammar.to_string()).unwrap();
    let check = |load: fn(&str, &str, Option<&std::path::Path>) -> tree_sitter::Language| {
        let parsers = ["2", "1", "0"].map(|read_units| {
            let name = format!("scanner_units_{read_units}");
            let fixture = tempfile::tempdir().unwrap();
            std::fs::write(
                fixture.path().join("scanner.c"),
                UNIT_SCANNER
                    .replace("READ_UNITS", read_units)
                    .replace("GRAMMAR", &name),
            )
            .unwrap();
            parser_for_language(&load(
                &name,
                &parser_code.replace("scanner_units", &name),
                Some(fixture.path()),
            ))
        });
        assert_scanner_units_match_characters(parsers);
    };
    check(get_test_language);
    #[cfg(feature = "wasm")]
    check(super::helpers::fixtures::get_test_language_wasm_with_scanner);
}

fn assert_scanner_units_match_characters([mut required, mut parsers @ ..]: [Parser; 3]) {
    // Contiguous ASCII in UTF-8 and in UTF-16 of the host's byte order is handed out in units, all but the last one.
    let ascii = "abc def\nghi";
    let native: Vec<u16> = ascii.encode_utf16().collect();
    for tree in [
        required.parse(ascii),
        if cfg!(target_endian = "little") {
            required.parse_utf16_le(&native)
        } else {
            required.parse_utf16_be(&native)
        },
    ] {
        let tree = tree.unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{}",
            tree.root_node().to_sexp()
        );
    }

    let nodes = |tree: &Tree| {
        let root = tree.root_node();
        let mut cursor = root.walk();
        std::iter::once(root)
            .chain(root.children(&mut cursor))
            .map(|node| (node.kind_id(), node.range()))
            .collect::<Vec<_>>()
    };

    let long = format!(
        "{}\n{}X\n\n{}",
        "ab ".repeat(40),
        "c".repeat(2050),
        "de\n".repeat(30)
    );
    for source in [
        "abc",
        "ab\ncd\n\nef",
        "ab cd+EF gh\nij\n",
        "a\tbc\t\td+e\tfgh\n\ti+\tjk",
        "ab\r\ncd λ ef\n😀gh\n",
        "\u{feff}ab\ncd",
        long.as_str(),
    ] {
        let utf16: Vec<u16> = source.encode_utf16().collect();
        let le: Vec<u16> = utf16.iter().map(|unit| unit.to_le()).collect();
        let be: Vec<u16> = utf16.iter().map(|unit| unit.to_be()).collect();
        for chunk in [usize::MAX, 1, 2, 3, 7, 64] {
            let trees = parsers.each_mut().map(|parser| {
                let utf8 = parser
                    .parse_with_options(
                        &mut |offset, _| {
                            &source.as_bytes()
                                [offset..source.len().min(offset.saturating_add(chunk))]
                        },
                        None,
                    )
                    .unwrap();
                let [le, be] = [(&le, true), (&be, false)].map(|(units, little_endian)| {
                    let mut read = |offset: usize, _| {
                        &units[offset..units.len().min(offset.saturating_add(chunk))]
                    };
                    if little_endian {
                        parser.parse_utf16_le_with_options(&mut read, None)
                    } else {
                        parser.parse_utf16_be_with_options(&mut read, None)
                    }
                    .unwrap()
                });
                [utf8, le, be].map(|tree| nodes(&tree))
            });
            let characters = trees[1].clone();
            assert_eq!(trees[0], characters, "{source:?} in chunks of {chunk}");
            assert!(characters[0].len() > 1 && characters[0][0].1.end_byte == source.len());
        }

        let gap = source.len() / 2;
        if source.is_char_boundary(gap) && gap > 0 {
            let point = |offset: usize| match source[..offset].rfind('\n') {
                Some(newline) => {
                    Point::new(source[..offset].matches('\n').count(), offset - newline - 1)
                }
                None => Point::new(0, offset),
            };
            let range = |start_byte: usize, end_byte: usize| Range {
                start_byte,
                end_byte,
                start_point: point(start_byte),
                end_point: point(end_byte),
            };
            let trees = parsers.each_mut().map(|parser| {
                parser
                    .set_included_ranges(&[range(0, gap - gap.min(1)), range(gap, source.len())])
                    .unwrap();
                let tree = parser.parse(source).unwrap();
                parser.set_included_ranges(&[]).unwrap();
                nodes(&tree)
            });
            assert_eq!(
                trees[0], trees[1],
                "{source:?} with a gap before byte {gap}"
            );
        }
    }
}

#[test]
fn test_external_scanner_display_columns() {
    for mut parser in display_column_parsers() {
        for source in [
            "abc\t#8!",
            "abc\t@4!",
            "abc\t$4!",
            "\t\t%4294967295!",
            "λ😀\t#8!",
            "\u{feff}x#1!",
            "abcdef\r\t#8!",
            "abcdef\u{c}  @2!",
            "before\n\t  #10!",
            "one\t#8!\t#16!",
            "\"a\tb\"\t#16!",
        ] {
            for encoding in ["utf8", "utf16le", "utf16be"] {
                let tree = match encoding {
                    "utf16le" => parser
                        .parse_utf16_le(source.encode_utf16().map(u16::to_le).collect::<Vec<_>>()),
                    "utf16be" => parser
                        .parse_utf16_be(source.encode_utf16().map(u16::to_be).collect::<Vec<_>>()),
                    _ => parser.parse(source),
                }
                .unwrap();
                assert!(
                    !tree.root_node().has_error(),
                    "{source:?} {encoding}: {}",
                    tree.root_node().to_sexp()
                );
                let byte_offset = |index: usize| {
                    if encoding == "utf8" {
                        index
                    } else {
                        source[..index].encode_utf16().count() * 2
                    }
                };
                assert_eq!(tree.root_node().end_byte(), byte_offset(source.len()));
                let actual: Vec<_> = tree
                    .root_node()
                    .named_children(&mut tree.walk())
                    .filter(|node| node.kind() == "alignment")
                    .map(|node| node.byte_range())
                    .collect();
                let expected: Vec<_> = source
                    .char_indices()
                    .filter(|(_, ch)| "#@$%".contains(*ch))
                    .map(|(index, _)| {
                        byte_offset(index)..byte_offset(index + source[index..].find('!').unwrap())
                    })
                    .collect();
                assert_eq!(actual, expected, "{source:?} {encoding}");
            }
        }
        assert!(parser.parse("abc\t#3!").unwrap().root_node().has_error());
    }
}

#[test]
fn test_external_scanner_display_columns_across_range_gaps() {
    for mut parser in display_column_parsers() {
        for source in ["excluded\t#8! gap\tx@9!", "excluded\t#8! gap\n\t#8!"] {
            let first_start = source.find('\t').unwrap();
            let first_end = source.find('!').unwrap() + 1;
            let last_start = source.rfind('\t').unwrap();
            let point = |offset: usize| match source[..offset].rfind('\n') {
                Some(newline) => Point::new(1, offset - newline - 1),
                None => Point::new(0, offset),
            };
            parser
                .set_included_ranges(&[
                    Range {
                        start_byte: first_start,
                        end_byte: first_end,
                        start_point: point(first_start),
                        end_point: point(first_end),
                    },
                    Range {
                        start_byte: last_start,
                        end_byte: source.len(),
                        start_point: point(last_start),
                        end_point: point(source.len()),
                    },
                ])
                .unwrap();
            let tree = parser.parse(source).unwrap();
            assert!(
                !tree.root_node().has_error(),
                "{source:?}: {}",
                tree.root_node().to_sexp()
            );
            assert_eq!(tree.root_node().named_child_count(), 4);
        }
    }
}

#[test]
fn test_display_column_query_preserves_later_scalar_columns() {
    for mut parser in display_column_parsers() {
        parser
            .set_included_ranges(&[
                Range {
                    start_byte: 1,
                    end_byte: 2,
                    start_point: Point::new(0, 1),
                    end_point: Point::new(0, 2),
                },
                Range {
                    start_byte: 3,
                    end_byte: 7,
                    start_point: Point::new(1, 0),
                    end_point: Point::new(1, 4),
                },
            ])
            .unwrap();
        for source in ["a&\n  2!", "a^\n  2!"] {
            let tree = parser.parse(source).unwrap();
            assert!(
                !tree.root_node().has_error(),
                "{source:?}: {}",
                tree.root_node().to_sexp()
            );
            let alignment = tree.root_node().named_child(0).unwrap();
            assert_eq!(alignment.kind(), "alignment");
            assert_eq!(alignment.byte_range(), 1..6);
        }
    }
}

fn display_column_parsers() -> impl Iterator<Item = Parser> {
    parsers_for_languages([
        get_test_fixture_language("display_column"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("display_column"),
    ])
}

#[test]
fn test_parsing_get_column_after_empty_included_range() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("depends_on_column"))
        .unwrap();
    parser
        .set_included_ranges(&[Range {
            start_byte: 1,
            end_byte: 1,
            start_point: Point::new(1, 0),
            end_point: Point::new(1, 0),
        }])
        .unwrap();

    let mut reads = Vec::new();
    let tree = parser
        .parse_with_options(
            &mut |byte, _| {
                reads.push(byte);
                &b"\nx"[byte..]
            },
            None,
        )
        .unwrap();
    assert!(reads.is_empty(), "read excluded input at {reads:?}");
    assert!(tree.root_node().has_error());
    assert_eq!(tree.root_node().end_byte(), 1);
}

#[test]
fn test_parsing_get_column_at_and_past_eof() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("get_col_eof"))
        .unwrap();

    for source in ["a", "\nHello"] {
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{}", root.to_sexp());
        assert_eq!(root.named_child_count(), source.len());
        assert_eq!(root.end_byte(), source.len());
    }
}

#[test]
fn test_parsing_external_indentation_at_eof_after_padding() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("uses_current_column"))
        .unwrap();

    for source in ["do", "do ", "do  ", "do\t", "do\n"] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), "(ERROR)", "{source:?}");
    }
}

#[test]
fn test_parsing_truncated_external_words() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("external_word_token"))
        .unwrap();
    for source in [
        "\nl",
        "\nle",
        "\nlet a = b;\n@ here\nl",
        "\nlet a = b;\n@ here\nle",
    ] {
        let tree = parser.parse(source).unwrap();
        let start = source.rfind('\n').unwrap() + 1;
        let word = tree
            .root_node()
            .descendant_for_byte_range(start, source.len())
            .unwrap();
        assert_eq!(word.kind(), "identifier", "{source:?}");
        assert_eq!(word.byte_range(), start..source.len());
        assert!(tree.root_node().has_error());
    }
}

#[test]
fn test_parsing_truncated_indentation_blocks() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("uses_current_column"))
        .unwrap();
    for (source, expected) in [
        ("\ndo a", "(ERROR (identifier))"),
        (
            "\ndo a\n  ",
            "(block (do_expression (block (identifier)) (MISSING _dedent)))",
        ),
        (
            "\ndo a\n   ",
            "(block (do_expression (block (identifier)) (MISSING _dedent)))",
        ),
        ("\ndo a\n   e", "(ERROR (identifier) (identifier))"),
    ] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected, "{source:?}");
    }
    let source = "\na = do b\n       c + do e\n              f\n              g\n       h\ni\n";
    for length in 32..=37 {
        let tree = parser.parse(&source[..length]).unwrap();
        let block = tree.root_node().descendant_for_byte_range(8, 25).unwrap();
        assert_eq!(block.kind(), "block", "prefix {length}");
        assert_eq!(block.byte_range(), 8..25, "prefix {length}");
    }
}

#[test]
fn test_parsing_truncated_python_match_patterns() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("python")).unwrap();
    let source = "\nmatch command.split():\n    case [\"north\"] | [\"go\", \"north\"]:\n        current_room = current_room.neighbor(\"north\")\n    case [\"get\", obj] | [\"pick\", \"up\", obj] | [\"pick\", ";
    let tree = parser.parse(source).unwrap();
    let root = tree.root_node();
    assert_eq!(root.kind(), "module");
    assert_eq!(root.named_child(0).unwrap().kind(), "match_statement");
    assert!(root.has_error());
}

#[test]
fn test_parsing_truncated_bash_with_missing_tokens_at_eof() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("bash")).unwrap();

    for (source, expected) in [
        (
            "\n(\n  ./start-server --port=80\n) &\n\ntime ( cd tests && sh run-tests.sh ",
            "(program (subshell (command name: (command_name (word)) argument: (word))) (command name: (command_name (word)) (subshell (list (command name: (command_name (word)) argument: (word)) (command name: (command_name (word)) argument: (word))) (MISSING \")\"))))",
        ),
        (
            "\nif (( 1 < 2 ? 1 : 2 )); then\n\treturn 1\n",
            "(program (if_statement condition: (command name: (command_name (arithmetic_expansion (ternary_expression condition: (binary_expression left: (number) right: (number)) consequence: (number) alternative: (number))))) (command name: (command_name (word)) argument: (number)) (MISSING \"fi\")))",
        ),
        (
            "\nwhoami | cat\ncat foo | ",
            "(program (pipeline (command name: (command_name (word))) (command name: (command_name (word)))) (pipeline (command name: (command_name (word)) argument: (word)) (command name: (command_name (MISSING word)))))",
        ),
        (
            "\na | b && c && d; d e f || ",
            "(program (list (list (pipeline (command name: (command_name (word))) (command name: (command_name (word)))) (command name: (command_name (word)))) (command name: (command_name (word)))) (list (command name: (command_name (word)) argument: (word) argument: (word)) (command name: (command_name (MISSING word)))))",
        ),
        (
            "\n$(eval ec",
            "(program (command name: (command_name (command_substitution (command name: (command_name (word)) argument: (word)) (MISSING \")\")))))",
        ),
    ] {
        let tree = parser.parse(source).unwrap();
        assert_eq!(tree.root_node().to_sexp(), expected, "{source:?}");
    }
}

#[test]
fn test_parsing_by_halting_at_offset() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();

    let source_code = "function foo() { return 1; }".repeat(1000);

    let mut seen_byte_offsets = vec![];

    parser
        .parse_with_options(
            &mut |offset, _| {
                if offset < source_code.len() {
                    &source_code.as_bytes()[offset..]
                } else {
                    &[]
                }
            },
            Some(ParseOptions::new().progress_callback(&mut |p| {
                seen_byte_offsets.push(p.current_byte_offset());
                ControlFlow::Continue(())
            })),
        )
        .unwrap();

    assert!(seen_byte_offsets.len() > 100);
}

#[test]
fn test_decode_utf32() {
    use widestring::u32cstr;

    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let utf32_text = u32cstr!("pub fn foo() { println!(\"€50\"); }");
    let utf32_text = unsafe {
        std::slice::from_raw_parts(utf32_text.as_ptr().cast::<u8>(), utf32_text.len() * 4)
    };

    struct U32Decoder;

    impl Decode for U32Decoder {
        fn decode(bytes: &[u8]) -> (i32, u32) {
            if bytes.len() >= 4 {
                #[cfg(target_endian = "big")]
                {
                    (
                        i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                        4,
                    )
                }

                #[cfg(target_endian = "little")]
                {
                    (
                        i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                        4,
                    )
                }
            } else {
                (0, 0)
            }
        }
    }

    let tree = parser
        .parse_custom_encoding::<U32Decoder, _, _>(
            &mut |offset, _| {
                if offset < utf32_text.len() {
                    &utf32_text[offset..]
                } else {
                    &[]
                }
            },
            None,
        )
        .unwrap();

    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (expression_statement (macro_invocation macro: (identifier) (token_tree (string_literal (string_content))))))))"
    );
}

#[test]
fn test_decode_cp1252() {
    use encoding_rs::WINDOWS_1252;

    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let windows_1252_text = WINDOWS_1252.encode("pub fn foo() { println!(\"€50\"); }").0;

    struct Cp1252Decoder;

    impl Decode for Cp1252Decoder {
        fn decode(bytes: &[u8]) -> (i32, u32) {
            if !bytes.is_empty() {
                let byte = bytes[0];
                (i32::from(byte), 1)
            } else {
                (0, 0)
            }
        }
    }

    let tree = parser
        .parse_custom_encoding::<Cp1252Decoder, _, _>(
            &mut |offset, _| &windows_1252_text[offset..],
            None,
        )
        .unwrap();

    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (expression_statement (macro_invocation macro: (identifier) (token_tree (string_literal (string_content))))))))"
    );
}

#[test]
fn test_decode_macintosh() {
    use encoding_rs::MACINTOSH;

    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let macintosh_text = MACINTOSH.encode("pub fn foo() { println!(\"€50\"); }").0;

    struct MacintoshDecoder;

    impl Decode for MacintoshDecoder {
        fn decode(bytes: &[u8]) -> (i32, u32) {
            if !bytes.is_empty() {
                let byte = bytes[0];
                (i32::from(byte), 1)
            } else {
                (0, 0)
            }
        }
    }

    let tree = parser
        .parse_custom_encoding::<MacintoshDecoder, _, _>(
            &mut |offset, _| &macintosh_text[offset..],
            None,
        )
        .unwrap();

    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (expression_statement (macro_invocation macro: (identifier) (token_tree (string_literal (string_content))))))))"
    );
}

#[test]
fn test_decode_utf24le() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let mut utf24le_text = Vec::new();
    for c in "pub fn foo() { println!(\"€50\"); }".chars() {
        let code_point = c as u32;
        utf24le_text.push((code_point & 0xFF) as u8);
        utf24le_text.push(((code_point >> 8) & 0xFF) as u8);
        utf24le_text.push(((code_point >> 16) & 0xFF) as u8);
    }

    struct Utf24LeDecoder;

    impl Decode for Utf24LeDecoder {
        fn decode(bytes: &[u8]) -> (i32, u32) {
            if bytes.len() >= 3 {
                (i32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]), 3)
            } else {
                (0, 0)
            }
        }
    }

    let tree = parser
        .parse_custom_encoding::<Utf24LeDecoder, _, _>(
            &mut |offset, _| &utf24le_text[offset..],
            None,
        )
        .unwrap();

    assert_eq!(
        tree.root_node().to_sexp(),
        "(source_file (function_item (visibility_modifier) name: (identifier) parameters: (parameters) body: (block (expression_statement (macro_invocation macro: (identifier) (token_tree (string_literal (string_content))))))))"
    );
}

#[test]
fn test_grammars_that_should_not_compile() {
    assert!(
        generate_parser(
            r#"
        {
            "name": "issue_1111",
            "rules": {
                "source_file": { "type": "STRING", "value": "" }
            },
        }
        "#
        )
        .is_err()
    );
}

#[test]
fn test_error_recovery_with_tokens_that_match_the_empty_string() {
    // Each grammar's only token can match the empty string, but nothing in the input.
    for (grammar_json, input) in [
        (
            // The lexer reads to the end of the input before falling back to the empty match.
            r#"
            {
                "name": "empty_match_after_reading_ahead",
                "rules": {
                    "source_file": { "type": "SYMBOL", "name": "word" },
                    "word": { "type": "PATTERN", "value": "a*b|" }
                }
            }
            "#,
            "a",
        ),
        (
            r#"
            {
                "name": "issue_1271",
                "rules": {
                    "source_file": { "type": "SYMBOL", "name": "identifier" },
                    "identifier": {
                        "type": "TOKEN",
                        "content": {
                            "type": "REPEAT",
                            "content": { "type": "PATTERN", "value": "a" }
                        }
                    }
                }
            }
            "#,
            "b",
        ),
        (
            r#"
            {
                "name": "issue_1156_expl_1",
                "rules": {
                    "source_file": {
                        "type": "TOKEN",
                        "content": {
                            "type": "REPEAT",
                            "content": { "type": "STRING", "value": "c" }
                        }
                    }
                }
            }
            "#,
            "x",
        ),
        (
            r#"
            {
                "name": "issue_1156_expl_2",
                "rules": {
                    "source_file": {
                        "type": "TOKEN",
                        "content": {
                            "type": "CHOICE",
                            "members": [
                                { "type": "STRING", "value": "e" },
                                { "type": "BLANK" }
                            ]
                        }
                    }
                }
            }
            "#,
            "x",
        ),
        (
            r#"
            {
                "name": "issue_1156_expl_3",
                "rules": {
                    "source_file": {
                        "type": "IMMEDIATE_TOKEN",
                        "content": {
                            "type": "REPEAT",
                            "content": { "type": "STRING", "value": "p" }
                        }
                    }
                }
            }
            "#,
            "x",
        ),
        (
            r#"
            {
                "name": "issue_1156_expl_4",
                "rules": {
                    "source_file": {
                        "type": "IMMEDIATE_TOKEN",
                        "content": {
                            "type": "CHOICE",
                            "members": [
                                { "type": "STRING", "value": "r" },
                                { "type": "BLANK" }
                            ]
                        }
                    }
                }
            }
            "#,
            "x",
        ),
    ] {
        let (parser_name, parser_code) = generate_parser(grammar_json).unwrap();
        let mut parser = Parser::new();
        parser
            .set_language(&get_test_language(&parser_name, &parser_code, None))
            .unwrap();

        let mut progress_checks = 0;
        let tree = parser
            .parse_with_options(
                &mut |offset, _| &input.as_bytes()[offset..],
                Some(ParseOptions::new().progress_callback(&mut |_| {
                    progress_checks += 1;
                    if progress_checks > 100 {
                        // error recovery should skip the input rather than the empty token
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })),
            )
            .unwrap_or_else(|| panic!("{parser_name}: error recovery didn't finish"));
        let root = tree.root_node();
        assert_eq!(root.end_byte(), input.len(), "{parser_name}");
        assert!(root.has_error(), "{parser_name}");
    }
}

#[test]
fn test_error_recovery_with_empty_tokens_across_included_range_gaps() {
    let (parser_name, parser_code) = generate_parser(
        r#"
        {
            "name": "empty_token_in_ranges",
            "rules": {
                "source_file": { "type": "SYMBOL", "name": "word" },
                "word": { "type": "PATTERN", "value": "a*" }
            }
        }
        "#,
    )
    .unwrap();
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_language(&parser_name, &parser_code, None))
        .unwrap();
    let range = |start: usize, end: usize| Range {
        start_byte: start,
        end_byte: end,
        start_point: Point::new(0, start),
        end_point: Point::new(0, end),
    };
    for (input, ranges) in [
        ("b<%%>b", vec![range(0, 1), range(5, 6)]),
        ("bbbbbbbbbb", vec![range(0, 1), range(3, 4)]),
        ("bbbbbbbbbb", vec![range(0, 1), range(2, 2), range(8, 9)]),
    ] {
        parser.set_included_ranges(&ranges).unwrap();
        let mut progress_checks = 0;
        let tree = parser
            .parse_with_options(
                &mut |offset, _| &input.as_bytes()[offset..],
                Some(ParseOptions::new().progress_callback(&mut |_| {
                    progress_checks += 1;
                    if progress_checks > 100 {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })),
            )
            .unwrap_or_else(|| panic!("{input} {ranges:?}: error recovery didn't finish"));
        let root = tree.root_node();
        assert_eq!(
            root.end_byte(),
            ranges.last().unwrap().end_byte,
            "{input} {ranges:?}"
        );
        assert!(root.has_error(), "{input} {ranges:?}");
    }
}

fn chunked_input<'a>(text: &'a str, size: usize) -> impl FnMut(usize, Point) -> &'a [u8] {
    move |offset, _| &text.as_bytes()[offset..text.len().min(offset + size)]
}

#[test]
fn test_parse_options_reborrow() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("rust")).unwrap();

    let parse_count = AtomicUsize::new(0);

    let mut callback = |_: &ParseState| {
        parse_count.fetch_add(1, Ordering::SeqCst);
        ControlFlow::Continue(())
    };
    let mut options = ParseOptions::new().progress_callback(&mut callback);

    let text1 = "fn first() {}".repeat(20);
    let text2 = "fn second() {}".repeat(20);

    let tree1 = parser
        .parse_with_options(
            &mut |offset, _| {
                if offset >= text1.len() {
                    &[]
                } else {
                    &text1.as_bytes()[offset..]
                }
            },
            Some(options.reborrow()),
        )
        .unwrap();

    assert_eq!(tree1.root_node().child(0).unwrap().kind(), "function_item");

    let tree2 = parser
        .parse_with_options(
            &mut |offset, _| {
                if offset >= text2.len() {
                    &[]
                } else {
                    &text2.as_bytes()[offset..]
                }
            },
            Some(options.reborrow()),
        )
        .unwrap();

    assert_eq!(tree2.root_node().child(0).unwrap().kind(), "function_item");

    assert!(parse_count.load(Ordering::SeqCst) > 0);
}

#[test]
fn test_required_nonterminal_extra_preserves_line_before_error() {
    let grammar = serde_json::json!({
        "name": "required_extra_recovery_line",
        "extras": [{"type": "PATTERN", "value": "\\s"}, {"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "line"}},
            "line": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "l"},
                {"type": "SYMBOL", "name": "comment"}
            ]},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "REPEAT", "content": {"type": "PATTERN", "value": "[a-z]"}},
                {"type": "STRING", "value": "#"}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for source in ["l#a#\nx", "l#a#x"] {
            let tree = parser.parse(source).unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (line (comment)) (ERROR))",
                "{source}"
            );
            assert_eq!(tree.root_node().byte_range(), 0..source.len());
            assert_eq!(tree.root_node().named_child(0).unwrap().byte_range(), 0..4);
        }
    }
}

#[test]
fn test_required_nonterminal_extra_recovers_before_external_eof() {
    let languages = [
        get_test_fixture_language("required_extra_eof_recovery"),
        #[cfg(feature = "wasm")]
        super::helpers::fixtures::get_test_fixture_language_wasm("required_extra_eof_recovery"),
    ];
    for mut parser in parsers_for_languages(languages) {
        for source in ["a", "ab", "abq"] {
            let tree = parser.parse(source).unwrap();
            let expected = match source {
                "a" => "(source_file (prefix (MISSING \"b\")) (comment (marker)))",
                "ab" => "(source_file (prefix) (comment (marker)))",
                _ => "(source_file (comment (marker)))",
            };
            assert_eq!(tree.root_node().to_sexp(), expected, "{source}");
            assert_eq!(tree.root_node().has_error(), source == "a");
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

#[test]
fn test_required_nonterminal_extra_recovers_missing_start() {
    let grammar = serde_json::json!({
        "name": "required_extra_recovery_missing_start",
        "extras": [{"type": "PATTERN", "value": "\\s"}, {"type": "SYMBOL", "name": "comment"}],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "line"}},
            "line": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "l"},
                {"type": "SYMBOL", "name": "comment"},
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "\n"}}
            ]},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "STRING", "value": "x"},
                {"type": "STRING", "value": "#"}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        let tree = parser.parse("lx#\n").unwrap();
        assert_eq!(
            tree.root_node().to_sexp(),
            "(source_file (line (comment (MISSING \"#\"))))"
        );
        let comment = tree
            .root_node()
            .named_child(0)
            .unwrap()
            .named_child(0)
            .unwrap();
        assert!(!comment.is_extra());
        let missing = comment.child(0).unwrap();
        assert!(missing.is_missing());
        assert_eq!(missing.byte_range(), 1..1);
        let tree = parser.parse("l#x#\n").unwrap();
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().byte_range(), 0..5);
    }
}

#[test]
fn test_adjacent_required_and_extra_comments_scale_quadratically() {
    let grammar = serde_json::json!({
        "name": "adjacent_comments",
        "extras": [
            {"type": "PATTERN", "value": "\\s"},
            {"type": "SYMBOL", "name": "comment"}
        ],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "comment"},
                {"type": "SYMBOL", "name": "line"}
            ]}},
            "line": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "l"},
                {"type": "SYMBOL", "name": "comment"}
            ]},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "REPEAT", "content": {"type": "PATTERN", "value": "[a-z]"}},
                {"type": "STRING", "value": "#"}
            ]}
        }
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    for language in compile_languages(&name, &code) {
        for error_position in ["none", "before", "middle", "after"] {
            let measure = |count: usize| {
                let mut source = "#a# ".repeat(count);
                let error_offset = match error_position {
                    "before" => 0,
                    "middle" => count * 2,
                    _ => count * 4,
                };
                let has_error = error_position != "none";
                if has_error {
                    source.insert_str(error_offset, "x ");
                }
                let ((), bytes) = allocations::record_allocated_bytes(|| {
                    let mut parser = parser_for_language(&language);
                    let tree = parser.parse(&source).unwrap();
                    let root = tree.root_node();
                    assert_eq!(root.has_error(), has_error);
                    assert_eq!(root.end_byte(), source.len());
                    let mut cursor = root.walk();
                    let comments = root
                        .named_children(&mut cursor)
                        .filter(|node| node.kind() == "comment")
                        .collect::<Vec<_>>();
                    assert_eq!(comments.len(), count);
                    for (index, comment) in comments.into_iter().enumerate() {
                        let start =
                            index * 4 + usize::from(has_error && index * 4 >= error_offset) * 2;
                        assert_eq!(comment.byte_range(), start..start + 3);
                    }
                });
                bytes
            };
            let small = measure(40);
            let large = measure(160);
            assert!(
                large < small * 32,
                "{error_position}: 40 comments allocated {small} bytes, 160 allocated {large}"
            );
        }
    }

    for (index, precedence) in [-1, 0, 1].into_iter().enumerate() {
        let mut grammar = grammar.clone();
        grammar["name"] = serde_json::json!(format!("adjacent_comments_precedence_{index}"));
        grammar["rules"]["line"] = serde_json::json!({
            "type": "PREC_DYNAMIC", "value": precedence,
            "content": grammar["rules"]["line"].clone()
        });
        for mut parser in parsers_for_grammar(&grammar.to_string()) {
            let source = format!("l{}", "#a# ".repeat(40));
            let tree = parser.parse(&source).unwrap();
            assert!(!tree.root_node().has_error());
            let line = tree.root_node().named_child(0).unwrap();
            assert_eq!(line.kind(), "line");
            assert!(line.named_child_count() > 0);
            assert!(
                (0..line.named_child_count())
                    .any(|index| { !line.named_child(index as u32).unwrap().is_extra() })
            );
        }
    }
}

#[test]
fn test_explicit_nonterminal_extras_preserve_required_occurrences() {
    let grammar = serde_json::json!({
        "name": "explicit_nonterminal_extra",
        "extras": [
            {"type": "PATTERN", "value": "\\s"},
            {"type": "SYMBOL", "name": "comment"}
        ],
        "rules": {
            "source_file": {"type": "REPEAT", "content": {"type": "SYMBOL", "name": "line"}},
            "line": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "l"},
                {"type": "SYMBOL", "name": "comment"},
                {"type": "IMMEDIATE_TOKEN", "content": {"type": "STRING", "value": "\n"}}
            ]},
            "comment": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "REPEAT", "content": {"type": "PATTERN", "value": "[a-z]"}},
                {"type": "STRING", "value": "#"}
            ]}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for (source, preceding_comments) in [
            ("l#inside#\n", 0),
            ("#before#l#inside#\n#after#", 0),
            ("l#before##inside#\n", 1),
            ("l#before# #inside#\n", 1),
            ("l#before##before##inside#\n", 2),
        ] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error(), "{source:?}: {}", root.to_sexp());
            assert_eq!(root.end_byte(), source.len());
            let mut cursor = root.walk();
            let line = root
                .named_children(&mut cursor)
                .find(|node| node.kind() == "line")
                .unwrap();
            assert_eq!(line.named_child_count(), preceding_comments + 1);
            let comment = line
                .named_children(&mut cursor)
                .find(|node| !node.is_extra())
                .unwrap();
            assert_eq!(comment.utf8_text(source.as_bytes()).unwrap(), "#inside#");
            for extra in line
                .named_children(&mut cursor)
                .filter(tree_sitter::Node::is_extra)
            {
                assert_eq!(extra.kind(), "comment");
                assert_eq!(extra.utf8_text(source.as_bytes()).unwrap(), "#before#");
            }
            assert!(!comment.is_extra());
            let extras = root
                .named_children(&mut cursor)
                .filter(|node| node.kind() == "comment")
                .collect::<Vec<_>>();
            let expected = if source.starts_with('#') {
                vec![(0..8, "#before#"), (18..25, "#after#")]
            } else {
                vec![]
            };
            assert_eq!(extras.len(), expected.len());
            for (child, (range, text)) in extras.iter().zip(expected) {
                assert!(child.is_extra());
                assert_eq!(child.byte_range(), range);
                assert_eq!(child.utf8_text(source.as_bytes()).unwrap(), text);
            }
        }
        let tree = parser.parse("l##\n \n#a#\n").unwrap();
        assert!(!tree.root_node().has_error());
        let line = tree.root_node().named_child(0).unwrap();
        assert_eq!(line.byte_range(), 0..10);
        assert!(line.named_child(0).unwrap().is_extra());
        assert!(!line.named_child(1).unwrap().is_extra());
        for source in ["l\n", "l#inside# \n"] {
            let tree = parser.parse(source).unwrap();
            assert!(
                tree.root_node().has_error(),
                "{source:?}: {}",
                tree.root_node().to_sexp()
            );
            assert_eq!(tree.root_node().end_byte(), source.len());
        }
    }
}

#[test]
fn test_immediate_tokens_preserve_extra_context() {
    for (external, shared) in [(false, false), (true, false), (true, true)] {
        let name = if shared {
            "immediate_shared_external"
        } else if external {
            "immediate_external"
        } else {
            "immediate_internal"
        };
        let grammar = format!(
            r#"
            module.exports = grammar({{
                name: '{name}',
                externals: $ => {externals},
                extras: $ => [/\s/, $.comment],
                rules: {{
                    source_file: $ => repeat(choice($.strict, $.mixed, $.fallback)),
                    strict: _ => seq('b', token.immediate('"s"')),
                    fallback: _ => seq('c', choice(token.immediate('y'), 'z')),
                    mixed: $ => seq('a', choice(
                        alias(token.immediate('xx'), $.immediate),
                        alias(token(/x+/), $.regular),
                    )),
                    {comment}
                }},
            }});
        "#,
            externals = if shared {
                "[$.comment, token.immediate('xx'), token(/x+/)]"
            } else if external {
                "[$.comment]"
            } else {
                "[]"
            },
            comment = if external {
                ""
            } else {
                "comment: _ => seq('#', repeat(/[a-z]/), '#'),"
            }
        );
        let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
        std::fs::create_dir_all(&temporary_root).unwrap();
        let directory = tempfile::tempdir_in(temporary_root).unwrap();
        let grammar_path = directory.path().join("grammar.js");
        std::fs::write(&grammar_path, grammar).unwrap();
        if external {
            std::fs::write(directory.path().join("scanner.c"), r#"
                #include "tree_sitter/parser.h"
                void *tree_sitter_LANG_external_scanner_create(void) { return NULL; }
                void tree_sitter_LANG_external_scanner_destroy(void *p) { (void)p; }
                unsigned tree_sitter_LANG_external_scanner_serialize(void *p, char *b) { (void)p; (void)b; return 0; }
                void tree_sitter_LANG_external_scanner_deserialize(void *p, const char *b, unsigned n) { (void)p; (void)b; (void)n; }
                bool tree_sitter_LANG_external_scanner_scan(void *p, TSLexer *lexer, const bool *valid) {
                    (void)p;
                    SHARED_SCAN
                    if (!valid[0] || lexer->lookahead != '#') return false;
                    lexer->advance(lexer, false);
                    while (lexer->lookahead && lexer->lookahead != '#') lexer->advance(lexer, false);
                    if (lexer->lookahead != '#') return false;
                    lexer->advance(lexer, false);
                    lexer->result_symbol = 0;
                    return true;
                }
            "#.replace("LANG", name).replace("SHARED_SCAN", if shared {
                r"
                    if (lexer->lookahead == 'x' && (valid[1] || valid[2])) {
                        unsigned count = 0;
                        do { lexer->advance(lexer, false); count++; } while (lexer->lookahead == 'x');
                        if (valid[1] && count == 2) lexer->result_symbol = 1;
                        else if (valid[2]) lexer->result_symbol = 2;
                        else return false;
                        return true;
                    }
                "
            } else { "" })).unwrap();
        }
        let json = tree_sitter_generate::load_grammar_file(&grammar_path, None).unwrap();
        let (name, code) = generate_parser(&json).unwrap();
        let languages = [
            get_test_language(&name, &code, Some(directory.path())),
            #[cfg(feature = "wasm")]
            super::helpers::fixtures::get_test_language_wasm_with_scanner(
                &name,
                &code,
                Some(directory.path()),
            ),
        ];
        for mut parser in parsers_for_languages(languages) {
            let valid = parser.parse("b\"s\"").unwrap();
            assert!(!valid.root_node().has_error());
            let invalid = parser.parse("b#comment#\"s\"").unwrap();
            assert!(invalid.root_node().has_error());
            for input in ["cy", "c#comment#z"] {
                assert!(!parser.parse(input).unwrap().root_node().has_error());
            }
            let rejected_source = "c#comment#y";
            let rejected = parser.parse(rejected_source).unwrap();
            assert!(rejected.root_node().has_error());
            assert_eq!(rejected.root_node().end_byte(), rejected_source.len());
            let tree = parser.parse("axx").unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (mixed (immediate)))"
            );
            let tree = parser.parse("a#comment#xx").unwrap();
            assert_eq!(
                tree.root_node().to_sexp(),
                "(source_file (mixed (comment) (regular)))"
            );
        }
    }
}

#[test]
fn test_immediate_string_content_precedes_nonterminal_extras() {
    let grammar = r#"
        module.exports = grammar({
            name: 'immediate_string_content',
            extras: $ => [/\s+/, $.comment],
            rules: {
                document: $ => repeat($.string),
                string: $ => seq('"', repeat(alias(token.immediate(/[^"\\]+/), $.content)), token.immediate('"')),
                comment: _ => seq('/*', repeat(choice(/[^*]+/, '*')), '*/'),
            },
        });
    "#;
    let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&temporary_root).unwrap();
    let file = tempfile::Builder::new()
        .suffix(".js")
        .tempfile_in(temporary_root)
        .unwrap();
    std::fs::write(file.path(), grammar).unwrap();
    let json = load_grammar_file(file.path(), None).unwrap();
    for mut parser in parsers_for_grammar(&json) {
        for source in ["\"/*\"", "\"a/*b\"", "/*outside*/\"/*\""] {
            let tree = parser.parse(source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error(), "{source:?}: {}", root.to_sexp());
            let string = root
                .named_child((root.named_child_count() - 1) as u32)
                .unwrap();
            assert_eq!(string.kind(), "string");
            assert_eq!(string.child_count(), 3);
            let content = string.child(1).unwrap();
            let expected = if source == "\"a/*b\"" { "a/*b" } else { "/*" };
            assert_eq!(content.utf8_text(source.as_bytes()).unwrap(), expected);
            assert!(!content.is_extra());
        }
    }
}

#[test]
fn test_parsing_with_trailing_empty_included_ranges() {
    let grammar = serde_json::json!({
        "name": "included_range_end_invalidation",
        "extras": [],
        "externals": [{"type": "SYMBOL", "name": "end_marker"}],
        "rules": {"document": {"type": "SEQ", "members": [
            {"type": "REPEAT", "content": {"type": "PATTERN", "value": "[\\s\\S]"}},
            {"type": "SYMBOL", "name": "end_marker"}
        ]}}
    });
    let (name, code) = generate_parser(&grammar.to_string()).unwrap();
    let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&temporary_root).unwrap();
    let directory = tempfile::tempdir_in(temporary_root).unwrap();
    std::fs::write(directory.path().join("scanner.c"), r#"
        #include "tree_sitter/parser.h"
        void *tree_sitter_included_range_end_invalidation_external_scanner_create(void) { return NULL; }
        void tree_sitter_included_range_end_invalidation_external_scanner_destroy(void *p) { (void)p; }
        unsigned tree_sitter_included_range_end_invalidation_external_scanner_serialize(void *p, char *b) { (void)p; (void)b; return 0; }
        void tree_sitter_included_range_end_invalidation_external_scanner_deserialize(void *p, const char *b, unsigned n) { (void)p; (void)b; (void)n; }
        bool tree_sitter_included_range_end_invalidation_external_scanner_scan(void *p, TSLexer *lexer, const bool *valid) {
            (void)p;
            if (!valid[0] || !lexer->eof(lexer)) return false;
            lexer->result_symbol = 0;
            return true;
        }
    "#).unwrap();
    let language = get_test_language(&name, &code, Some(directory.path()));
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    parser
        .set_included_ranges(&[
            tree_sitter::Range {
                start_byte: 0,
                end_byte: 2,
                start_point: Point::new(0, 0),
                end_point: Point::new(1, 0),
            },
            tree_sitter::Range {
                start_byte: 4,
                end_byte: 4,
                start_point: Point::new(1, 2),
                end_point: Point::new(1, 2),
            },
        ])
        .unwrap();
    let tree = parser.parse("a\n> ").unwrap();
    assert_eq!(tree.root_node().end_byte(), 4);
    parser
        .set_included_ranges(&[tree_sitter::Range {
            start_byte: 0,
            end_byte: 3,
            start_point: Point::new(0, 0),
            end_point: Point::new(1, 0),
        }])
        .unwrap();
    let tree = parser.parse("a[\n> ").unwrap();
    assert_eq!(tree.root_node().end_byte(), 3);
    assert_eq!(tree.root_node().end_position(), Point::new(1, 0));
    parser
        .set_included_ranges(&[
            tree_sitter::Range {
                start_byte: 0,
                end_byte: 3,
                start_point: Point::new(0, 0),
                end_point: Point::new(1, 0),
            },
            tree_sitter::Range {
                start_byte: 5,
                end_byte: 5,
                start_point: Point::new(1, 2),
                end_point: Point::new(1, 2),
            },
        ])
        .unwrap();
    let tree = parser.parse("a[\n> ").unwrap();
    assert_eq!(tree.root_node().end_byte(), 5);
}

#[test]
fn test_word_keywords_with_nonalphabetic_prefixes() {
    for prefix in [":", "1", "a", "é", "_"] {
        let keyword = format!("{prefix}b");
        let grammar = serde_json::json!({
            "name": format!("word_prefix_{}", prefix.chars().next().unwrap() as u32),
            "word": "identifier",
            "extras": [{"type": "PATTERN", "value": "\\s"}],
            "rules": {
                "document": {"type": "SEQ", "members": [
                    {"type": "SYMBOL", "name": "rule"},
                    {"type": "SYMBOL", "name": "condition"}
                ]},
                "rule": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": keyword}, {"type": "STRING", "value": "p"}
                ]},
                "condition": {"type": "SEQ", "members": [
                    {"type": "STRING", "value": prefix}, {"type": "SYMBOL", "name": "name"}
                ]},
                "name": {"type": "PATTERN", "value": "b[ ]*[pq]"},
                "identifier": {"type": "TOKEN", "content": {"type": "CHOICE", "members": [
                    {"type": "STRING", "value": "p"},
                    {"type": "STRING", "value": keyword},
                    {"type": "STRING", "value": prefix}
                ]}}
            }
        });
        for mut parser in parsers_for_grammar(&grammar.to_string()) {
            let valid = format!("{keyword} p {prefix} b q");
            assert!(
                !parser.parse(&valid).unwrap().root_node().has_error(),
                "{valid}"
            );
            let invalid = format!("{keyword} p {keyword} q");
            assert!(
                parser.parse(&invalid).unwrap().root_node().has_error(),
                "{invalid}"
            );
        }
    }
}

#[test]
fn test_low_precedence_word_keywords_ignore_initial_character_class() {
    let grammar = serde_json::json!({
        "name": "low_precedence_word_prefix",
        "word": "other",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "rules": {
            "document": {"type": "REPEAT1", "content": {"type": "SYMBOL", "name": "string"}},
            "string": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "\""},
                {"type": "CHOICE", "members": [
                    {"type": "SYMBOL", "name": "boolean"},
                    {"type": "SYMBOL", "name": "other"}
                ]},
                {"type": "STRING", "value": "\""}
            ]},
            "boolean": {"type": "CHOICE", "members": [
                {"type": "STRING", "value": "1true@"},
                {"type": "STRING", "value": "false@"}
            ]},
            "other": {"type": "TOKEN", "content": {"type": "PREC", "value": -1,
                "content": {"type": "PATTERN", "value": "[^\"]+"}
            }}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        let tree = parser.parse("\"1true@ \"\n\"false@ \"").unwrap();
        assert_eq!(
            tree.root_node().to_sexp(),
            "(document (string (other)) (string (other)))"
        );
    }
}

#[test]
fn test_external_scanner_state_interning_and_reset_scaling() {
    use std::fmt::Write as _;

    let language = get_language("bash");
    let measure_small_heredocs = |parser: &mut Parser| {
        fastest_thread_time_per_run(Duration::from_millis(50), || {
            for snippet in ["cat <<EOF\nhi\nEOF\n", "cat <<END\nx\nEND\n"] {
                let tree = parser.parse(snippet).unwrap();
                let root = tree.root_node();
                assert!(!root.has_error());
                assert_eq!(root.end_byte(), snippet.len());
            }
        })
    };

    let mut cold_parser = Parser::new();
    cold_parser.set_language(&language).unwrap();
    let cold = measure_small_heredocs(&mut cold_parser);

    let mut warm_parser = Parser::new();
    warm_parser.set_language(&language).unwrap();
    let mut measure_distinct_heredocs = |count: usize| {
        let mut source = String::new();
        for index in 0..count {
            writeln!(source, "cat <<EOF_{index}\nhello\nEOF_{index}").unwrap();
        }
        fastest_thread_time_per_run(Duration::from_millis(100), || {
            assert!(!warm_parser.parse(&source).unwrap().root_node().has_error());
        })
    };
    let (few, many) = (
        measure_distinct_heredocs(2_000),
        measure_distinct_heredocs(50_000),
    );
    assert!(many < few * 100, "few: {few:?}, many: {many:?}");

    let warm = measure_small_heredocs(&mut warm_parser);
    assert!(warm < cold * 4, "cold: {cold:?}, warm: {warm:?}");
}

fn assert_tree_navigation_consistent(root: tree_sitter::Node<'_>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        assert_eq!(children.len() as u32, node.child_count());
        let named_from_children: Vec<_> = children
            .iter()
            .copied()
            .filter(tree_sitter::Node::is_named)
            .collect();
        assert_eq!(named_from_children.len(), node.named_child_count());
        for (i, &expected) in named_from_children.iter().enumerate() {
            let actual = node.named_child(i as u32).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(actual.parent(), Some(node));
            assert_eq!(
                actual.prev_named_sibling(),
                i.checked_sub(1).map(|p| named_from_children[p])
            );
            assert_eq!(
                actual.next_named_sibling(),
                named_from_children.get(i + 1).copied()
            );
        }
        for &child in &children {
            assert_eq!(child.parent(), Some(node));
            stack.push(child);
        }
    }
}

#[test]
fn test_delimited_tokens_contain_utf8_decode_errors() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    for (first_line, tail) in [
        (
            &b"char *s = \"caf\xe9 /*\";\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n/* end */\n"[..],
        ),
        (
            &b"char *s = \"caf\xe9 http://x\";\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n"[..],
        ),
        (
            &b"char *s = \"\xe9 /*\";\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n/* end */\n"[..],
        ),
        (
            &b"char c = 'a\xe9z';\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n/* end */\n"[..],
        ),
        (
            &b"char c = '\xe9';\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n"[..],
        ),
        (
            &b"/* caf\xe9 \"unclosed */\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\nchar *end_str = \"ok\";\n"[..],
        ),
        (
            &b"// caf\xe9 /*\n"[..],
            &b"#define VALUE 1\nint following = VALUE;\n/* end */\n"[..],
        ),
    ] {
        let source = [first_line, tail].concat();
        let tree = parser.parse(&source).unwrap();
        let root = tree.root_node();
        assert!(root.has_error(), "{}", root.to_sexp());
        assert!(
            root.to_sexp().contains("(ERROR (UNEXPECTED INVALID))"),
            "{}",
            root.to_sexp()
        );
        assert_tree_navigation_consistent(root);

        let mut cursor = root.walk();
        let named: Vec<_> = root.named_children(&mut cursor).collect();
        let preproc = named
            .iter()
            .find(|n| n.kind() == "preproc_def")
            .unwrap_or_else(|| panic!("missing preproc_def in {}", root.to_sexp()));
        assert!(!preproc.has_error(), "{}", preproc.to_sexp());
        assert_eq!(preproc.start_byte(), first_line.len());
        let following = named
            .iter()
            .find(|n| n.kind() == "declaration" && n.start_byte() >= preproc.end_byte())
            .unwrap_or_else(|| panic!("missing following declaration in {}", root.to_sexp()));
        assert!(!following.has_error(), "{}", following.to_sexp());
    }

    let grammar = serde_json::json!({
        "name": "decode_error_wrappers",
        "extras": [
            {"type": "PATTERN", "value": "[ \\t\\n]+"},
            {"type": "TOKEN", "content": {"type": "PATTERN", "value": "--[^-\\n]*"}}
        ],
        "rules": {
            "source": {"type": "REPEAT1", "content": {"type": "CHOICE", "members": [
                {"type": "SYMBOL", "name": "quoted"},
                {"type": "SYMBOL", "name": "anon_wrapped"},
                {"type": "SYMBOL", "name": "triple_dash"}
            ]}},
            "quoted": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "\""},
                {"type": "ALIAS", "named": true, "value": "body", "content": {
                    "type": "IMMEDIATE_TOKEN", "content": {"type": "PATTERN", "value": "[^\"\\n]+"}
                }},
                {"type": "STRING", "value": "\""}
            ]},
            "anon_wrapped": {"type": "SEQ", "members": [
                {"type": "ALIAS", "named": false, "value": "~tok~", "content": {
                    "type": "TOKEN", "content": {"type": "PATTERN", "value": "~[^~\\n]+~"}
                }},
                {"type": "SYMBOL", "name": "triple_dash"}
            ]},
            "triple_dash": {"type": "TOKEN", "content": {"type": "PATTERN", "value": "---[a-z]+"}}
        }
    });
    for mut test_parser in parsers_for_grammar(&grammar.to_string()) {
        for input in [
            &b"\"a\xe9\" ---ok"[..],
            &b"~a\xe9~ ---first ---ok"[..],
            &b"--\xe9\n---ok"[..],
        ] {
            let tree = test_parser.parse(input).unwrap();
            let root = tree.root_node();
            assert!(root.has_error(), "{}", root.to_sexp());
            assert!(
                root.to_sexp().contains("(ERROR (UNEXPECTED INVALID))"),
                "{}",
                root.to_sexp()
            );
            assert_tree_navigation_consistent(root);
            let last = root
                .named_child((root.named_child_count() - 1) as u32)
                .unwrap();
            assert_eq!(last.kind(), "triple_dash");
            assert!(!last.has_error(), "{}", root.to_sexp());
        }
    }
}

#[test]
fn test_utf8_unicode_fast_path_across_chunks_and_line_separators() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let source = concat!(
        "const 日本語_αβγ = \"😀🚀カフェαβγ\";\n",
        "// コメント日本語αβγ😀\u{2028}const afterLs = \"ok\";\n",
        "// 段落区切り\u{2029}const afterPs = 'αβγ😀';\n",
        "/* ブロックコメント 日本語 😀 /* nested text */ const kept = 42;\n",
    );
    let full_tree = parser.parse(source).unwrap();
    let full_root = full_tree.root_node();
    assert!(!full_root.has_error(), "{}", full_root.to_sexp());
    let expected_sexp = full_root.to_sexp();
    let mut cursor = full_root.walk();
    let decl_count = full_root
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "lexical_declaration")
        .count();
    assert_eq!(decl_count, 4, "{expected_sexp}");

    let bytes = source.as_bytes();
    for chunk_size in [1usize, 2, 3, 4, 5, 7, 13] {
        let chunked_tree = parser
            .parse_with_options(
                &mut |offset, _| {
                    if offset >= bytes.len() {
                        &[]
                    } else {
                        &bytes[offset..(offset + chunk_size).min(bytes.len())]
                    }
                },
                None,
            )
            .unwrap();
        let root = chunked_tree.root_node();
        assert_eq!(root.to_sexp(), expected_sexp, "chunk_size={chunk_size}");
        assert_eq!(
            root.end_position(),
            full_root.end_position(),
            "chunk_size={chunk_size}"
        );
    }

    let utf16_units: Vec<u16> = source.encode_utf16().map(u16::to_le).collect();
    let full_utf16 = parser.parse_utf16_le(&utf16_units).unwrap();
    assert_eq!(full_utf16.root_node().to_sexp(), expected_sexp);
    for chunk_units in [1usize, 2, 3, 4, 5, 7, 13] {
        let chunked_utf16 = parser
            .parse_utf16_le_with_options(
                &mut |offset, _| {
                    if offset >= utf16_units.len() {
                        Vec::new()
                    } else {
                        utf16_units[offset..(offset + chunk_units).min(utf16_units.len())].to_vec()
                    }
                },
                None,
            )
            .unwrap();
        let root = chunked_utf16.root_node();
        assert_eq!(root.to_sexp(), expected_sexp, "chunk_units={chunk_units}");
        assert_eq!(
            root.end_position(),
            full_utf16.root_node().end_position(),
            "chunk_units={chunk_units}"
        );
    }

    let large_unicode = "const s = \"日本語αβγ😀\";\n".repeat(100);
    let canceled = parser.parse_with_options(
        &mut |offset, _| large_unicode.as_bytes().get(offset..).unwrap_or_default(),
        Some(ParseOptions::new().progress_callback(&mut |_| ControlFlow::Break(()))),
    );
    assert!(canceled.is_none());
    parser.reset();
    assert!(
        !parser
            .parse(&large_unicode)
            .unwrap()
            .root_node()
            .has_error()
    );
}

#[test]
fn test_repairs_in_nested_expressions_take_linear_time() {
    for (language, unit) in [
        ("javascript", "-;\n"),
        ("typescript/typescript", ";\n\n-"),
        ("java", "<;-"),
        ("c", "){*;"),
        ("ruby", ")(a -"),
    ] {
        assert_recovery_is_linear(language, unit, 200);
    }
}

#[test]
fn test_repeated_errors_in_nested_constructs_take_linear_time() {
    for (language, unit) in [("go", "func f() "), ("python", "max_length=100)")] {
        assert_recovery_is_linear(language, unit, 450);
    }
}

#[test]
fn test_histories_spanning_long_constructs_take_linear_time() {
    for (language, unit) in [
        ("cpp", "a += ;"),
        ("go", "]\n}\nok :\n"),
        ("javascript", ": a\n="),
        ("javascript", "=: \n\n  c "),
        ("python", ",\n        a= "),
        ("ruby", "a)\n  ,\n< "),
    ] {
        assert_recovery_is_linear(language, unit, 200);
    }
}

#[test]
fn test_error_long_after_costly_recovery_is_repaired_as_if_alone() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("python")).unwrap();
    let mut parse_last_statement = |prefix: &str| {
        let source = format!("{prefix}void f() {{ if (a {{ b(); }} }}\n");
        let tree = parser.parse(source).unwrap();
        let root = tree.root_node();
        root.children(&mut root.walk()).last().unwrap().to_sexp()
    };
    let costly = ",\n        a= ".repeat(300);
    let affordable = "\nv = 1\n".repeat(4000);
    assert_eq!(
        parse_last_statement(&format!("{costly};\n{affordable}")),
        parse_last_statement("\nv = 1\n")
    );
}

#[test]
fn test_closing_ambiguous_nested_construct_in_vain_stays_cheap() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("ambiguous_prefix_chain"))
        .unwrap();
    let mut parse = |source: String, has_suffix: bool| {
        fastest_thread_time_per_run(Duration::from_millis(50), || {
            let tree = parser.parse(&source).unwrap();
            let root = tree.root_node();
            assert!(!root.has_error());
            assert_eq!(root.named_child(2).is_some(), has_suffix);
        })
    };
    let chain = |count: usize| format!("{}* c", "* a b ".repeat(count));
    parse(format!("# s {} s;", chain(100)), true);
    let nested = parse(format!("{};", chain(1000)), false);
    let flat = parse(format!("* {}c;", "a ".repeat(3000)), false);
    assert!(nested < flat * 16, "nested={nested:?}, flat={flat:?}");
}

#[test]
fn test_closing_nested_construct_of_any_depth_keeps_valid_parse() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("long_chain_before_group_end"))
        .unwrap();
    for depth in 0..100 {
        let source = format!("( {}a x ;", "- ".repeat(depth));
        let tree = parser.parse(&source).unwrap();
        assert!(!tree.root_node().has_error(), "depth={depth}");
    }
}

#[test]
fn test_unclosed_long_chain_after_earlier_error_keeps_next_function() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    for chain in [
        format!("{}c ) ) x", "a = ".repeat(18)),
        format!("{}c : 1", "* ".repeat(33)),
    ] {
        let source = format!("int a[ = 3;\n{chain}\nint tail(void) {{ return 0; }}\n");
        let sexp = parser.parse(&source).unwrap().root_node().to_sexp();
        assert!(sexp.contains("(function_definition"), "{chain}: {sexp}");
    }
}

#[test]
fn test_resuming_paused_long_chain_reduces_it_first() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("python")).unwrap();
    let chain = format!("{}c :", "- ".repeat(17));
    let source = format!("f(;\n{chain} 1\ndef tail():\n  return 0\n");
    let tree = parser.parse(&source).unwrap();
    let root = tree.root_node();
    let chain_start = root.descendant_for_byte_range(4, 5).unwrap();
    let error = root.child_with_descendant(chain_start).unwrap();
    assert!(error.is_error());
    assert_eq!(error.byte_range(), 4..4 + chain.len());
    assert!(root.to_sexp().contains("(function_definition"));
}

#[test]
fn test_empty_external_tokens_close_deep_nesting_at_one_position() {
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("endless_empty_token"))
        .unwrap();
    let source = format!("{}a b", "(".repeat(32_000));
    let tree = parser.parse(&source).unwrap();
    let root = tree.root_node();
    assert!(!root.has_error());
    assert_eq!(root.named_child(1).unwrap().start_byte(), source.len() - 1);
}

#[test]
fn test_recovery_does_not_extend_a_repeat_before_a_rejected_name() {
    let grammar = serde_json::json!({
        "name": "guarded_repeat",
        "extras": [{"type": "PATTERN", "value": "\\s"}],
        "name_roles": {
            "identifiers": ["identifier"],
            "uses": {"suffix": "suffix"},
            "guardedUses": ["suffix"],
            "bindings": [{"rule": "definition", "field": "name", "role": "suffix"}]
        },
        "rules": {
            "source_file": {"type": "SEQ", "members": [
                {"type": "CHOICE", "members": [{"type": "SYMBOL", "name": "definition"}, {"type": "BLANK"}]},
                {"type": "CHOICE", "members": [
                    {"type": "REPEAT1", "content": {"type": "STRING", "value": "*"}},
                    {"type": "SYMBOL", "name": "even"},
                    {"type": "SYMBOL", "name": "odd"}
                ]},
                {"type": "SYMBOL", "name": "suffix"},
                {"type": "STRING", "value": ";"}
            ]},
            "even": {"type": "CHOICE", "members": [
                {"type": "STRING", "value": "%"},
                {"type": "SEQ", "members": [{"type": "SYMBOL", "name": "odd"}, {"type": "STRING", "value": "+"}]}
            ]},
            "odd": {"type": "SEQ", "members": [
                {"type": "SYMBOL", "name": "even"},
                {"type": "STRING", "value": "-"}
            ]},
            "definition": {"type": "SEQ", "members": [
                {"type": "STRING", "value": "#"},
                {"type": "FIELD", "name": "name", "content": {"type": "SYMBOL", "name": "identifier"}}
            ]},
            "suffix": {"type": "SYMBOL", "name": "identifier"},
            "identifier": {"type": "PATTERN", "value": "[a-z]+"}
        }
    });
    for mut parser in parsers_for_grammar(&grammar.to_string()) {
        for prefix in ["*", "%"] {
            let input = format!("{prefix} x{};", "\n".repeat(100));
            let tree = parser
                .parse_with_options(
                    &mut |offset, _| &input.as_bytes()[offset..],
                    Some(ParseOptions::new().progress_callback(&mut |_| ControlFlow::Break(()))),
                )
                .expect("a rejected name must not cause repeated missing token insertions");
            assert!(tree.root_node().has_error());
            assert_eq!(tree.root_node().end_byte(), input.len());
        }
        for valid in ["#x ** x;", "#x %-+ x;"] {
            assert!(!parser.parse(valid).unwrap().root_node().has_error());
        }
    }
}

#[test]
fn test_recovery_does_not_repeat_zero_width_constructs() {
    // At the start of the second line, the scanner returns `<<` where a statement begins, but a word
    // there after a missing word. Inserting a missing word and then a missing newline returns to the
    // state before both, so the recovery must not insert them again at each later error.
    let mut parser = Parser::new();
    parser
        .set_language(&get_test_fixture_language("zero_width_recovery_cycle"))
        .unwrap();
    let mut count_progress_checks = |bracket_count: usize| {
        let input = format!("\"${{a$}}${{n{{a\n-t<<$({}-\"", "]".repeat(bracket_count));
        let mut progress_checks = 0;
        let tree = parser
            .parse_with_options(
                &mut |offset, _| &input.as_bytes()[offset..],
                Some(ParseOptions::new().progress_callback(&mut |_| {
                    progress_checks += 1;
                    ControlFlow::Continue(())
                })),
            )
            .unwrap();
        assert!(tree.root_node().has_error());
        assert_eq!(tree.root_node().end_byte(), input.len());
        progress_checks
    };
    let small = count_progress_checks(50);
    let large = count_progress_checks(200);
    assert!(large < small * 6, "small={small}, large={large}");
}

#[test]
fn test_recovery_does_not_depend_on_the_encoding() {
    let mut parser = Parser::new();
    parser.set_language(&get_language("javascript")).unwrap();
    let long_end = format!("class A class A[ async a \n . if\n{}", "\n".repeat(18_389));
    for source in ["( ) x ", ") ! . if ", &long_end] {
        let utf8 = parser.parse(source).unwrap();
        let utf16 = parser
            .parse_utf16_le(source.encode_utf16().map(u16::to_le).collect::<Vec<_>>())
            .unwrap();
        assert!(utf8.root_node().has_error());
        assert_eq!(utf8.root_node().to_sexp(), utf16.root_node().to_sexp());
    }
}

#[test]
fn test_repair_of_long_construct_after_earlier_error() {
    let table_start = "int ) ;\nint v = 1;\n";
    let source = format!(
        "{table_start}int t[] = {{(0{}}};\nint z = 1;\n",
        ",0".repeat(300)
    );
    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    let tree = parser.parse(&source).unwrap();
    let table = tree
        .root_node()
        .named_descendant_for_byte_range(table_start.len(), source.rfind("\nint z").unwrap())
        .unwrap();
    assert_eq!(table.kind(), "declaration");
}

fn assert_recovery_is_linear(language: &str, unit: &str, count: usize) {
    let mut parser = Parser::new();
    parser.set_language(&get_language(language)).unwrap();
    // At 15.625 ms per CPU clock tick, a 50 ms batch can finish after only two large parses.
    let window = Duration::from_millis(100);
    let mut parse = |source: &str| {
        let tree = parser.parse(source).unwrap();
        assert!(tree.root_node().has_error());
        assert_eq!(tree.root_node().end_byte(), source.len());
    };
    let short_input = unit.repeat(count);
    let long_input = unit.repeat(count * 4);
    let small = fastest_thread_time_per_run(window, || parse(&short_input));
    let mut large = Duration::MAX;
    for _ in 0..3 {
        large = large.min(thread_time_per_run(window, || parse(&long_input)));
        if large < small * 9 {
            return;
        }
    }
    panic!("{language} ({unit:?}): small={small:?}, large={large:?}");
}

#[test]
fn test_unterminated_tainted_delimited_tokens_linear_recovery() {
    let measure_fastest = |parser: &mut Parser, input: &[u8]| {
        fastest_thread_time_per_run(Duration::from_millis(50), || {
            let tree = parser.parse(input).unwrap();
            let root = tree.root_node();
            assert!(root.has_error());
            assert_eq!(root.end_byte(), input.len());
        })
    };

    for (lang, unit) in [
        ("c", &b"/*\xff "[..]),
        ("c", &b"/*\xff\nint x;\n"[..]),
        ("javascript", &b"/*\xff "[..]),
        (
            "javascript",
            &b"/*\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e\xf0\x9f\x98\x80 \xff "[..],
        ),
        ("javascript", &b"a /*\xff "[..]),
        ("javascript", &b"const x = 1\n/*\xff\n"[..]),
        ("javascript", &b"const x = 1\n/*a \n"[..]),
    ] {
        let mut parser = Parser::new();
        parser.set_language(&get_language(lang)).unwrap();

        let small = unit.repeat(400);
        let large = unit.repeat(3200);
        let _ = parser.parse(&small).unwrap();
        let t_small = measure_fastest(&mut parser, &small);
        let t_large = measure_fastest(&mut parser, &large);
        assert!(
            t_large < t_small * 18,
            "{lang} ({unit:?}): small={t_small:?}, large={t_large:?}"
        );

        let sample = unit.repeat(16);
        let sample_tree = parser.parse(&sample).unwrap();
        assert_tree_navigation_consistent(sample_tree.root_node());
    }

    let mut parser = Parser::new();
    parser.set_language(&get_language("c")).unwrap();
    let unterminated = b"/*\xff ".repeat(200);
    assert!(parser.parse(&unterminated).unwrap().root_node().has_error());

    // Reusing the same parser on a closed comment with the same prefix must not reuse stale dead-ends.
    let mut closed = unterminated.clone();
    closed.extend_from_slice(b"*/\nint after = 1;\n");
    let closed_tree = parser.parse(&closed).unwrap();
    let closed_root = closed_tree.root_node();
    assert!(closed_root.has_error());
    let mut cursor = closed_root.walk();
    let decl = closed_root
        .named_children(&mut cursor)
        .find(|n| n.kind() == "declaration")
        .unwrap_or_else(|| panic!("missing declaration in {}", closed_root.to_sexp()));
    assert!(!decl.has_error(), "{}", decl.to_sexp());

    let clean = format!("/*{}*/\nint clean_ok = 2;\n", "a".repeat(1024));
    let clean_tree = parser.parse(&clean).unwrap();
    assert!(!clean_tree.root_node().has_error());

    let mut js_parser = Parser::new();
    js_parser.set_language(&get_language("javascript")).unwrap();
    let js_unterminated = b"/*\xff ".repeat(200);
    assert!(
        js_parser
            .parse(&js_unterminated)
            .unwrap()
            .root_node()
            .has_error()
    );
    let js_closed = format!("const a = 1\n/*{}\n*/ const b = 2;\n", "x".repeat(512));
    let js_closed_tree = js_parser.parse(&js_closed).unwrap();
    assert!(
        !js_closed_tree.root_node().has_error(),
        "{}",
        js_closed_tree.root_node().to_sexp()
    );

    // Also exercise included_ranges (column tracking) with repeated unterminated tainted comments.
    let ranged = b"/*\xff\nint y;\n".repeat(120);
    parser
        .set_included_ranges(&[
            Range {
                start_byte: 0,
                end_byte: 440,
                start_point: Point::new(0, 0),
                end_point: Point::new(80, 0),
            },
            Range {
                start_byte: 550,
                end_byte: ranged.len(),
                start_point: Point::new(100, 0),
                end_point: Point::new(240, 0),
            },
        ])
        .unwrap();
    let ranged_tree = parser.parse(&ranged).unwrap();
    assert!(ranged_tree.root_node().has_error());
    assert_eq!(ranged_tree.root_node().end_byte(), ranged.len());
    assert_tree_navigation_consistent(ranged_tree.root_node());
}

#[test]
fn selected_input_preserves_original_node_locations() {
    use tree_sitter::SourceView;

    let mut parser = Parser::new();
    parser.set_language(&get_language("json")).unwrap();
    let source = "[1,\r\n🦀\u{85}discarded\r\u{2028}\r\n非表示42]";
    let end = source.find("42").unwrap();
    let view = SourceView::selected(source, std::iter::once(5..end).collect()).unwrap();
    let tree = parser.parse(&view).unwrap();
    let root = tree.root_node();
    assert!(!root.has_error());
    let number = root.named_descendant_for_byte_range(end, end + 2).unwrap();
    assert_eq!(number.kind(), "number");
    assert_eq!(number.start_position(), Point::new(2, "非表示".len()));
    let lines = view.line_index();
    assert_eq!(lines.point(number.start_byte()), Some(Point::new(5, 9)));
    assert_eq!(&view.source()[number.byte_range()], "42");
    assert_eq!(&view.source()[root.byte_range()], source);
    assert!(SourceView::selected(source, std::iter::once(6..end).collect()).is_err());
    assert_eq!(SourceView::written(source).excluded(), None);
    let selected = SourceView::selected(source, vec![]).unwrap();
    assert_eq!(selected.excluded(), Some([].as_slice()));
}

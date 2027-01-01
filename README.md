# WillBooster/tree-sitter

[![Test](https://github.com/WillBooster/tree-sitter/actions/workflows/test.yml/badge.svg)](https://github.com/WillBooster/tree-sitter/actions/workflows/test.yml)
[![Test rust](https://github.com/WillBooster/tree-sitter/actions/workflows/test-rust.yml/badge.svg)](https://github.com/WillBooster/tree-sitter/actions/workflows/test-rust.yml)
[![semantic-release](https://img.shields.io/badge/%20%20%F0%9F%93%A6%F0%9F%9A%80-semantic--release-e10079.svg)](https://github.com/semantic-release/semantic-release)
[![wbfy](https://img.shields.io/badge/wbfy-22.24.0-1e90ff.svg)](https://github.com/WillBooster/shared/tree/main/packages/wbfy)

This is a fork of [tree-sitter/tree-sitter](https://github.com/tree-sitter/tree-sitter). We are grateful to its authors and
contributors. This is not an official release of that project.

This fork provides the Tree-sitter parsing library for WillBooster's products in two forms, and fixes the bugs they run
into:

- the Rust crate [`willbooster-tree-sitter`](lib/binding_rust/README.md), used by code-gauge and ultra-uni, natively and
  compiled to Wasm;
- the npm package [`@willbooster/web-tree-sitter`](packages/web-tree-sitter/README.md), which runs in browsers and in Cloudflare
  Workers.

The CLI and the parser generator under `crates/` build the test fixtures and are not published as packages. The GitHub
Releases from v1.0.7 on carry the CLI as `tree-sitter-cli-<platform>.tar.gz` for `linux-x64`, `linux-arm64`,
`macos-arm64`, and `macos-x64`, so that the grammar repositories can generate their parsers with this generator and run
`tree-sitter fuzz` on this runtime without building it. A workflow attaches the archives after a release is published,
so the newest release lacks them for a while.

## Support Scope

This fork maintains only full parsing: valid input yields a correct tree, and invalid input yields `ERROR` or `MISSING`
nodes without crashing, hanging, or taking more than linear time. Incremental parsing, tree queries, syntax highlighting,
and symbol tagging are not supported. Node types, field names, and the trees that error recovery produces may change;
such changes are released as new major versions.

## Development setup

Install [mise](https://mise.jdx.dev/getting-started.html) and a C/C++ compiler. From a fresh checkout, run:

```sh
mise install
mise exec -- bun install --frozen-lockfile
mise exec -- bun run verify
```

Run `mise install` before activating the project environment: it installs the configured tools and trusts the repository configuration.

Keep the Rust version, components and targets in `mise.toml` and `rust-toolchain.toml` in sync. Jobs using rustup directly read the latter.

For the [web package](packages/web-tree-sitter/CONTRIBUTING.md), install the pinned Emscripten SDK or start Docker, then run `mise exec -- bun run --cwd packages/web-tree-sitter build:release`.

## Parser generation and tuning

The CLI generates language ABI `0x57420019`. The runtime accepts sparse parsers from `0x57420016` through
`0x57420019`. It rejects block tables and upstream parsers. The upper 16 bits (`0x5742`, "WB") identify the fork
and the lower 16 bits count its ABI revisions. To use the compact tables, regenerate the parser and scanner header
with this fork's CLI from the runtime release, then rebuild the native library or Wasm file.

The generator stores dense rows for terminals only. Sparse terminal and goto rows share lookahead bitsets and
use 64-bit bitmap ranks, per-nonterminal default gotos and differences from similar rows. Rows with the same
ordered symbol sets can reuse a full row and store only their own values. A reference to a full row within
32,767 words takes one 16-bit word. Longer references take three.

Reductions with a symbol below 1024, fewer than eight children, a production ID below 128 and zero dynamic
precedence fit in the action word unless they return from an extra. Other reductions share two-word records.
Flags select the action width, structured-extra returns and optional name-role profile. The runtime uses the
enclosing rule’s lexer to distinguish trailing separators from significant tokens such as a required newline.

Completed-token keyword lookup shares the packed keyword DFA table (`ts_keyword_lex_table`) with the keyword lexer. When no extra overlaps the beginning of a word token, completed tokens in a contiguous chunk are matched directly against `ts_keyword_lex_table`; otherwise, keyword recognition streams through the same DFA table to keep streaming and contiguous input consistent.

Keyword extraction applies to matching tokens regardless of their initial character, including digits and punctuation. If the declared `word` token includes punctuation that should instead separate raw operators or numbers, mark those lexical rules with `token.nonkeyword`.

Use `token.nonkeyword(rule)` when a token must match directly instead of being extracted as a keyword of the grammar's `word` token. For example, `seq(token.nonkeyword('if'), $.identifier)` can split `ifname` into `if` and `name`; an ordinary `'if'` remains subject to whole-word recognition. This is a lexical choice for that token and does not change the grammar's other keywords. Wrap the result in `alias` to rename its node. Use `token.nonkeyword(prec(2, 'if'))` to assign lexical precedence, or `token.nonkeyword(token.immediate(prec(2, 'if')))` to also prohibit preceding extras. Nested token wrappers preserve the ordinary `token` rules for lexical precedence and immediacy. JSON grammars use `{"type":"NONKEYWORD_TOKEN","content":...}`.

A reserved-word set must identify the same lexical declaration used in the rules. Ordinary and opted-out tokens with the same text are distinct. To reserve an opted-out token, define it once as a named rule, such as `raw_if: () => token.nonkeyword('if')`, and reference `$.raw_if` in both the set and the rule body. Matching inline `token.nonkeyword('if')` declarations also work; a plain `'if'` set entry does not identify that opted-out token. Reservation preserves its direct-matching behavior.

To record parse-action and lexer-entry frequencies, generate an unprofiled parser first. From the grammar directory:

```sh
tree-sitter generate
tree-sitter profile --output profile.json --corpus test/corpus
tree-sitter generate --profile profile.json
tree-sitter build
```

A profile applies only to the exact unprofiled generated source it was recorded from. Regenerate and record again after changing the grammar, generation options, or generator version. Pass `--disable-optimizations` to both generation and recording when using that generation mode. Corpus examples marked as skipped, excluded on this platform, or restricted to other languages are omitted. Language tags match the selected grammar's names in `tree-sitter.json`, including aliases sharing its path; without a matching configuration, they match the grammar name. Unknown tags produce warnings. Successful recording reports the examined corpus examples, recorded corpus/file counts, and parse-action total. Recording warns when no parse actions were captured. Empty and malformed inputs remain accepted for EOF, lexical, and recovery training, but zero-action profiles provide no frequency guidance for parse-state ordering.

`profile` accepts additional source files and repeated `--corpus` paths. Corpus, source, and output paths resolve relative to the process working directory, even when `--grammar-path` selects a different directory. For example, from a repository root with a grammar in `typescript/` and shared examples in `test/corpus/`:

```sh
tree-sitter generate typescript/grammar.js
tree-sitter profile --grammar-path typescript --output profile.json --corpus test/corpus
tree-sitter generate typescript/grammar.js --profile profile.json
```

For the sparse format, a nonempty action profile lets the generator use smaller row encodings outside the states accounting for 99% of visits. Dense states and rows shared with frequently visited states retain their lookup encoding. When shared blocks take fewer words overall, the generator uses them for all terminals outside the dense prefix and for all nonterminal gotos.

Use `tree-sitter generate --profile profile.json --max-dense-states 16` to compare dense-row limits with the same training data. The limit applies to that build and includes the two mandatory dense states.

Compare parsing on held-out valid and malformed inputs before choosing the profile-guided layout. The [parser_study example](crates/cli/examples/parser_study.rs) measures parsing time and reports tree hashes and error status:

```sh
cargo run --release -p tree-sitter-cli --features wasm --example parser_study -- native <language> <src-directory> <input>...
cargo run --release -p tree-sitter-cli --features wasm --example parser_study -- wasm <language> <wasm-file> <input>...
```

For an input with suspected ambiguity, pass `--ambiguities` before the backend to trace one full parse per file. The JSON output gives the longest byte span observed across successive steps with multiple stack versions. During those steps, the ranking counts each ordinary reduction attempt logged by the parser, including attempts it later rejects. Recovery paths contribute to the version count, but recovery reductions performed without a log event do not enter the ranking. Interleaved splits and merges can contribute to the same span. Inspect the reported range in the source before changing the grammar. Run the ordinary timing command separately because tracing changes the cost of parsing.

Add `--profile <output.json>` before `native` or `wasm` to record frequencies from these inputs. Recording requires an unprofiled parser. Native recording reads `<src-directory>/parser.c`; Wasm recording reads `src/parser.c` in the module's directory, which must contain the exact unprofiled source used to build that module.

`build --optimization` selects `2`, `3`, `s`, or `z` for native or Wasm builds. The defaults are native `2` and Wasm `z`. Compare build time, artifact size, and parsing time for the target compiler and runtime.

### Runtime compiler profile

The bundled compiler profile (`lib/binding_rust/native-pgo.proftext`) is separate from grammar-generation profiles. The
native build and the release build of `@willbooster/web-tree-sitter` both use it.
The current profile was trained with 1,152 inputs across 32 WillBooster grammar variants. The training parses each
input as UTF-8 and UTF-16LE, valid and damaged, and walks its trees. Use a representative mix
of production code and keep a separate evaluation set when refreshing the profile. Clang ignores the profile of every
function whose control flow has changed since the training, so refresh the profile after runtime changes.

Run `script/train-native-pgo <manifest.json>` with Clang and its matching `llvm-profdata` (set `LLVM_PROFDATA` to
the executable if needed). The manifest is a JSON array of entries with paths relative to the current directory:

```json
[
  {
    "language": "cpp",
    "grammar": "../tree-sitter-cpp",
    "inputs": ["../tree-sitter-cpp/examples/fmt/src/format.cc"]
  }
]
```

Use the generated parser's language symbol suffix for `language`. Include several grammar variants and files in a
real training manifest, then compare `TREE_SITTER_NATIVE_PGO=1` and `TREE_SITTER_NATIVE_PGO=0` release builds, and the
size of `web-tree-sitter.wasm`.

## Scoped name roles

A grammar can prefer an interpretation of an ambiguous identifier using a binding that appears earlier in the source. For example, the same tokens can denote a declaration when a name refers to a type and a call when it refers to a value.

```js
nameRoles: {
  identifiers: ['identifier'],
  uses: {type: 'type_use', value: 'value_use'},
  bindings: [
    {rule: 'type_declarator', role: 'type', field: 'name'},
    {rule: 'value_declarator', role: 'value', field: 'declarator*'},
    {rule: 'macro_definition', field: 'name'},
  ],
  scopes: [{open: '{', close: '}'}],
},
```

Declare the profile on each grammar that uses it. Role names belong to the grammar. Bindings, use rules, scope owners and rule-only contexts refer to original grammar rules before aliases are applied, so distinct reductions may publish the same node type. Use an array to assign several grammar rules to one role. The `identifiers` list uses the published leaf names, including aliases on individual occurrences of a token. A use rule that reduces a single identifier consults its visible binding, including when the competing parses split earlier. Only configured use rules whose leading leaf is published as an identifier consult its binding. A literal interpretation can win over an identifier use that contradicts a known binding. When neither interpretation consults a role, grammar precedence decides. For an ordinary use with a suffix, a single parse-table entry must offer distinct roles for the same number of grammar symbols, starting with the same identifier leaf. For example, a template name and its argument list can reduce together on both paths. When the visible role matches neither of two such reductions, each contradicts it. An earlier bare-identifier path can then win, as when a local integer hides a template name in a comparison. The parser selects the tree with the lowest syntax error cost, then the fewest contradictions of known roles. At equal cost, it prefers the locally higher-precedence interpretation of a captured parameter declaration over an interpretation that omits its binding. Remaining ties use total dynamic precedence. An unknown spelling normally leaves the choice to grammar precedence. List a use rule in `requiredUses` when its interpretation depends on positive evidence, such as a macro return type containing a visible typedef. Every production of a required use must start with a direct identifier token after inlining. A missing or different binding then counts as a contradiction for that use.

Use `guardedUses` for an interpretation that can exist only when the identifier has a matching visible binding. Each production of a guarded rule must consist of a single identifier token after inlining. For example, a grammar can attach a call as a declaration attribute only when its name has the file role assigned to literal attribute macros. Keep the ordinary parse action in the generated table wherever an unknown name needs a fallback. Give competing actions equal static precedence. Remove any associativity that resolves the shift/reduce conflict during generation. Declare the remaining conflict, for example `conflicts: $ => [[$.qualifier, $.ordinary]]` when the qualifier reduction competes with a shift in the ordinary rule. Higher static precedence can remove the fallback during generation. A matching binding admits the guarded interpretation. To prefer it when both parses otherwise tie, give the completed guarded alternative a higher dynamic precedence with `prec.dynamic`.

Use `fileRoles` for names whose lifetime spans the whole file, such as preprocessor macros. Those roles share an independent namespace. A macro and a block-scoped type can therefore have the same spelling. Bind a file role with the usual `role` and `field`. To clear that file binding on a directive such as `#undef`, specify `fileScope: true` and the identifier field. A later definition can bind the spelling again. Conditional alternatives retain the file roles on which all possible branches agree. To retain a common interpretation when branches bind different roles, declare a group such as `fileRoleGroups: { callable: ['alias', 'functionMacro'] }`. Declare the group name and its members in `fileRoles` and give each a use rule. A name keeps its exact role when all branches agree. Different roles in the same group yield the group role. A branch without a binding prevents either interpretation from surviving the join.

On a reduction, the parser applies the structural scope event, then the parameter handoff, then the name binding. Each rule can declare one action of each kind. This lets a function combine its completed parameters with its own name for a recursive call. A reduction captures parameters, publishes them to a body or binds a new name only when it has no syntax errors and an actual lookahead. A hypothetical recovery reduction can close a matching scope. To make a name visible in its initializer, put the binding on a declarator rule that finishes before the initializer begins. Use `onlyWhenBound: true` on an early declaration prefix that can shadow a known name. When all alternatives bind the spelling but disagree on its role, an early declaration can still shadow it. The completed declaration can establish new names. Give each declarator its own binding reduction, including each item in a comma-separated declaration. Its field must identify one structural child assigned directly by the grammar. This can be a grammar-private wrapper when its next edge is also explicitly labeled. A field such as `name` selects that child once. A suffix such as `declarator*` follows the same unique direct field on each pointer, array or function declarator until it reaches the identifier. A hidden grouping rule can contain any number of independently binding items. Only complete, single-line identifier leaves in the included source ranges supply names. Keys use the token’s exact spelling in the input encoding.

A scope with `close` starts on every occurrence of its opening token and ends on its closing token or rule. List multiple closing rules when constructs sharing an opener finish on different productions, such as function declarations, literals and types. A close name must identify exactly one of those two kinds. Use `owner` instead of `close` when the parsing context identifies which occurrences of a shared opener begin a particular grammar rule. Set it to the original name of an ordinary grammar rule. Every production of the owner must start directly with one of its configured opening tokens. A published opener name may cover multiple lexical variants. Only variants that start the owner enter its scope. In a state where the owner can start, a shift of that token must belong to that owner alone. Give a braced alternative its own rule when an enclosing rule also accepts unbraced statements. For example, `{open: 'while', owner: 'while_statement'}` opens where a while statement can start and closes when that statement reduces. The trailing `while` of a do-while statement leaves the enclosing scope intact. Each token or completed rule can have one structural scope event across the grammar. Nested scopes that end together can close on distinct inner and outer rules. To switch between sibling scopes at `else`, close the preceding scope on its completed grammar rule and open the next scope on the `else` token. For a flat pipe-delimited parameter list, `{open: '|', owner: 'parameters'}` selects its opening pipe and closes the completed list. When a nested fence is written `| do … |`, use `do` as its opening token and close on the block rule. A binding with `nextScope` applies to the next significant token only when that token opens the named scope. Extras preserve the caller’s bindings and pending destination. A grammar rule shared by ordinary syntax and a parsed extra contributes roles only in its ordinary occurrence. Declare a directive that affects later names as ordinary grammar syntax. A scope with `nextScope` transfers its own bindings on closure. The matching opener applies them over the bindings then visible in its enclosing scope. For example, a parameter-list scope can pass its declarations into a function body. The opening token named by `nextScope` must identify a single destination scope. Give owner-specific lexical variants distinct token names when a transfer must select between them. For a direct transfer, `nextScopeIn` selects the grammar contexts at the opening token. With `nextScopeAt`, competing contexts can collect bindings at the same opener. Only a completed source rule listed in `nextScopeIn` can publish them through its owner. Set `nextScopeAt` when a completed declarator owns the transfer. Its `rule` and `scopeField` identify the concrete parameter list retained in the tree. Use a list of original rules when several declarator productions can own it. Choose a source rule that completes with the list’s closing delimiter and place any trailing annotation in the owning declarator. Its `innerField` follows directly labeled declarator children so a nested owning function keeps its own parameter scope. This also lets a suffix attribute finish before a function body consumes the pending scope. Use `transparentIn` for delimited constructs whose bindings belong to the enclosing scope. Rules in `transparentIn` and `nextScopeIn` must begin directly with a configured opening token. Transparent contexts and direct parameter transfers must be distinguishable at that shift. A transfer qualified by `nextScopeAt` instead uses the exported parameter list selected in the tree.

For conditional alternatives, set `open` to the opening tokens, `reset` to the tokens introducing another conditional branch, and `otherwise` to the unconditional branch tokens. The enclosing scope retains facts common to every possible branch, including the implicit empty branch when there is no unconditional branch. A block-scoped binding without a role masks its spelling from that location to the end of the input, including after a later ordinary declaration. For example, a function-like macro still expands on invocation after a typedef of the same name. Only a binding that establishes a role can specify `nextScope`.

An explicit grammar precedence can select between two completed constituents with the same role cost. In an exact merge, a local advantage in role cost alone cannot settle a declaration that changes later name resolution. Clean paths must agree on where a scope opened, which bindings are visible, which bindings the scope collected and where it will transfer them. This includes a transfer waiting for its destination to open. Under stack pressure, the parser can settle some parameter choices earlier, as described below.

## Ambiguous parse limits

While collecting parameters for a `nextScopeAt` transfer, the parser can compact competing paths to stay within the stack budget. Paths normally must agree on the parameters that shadow names visible outside the open parameter lists. For two readings of the same parameter that differ only in which name it binds, a new name with no role or grammar penalty can beat a shadowing name with negative grammar precedence. For example, when `HANDLE` is a known type in `IN HANDLE a`, this can favor the parameter `a`. The parent scope must be identical. In a nested callback, this gives each reading of the outer parameters the same set of names to check. The outer lists themselves must keep matching bindings during that comparison. Unless an explicit grammar precedence already selects a completed constituent, each path must also have a single predecessor and the two predecessors must be able to merge. This keeps competing readings of an unfinished parameter separate when they require different continuations. The parser can prefer a path that adds bindings while retaining all bindings from the other with the same roles. A parameter such as `IN dev_t` can also be an annotation followed by an unnamed type. When the leading identifier has a file binding, an unnamed interpretation with positive grammar precedence and no role mismatch can win over the extra name. The two declarations must end at the same byte, differ only by that name and favor the unnamed declaration by its own rank. The parser records a possible conflict when the grammar can use a parameter name in a different ordinary role and the name has no known outer role. It checks the identifier itself, so a qualifier before it does not hide the conflict. A competing file role rules out the check at that site. A competing reduction in the same parameter list can justify rechecking the list from the start. Otherwise, when another path lacks that binding, the parser keeps apart readings that disagree about that name. It can still compact paths that differ only on other parameters. A nested use protects the remaining readings only. For example, when a header supplies both `IN` and `dev_t`, a callback taking `dev_t x, dev_t y` cannot recover a discarded reading of `IN dev_t` in the outer list. The parser can then treat `x` and `y` as unnamed types. The nearest parameter binding takes precedence. Only a capture of that name in the accepted tree triggers another pass. This excludes loop headers and competing readings that mistook a type for a name. The additional pass keeps distinct parameter bindings apart in the recorded lists. For example, `dev_t x` can establish that `dev_t` was a type in `IN dev_t`. Both passes count toward the parse operation limit.

A binding with negative grammar precedence cannot settle a choice against a path with no recorded parameter name, or against a different name with negative precedence at the same end byte. When neither set includes the other, the parser can settle only one differing name on each side. The most recent bindings must end at the same byte. When those bindings account for the difference, the parser can prefer the better-ranked declaration if at least one declaration has no role mismatch and nonnegative grammar precedence. Otherwise only a tie between the paths permits compaction, keeping the earlier path.

Binding a parameter twice in one `nextScopeAt` list adds a role mismatch when the name shadows a different known role. A repeated spelling alone can come from a wrapper macro such as `UNUSED(x)`. The parser does not expand macros. Two uses of the same macro in one list can parse differently, for example as a function declarator and as an annotation followed by a parenthesized declarator. A macro argument that shadows a type can also affect how other parameters are read. When two completed readings have the same rank and differ only in the parameter bindings waiting for transfer, the parser prefers the one with more definite bindings. This tie-break keeps the other reading available as a fallback.

The runtime keeps six ranked stack versions and can retain additional active versions with distinct LR states, lexical contexts, or name-role contexts. The lexical context includes the external scanner snapshot, whether the previous token ended in an extra, and the enclosing structured extra. Grammars that probe the caller’s lexer at the end of an extra keep its LR state. Other grammars share one context inside extras. Reducing an extra restores the enclosing context from the graph predecessor. For each LR state the number of additional representatives is bounded by the grammar’s state count. Within one LR state and lexical context, versions with no error cost or pending recovery can retain distinct name-role histories. The allowance is the configured version count plus four, with up to the same number of additional representatives for distinct binding environments. When two clean interpretations reach the same function body and differ by a single captured parameter, they can share a stack while retaining both declarators. A use of that name can then select the parameter or the enclosing binding. The parser applies that choice to the declarator when it reduces the function. A later token can require a history that exceeded these bounds. During recovery, viable versions compete on error cost within their LR state and lexical context. Unconfirmed missing tokens and the error state remain subject to the ordinary budget.

Reductions allow four temporary overflow versions and account for halted versions separately. At a shared stack node, the first eight predecessor links can represent any states. Additional links retain distinct predecessor continuations. Each continuation records the LR state, the saved structured-extra context and whether the predecessor follows an extra. Reduction traversal can visit those continuations beyond its ordinary allowance of 64 paths, and compact reductions retain the best candidate for each continuation. During stack condensation, the runtime first tries to merge alternatives in the same syntax and scanner state when their scope boundaries, transfer destinations and transferred bindings agree. An open scope retains the identity of its incoming bindings until it closes. The merged stack keeps the name facts shared by those alternatives. When that budget discards or halts a version, the parser logger emits `version_limit` with the operation, version index, and configured limit. Messages also report the overflow allowance and halted-version count. Use `tree-sitter parse --debug=normal` or the parser logger API to inspect these messages. A limit message identifies lost alternatives; it does not prove that the input is invalid or that the discarded alternative would succeed.

Source builds can set `TREE_SITTER_MAX_VERSION_COUNT` when compiling the runtime. For example, to rebuild the CLI with a budget of 64:

```sh
CFLAGS=-DTREE_SITTER_MAX_VERSION_COUNT=64 cargo build --release -p tree-sitter-cli
```

The value must be a positive C integer constant expression that leaves room for four overflow versions in an unsigned count; invalid values fail compilation. This define applies to the runtime, not generated grammar code. Published binaries and packages retain the default budget and require a runtime rebuild to change it. Raising the budget can preserve a valid interpretation of heavily ambiguous code, but increases memory use and parsing time, and does not remove other traversal limits or guarantee an error-free parse. Compare representative valid and malformed inputs before choosing a larger budget.

## External block comments

For a non-nesting block comment with a literal `*/` terminator, consume the opening `/*` and call
`lexer->scan_block_comment(lexer, recovery_stops)`. A closing delimiter always wins, even across lines.
The lexer consumes it and returns `TSBlockCommentClosed` or `TSBlockCommentClosedWithNul` if the body
contained a NUL. Scanners with nesting, escapes or line splicing must implement their own search.

If no terminator exists, the call returns `TSBlockCommentUnterminated` and stops **before** the first selected
line break or at EOF. Return a token spanning the opener to report an error immediately, including when the grammar
also accepts `/` as an operator. A scanner can instead decline the token to allow other rules to match inside the
unfinished comment. Looking ahead beyond a marked token end does not turn that earlier token into an error.

```c
TSBlockCommentResult result = lexer->scan_block_comment(lexer, TSCommentStopLF | TSCommentStopCR);
lexer->result_symbol = result == TSBlockCommentClosedWithNul ? INVALID_COMMENT : COMMENT;
return true;
```

Combine `TSCommentStopLF`, `TSCommentStopCR`, `TSCommentStopVT`, `TSCommentStopFF`, `TSCommentStopNEL`,
`TSCommentStopLS` and `TSCommentStopPS` to select line breaks. Zero selects EOF alone. The parser remembers
the suffix without a terminator for this input and caches recovery spans separately for each selection.

## External scanner positions

Use `TSLexerPosition` with `get_position` or `get_mark_end` when a scanner inspects absolute byte offsets, rows, or
columns.

For speculative lookahead that restores token boundaries, capture a `TSLexerCheckpoint` with `get_checkpoint` or
`get_mark_end_checkpoint`, then pass it to `mark_start` or `mark_end_at`. Their contents are opaque and valid only for
boundary restoration within the capturing lex invocation; do not inspect them or serialize them as scanner state.

## External scanner units

A scanner that passes over long stretches of input can read them without a call per character.
`lexer->peek_units(lexer, &count, &size)` returns the input from the lookahead on as code units of `size` bytes (1 for
UTF-8, 2 for UTF-16) in the host's byte order, and `lexer->advance_units(lexer, n, line_feeds, tail)` consumes the first
`n` of those `count` units, each of which must be an ASCII character; `line_feeds` is the number of `\n` among them and
`tail` the number of units after the last `\n`, which is not read when there is none. The address of the units may be
unaligned, so read a 2-byte unit with `memcpy`. The units and `count` are valid only within the current scan. Read or
copy any units you need before calling `advance`, `advance_units`, `scan_block_comment`, `get_column` or
`get_display_column`. Each can invalidate the view, so peek again afterward.

`count` only bounds the view: the scanner checks that each unit it consumes is ASCII. It leaves out the last code unit
of a chunk and of an included range, and it is 0 wherever the lexer cannot hand out units, so a scanner keeps its path
that reads `lexer->lookahead` and calls `advance`: at that last unit, in an encoding other than UTF-8 and UTF-16 in the
host's byte order, or while a logger is set. For a Wasm grammar loaded by the native library, each peek copies up to
1,024 bytes into the scanner's serialization buffer. Longer runs require another peek after advancing.

## External scanner columns

External scanners can call `lexer->get_display_column(lexer, tab_width)` to obtain the zero-based display column,
including tabs inside previously lexed tokens. An initial BOM is an encoding marker of width zero. Every other Unicode scalar occupies one column; tabs advance to the next
multiple of `tab_width` (zero means one), and LF, CR, and form feed reset the column. Columns saturate at `UINT32_MAX`.
Only included source ranges contribute: columns accumulate across gaps on the same row and reset when the next
included range starts on a different row. The call preserves the lexer position, lookahead, and token boundaries;
`get_column` retains its existing scalar-column behavior.

## Restricted rules with canonical supertypes

This fork supports aliasing one declared supertype to another while keeping both hidden in the syntax tree, so that a
restricted grammar context needs no visible wrapper node.

Declare both rules in `supertypes`, use the same named alias at every reference to the restricted rule, and leave the
canonical supertype unaliased. Reference the canonical rule as a symbol in a reachable production, as `$.expression`
in the general branch below does. A rule named only as an alias target is removed as unused, leaving an ordinary visible
alias instead of a transparent supertype. The generated node schema combines the retained supertypes under the canonical
name. Concrete-node aliases and inconsistent aliases still cannot reuse a canonical supertype's name.

```js
supertypes: $ => [$.expression, $._restricted_expression],
rules: {
  source_file: $ => choice(
    seq('general', $.expression),
    seq('restricted', alias($._restricted_expression, $.expression)),
  ),
  expression: $ => choice($.identifier, $.number),
  _restricted_expression: $ => $.identifier,
  identifier: () => /[a-z]+/,
  number: () => /[0-9]+/,
},
```

## Links

- [Tree-sitter documentation](https://tree-sitter.github.io) (upstream)
- [Rust binding](lib/binding_rust/README.md)
- [Wasm binding](packages/web-tree-sitter/README.md)

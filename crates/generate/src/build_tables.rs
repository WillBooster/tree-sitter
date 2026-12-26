mod build_lex_table;
mod build_parse_table;
mod coincident_tokens;
mod equivalent_states;
mod item;
mod item_set_builder;
mod minimize_parse_table;
mod reserved_word_fallback;
mod token_conflicts;

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use build_parse_table::BuildTableResult;
pub use build_parse_table::ParseTableBuilderError;
use log::{debug, info};
use rustc_hash::FxHashMap;
#[cfg(feature = "load")]
use rustc_hash::FxHashSet;

use self::{
    build_lex_table::build_lex_table,
    build_parse_table::{ParseStateInfo, build_parse_table},
    coincident_tokens::CoincidentTokenIndex,
    item::ItemKeyMap,
    item_set_builder::ParseItemSetBuilder,
    minimize_parse_table::{KeywordMergeConstraints, minimize_parse_table},
    reserved_word_fallback::ReservedWordFallback,
    token_conflicts::TokenConflictMap,
};
use crate::{
    Diagnostic, OptLevel,
    grammars::{InlinedProductionMap, LexicalGrammar, SyntaxGrammar},
    name_roles::NameRoles,
    node_types::VariableInfo,
    rules::{AliasMap, Symbol, SymbolType, TokenSet},
    strpool::StrPool,
    tables::{ActionListId, LexTable, ParseAction, ParseTable},
};

pub struct Tables {
    #[cfg(feature = "load")]
    pub surviving_productions: FxHashSet<u32>,
    pub parse_table: ParseTable,
    pub main_lex_table: LexTable,
    pub keyword_lex_table: LexTable,
}

#[derive(Clone, Copy, Default)]
#[expect(clippy::struct_field_names)]
struct SymbolIndexer {
    external_count: u32,
    terminal_count: u32,
    non_terminal_count: u32,
}

impl SymbolIndexer {
    const fn new(syntax_grammar: &SyntaxGrammar, lexical_grammar: &LexicalGrammar) -> Self {
        Self {
            external_count: syntax_grammar.external_tokens.len() as u32,
            terminal_count: lexical_grammar.variables.len() as u32,
            non_terminal_count: syntax_grammar.variables.len() as u32,
        }
    }

    #[inline]
    const fn index(self, symbol: Symbol) -> usize {
        let position = match symbol.kind {
            SymbolType::External => symbol.index,
            SymbolType::End => self.external_count,
            SymbolType::EndOfNonTerminalExtra => self.external_count + 1,
            SymbolType::Terminal => self.external_count + 2 + symbol.index,
            SymbolType::NonTerminal => self.token_count() + symbol.index,
        };
        position as usize
    }

    #[inline]
    const fn symbol(self, index: usize) -> Symbol {
        let position = index as u32;
        if position < self.external_count {
            Symbol::external(index)
        } else if position == self.external_count {
            Symbol::end()
        } else if position == self.external_count + 1 {
            Symbol::end_of_nonterminal_extra()
        } else if position < self.token_count() {
            Symbol::terminal((position - self.external_count - 2) as usize)
        } else {
            Symbol::non_terminal((position - self.token_count()) as usize)
        }
    }

    const fn token_count(self) -> u32 {
        self.external_count + 2 + self.terminal_count
    }

    const fn symbol_count(self) -> u32 {
        self.token_count() + self.non_terminal_count
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "all parameters are required for table building"
)]
// code-gauge-allow functionParameterCount -- table builder entry point takes separated grammar components
// code-gauge-allow functionNcss -- prepares the parse table and applies the same keyword classification to its lexer
pub fn build_tables(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    simple_aliases: &AliasMap,
    variable_info: &[VariableInfo],
    inlines: &InlinedProductionMap,
    str_pool: &StrPool,
    name_roles: Option<&NameRoles>,
    report_symbol_name: Option<&str>,
    optimizations: OptLevel,
    diagnostics: &mut Vec<Diagnostic>,
) -> BuildTableResult<Tables> {
    let item_key_map = ItemKeyMap::new(syntax_grammar, str_pool);
    let item_set_builder =
        ParseItemSetBuilder::new(syntax_grammar, lexical_grammar, inlines, &item_key_map);
    let following_tokens = get_following_tokens(syntax_grammar, lexical_grammar, &item_set_builder);
    let extra_starts: TokenSet = syntax_grammar
        .extra_symbols
        .iter()
        .flat_map(|&extra| item_set_builder.first_set(extra).iter())
        .collect();
    let (mut parse_table, parse_state_info) = build_parse_table(
        syntax_grammar,
        lexical_grammar,
        item_set_builder,
        variable_info,
        str_pool,
        diagnostics,
    )?;
    let token_conflict_map = TokenConflictMap::new(
        lexical_grammar,
        following_tokens,
        syntax_grammar.word_token.and_then(Symbol::terminal_index),
    );
    let coincident_token_index =
        CoincidentTokenIndex::new(&parse_table, lexical_grammar, syntax_grammar.word_token);
    let (keywords, unsafe_keyword_pairs, immediate_keywords) = identify_keywords(
        syntax_grammar,
        lexical_grammar,
        syntax_grammar.word_token,
        &token_conflict_map,
        &coincident_token_index,
        str_pool,
    );
    // Recovery must account for tokens whose replacement by the word token varies by lexer state.
    let mut conflict_free_keywords = keywords.clone();
    for (keyword, _) in &unsafe_keyword_pairs {
        conflict_free_keywords.remove(*keyword);
    }
    populate_error_state(
        &mut parse_table,
        syntax_grammar,
        lexical_grammar,
        &coincident_token_index,
        &token_conflict_map,
        &conflict_free_keywords,
        str_pool,
    );
    populate_used_symbols(&mut parse_table, syntax_grammar, lexical_grammar);
    let always_substituted_keywords = if syntax_grammar.word_token.is_some_and(|word| {
        word.is_terminal() && !lexical_grammar.variables[word.index as usize].is_immediate
    }) && !unsafe_keyword_pairs
        .iter()
        .any(|&(_, other)| lexical_grammar.variables[other.index as usize].is_nonkeyword)
    {
        for keyword in immediate_keywords.iter().chain(
            unbounded_keywords(
                syntax_grammar,
                lexical_grammar,
                &keywords,
                &token_conflict_map,
            )
            .iter(),
        ) {
            conflict_free_keywords.remove(keyword);
        }
        conflict_free_keywords
    } else {
        TokenSet::new()
    };
    let fallback = if optimizations.contains(OptLevel::MergeStates) && immediate_keywords.is_empty()
    {
        ReservedWordFallback::new(
            syntax_grammar,
            lexical_grammar,
            &parse_table,
            &keywords,
            &extra_starts,
            &token_conflict_map,
        )
    } else {
        None
    };
    let keyword_constraints = KeywordMergeConstraints {
        raw_keyword_pairs: &unsafe_keyword_pairs,
        fallback_exclusions: fallback.as_ref().map(|f| &f.excluded),
        always_substituted: always_substituted_keywords,
        substituted_keywords: &keywords,
        context_dependent: unsafe_keyword_pairs
            .iter()
            .map(|&(keyword, _)| keyword)
            .chain(immediate_keywords.iter())
            .collect(),
    };
    minimize_parse_table(
        &mut parse_table,
        syntax_grammar,
        lexical_grammar,
        simple_aliases,
        &token_conflict_map,
        &keyword_constraints,
        str_pool,
        name_roles,
        optimizations,
    );
    let lex_tables = build_lex_table(
        &mut parse_table,
        syntax_grammar,
        lexical_grammar,
        &keywords,
        &coincident_token_index,
        &token_conflict_map,
        &unsafe_keyword_pairs,
        &immediate_keywords,
        fallback.as_ref(),
        str_pool,
    );
    populate_external_lex_states(&mut parse_table, syntax_grammar, lexical_grammar);
    mark_fragile_tokens(&mut parse_table, &token_conflict_map);
    parse_table
        .action_lists
        .canonicalize(&mut parse_table.states);

    if let Some(profile) = name_roles {
        validate_scope_owner_shifts(
            profile,
            syntax_grammar,
            &parse_table,
            &parse_state_info,
            str_pool,
        )?;
    }
    let report_ids =
        report_symbol_name.map(|_| parse_table.states.iter().map(|s| s.id).collect::<Vec<_>>());
    let classes = optimizations
        .contains(OptLevel::MergeStates)
        .then(|| equivalent_states::merge_equivalent_states(&mut parse_table));
    if let Some((name, original_ids)) = report_symbol_name.zip(report_ids) {
        let mut states: Vec<_> = parse_table
            .states
            .iter()
            .map(|s| ReportedState {
                core_id: s.core_id,
                item_sets: Vec::new(),
            })
            .collect();
        for (i, id) in original_ids.into_iter().enumerate() {
            let index = classes.as_ref().map_or(i, |classes| classes[i] as usize);
            states[index].item_sets.push(id);
        }
        report_state_info(
            syntax_grammar,
            lexical_grammar,
            &states,
            &parse_state_info,
            str_pool,
            name,
        );
    }

    if parse_table.states.len() > u16::MAX as usize {
        Err(ParseTableBuilderError::StateCount(parse_table.states.len()))?;
    }

    Ok(Tables {
        #[cfg(feature = "load")]
        surviving_productions: parse_state_info.surviving_productions,
        parse_table,
        main_lex_table: lex_tables.main_lex_table,
        keyword_lex_table: lex_tables.keyword_lex_table,
    })
}

/// The keywords that some lexer states can match even where a longer word continues, because of
/// another token that a merge can add to the state: a reserved one with the same spelling, or an
/// overlapping one that opted out of being a keyword.
fn unbounded_keywords(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    keywords: &TokenSet,
    conflicts: &TokenConflictMap,
) -> TokenSet {
    let is_reserved = |token| {
        let sets = &syntax_grammar.reserved_word_sets;
        sets.iter().any(|set| set.contains(token))
    };
    let others = lexical_grammar
        .variables
        .iter()
        .enumerate()
        .filter_map(|(index, variable)| {
            let token = Symbol::terminal(index);
            let is_other = !keywords.contains(token) && syntax_grammar.word_token != Some(token);
            (is_other && (variable.is_nonkeyword || is_reserved(token)))
                .then_some((index, variable.is_nonkeyword))
        })
        .collect::<Vec<_>>();
    keywords
        .iter()
        .filter(|keyword| {
            let keyword = keyword.index as usize;
            others.iter().any(|&(other, is_nonkeyword)| {
                conflicts.does_match_same_string(keyword, other)
                    || conflicts.does_match_same_string(other, keyword)
                    || (is_nonkeyword
                        && (conflicts.does_overlap(keyword, other)
                            || conflicts.does_overlap(other, keyword)))
            })
        })
        .collect()
}

#[cfg(feature = "load")]
pub fn surviving_productions(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    variable_info: &[VariableInfo],
    inlines: &InlinedProductionMap,
    str_pool: &StrPool,
    diagnostics: &mut Vec<Diagnostic>,
) -> BuildTableResult<FxHashSet<u32>> {
    let item_key_map = ItemKeyMap::new(syntax_grammar, str_pool);
    let item_set_builder =
        ParseItemSetBuilder::new(syntax_grammar, lexical_grammar, inlines, &item_key_map);
    let (_, state_info) = build_parse_table(
        syntax_grammar,
        lexical_grammar,
        item_set_builder,
        variable_info,
        str_pool,
        diagnostics,
    )?;
    Ok(state_info.surviving_productions)
}

fn validate_scope_owner_shifts(
    profile: &NameRoles,
    grammar: &SyntaxGrammar,
    table: &ParseTable,
    info: &ParseStateInfo,
    strings: &StrPool,
) -> BuildTableResult<()> {
    let mut ordinary = vec![false; table.states.len()];
    let mut pending = vec![1];
    while let Some(index) = pending.pop() {
        if !std::mem::replace(&mut ordinary[index], true) {
            pending.extend(
                table.states[index]
                    .referenced_states(&table.action_lists, false)
                    .map(|id| id as usize),
            );
        }
    }
    for (names, requires_exclusive_shift) in profile.shift_contexts() {
        let rules_by_opener =
            scope_context_openers(grammar, strings, names, requires_exclusive_shift)?;
        for (token, rules) in rules_by_opener {
            if let Some(other) = competing_opener_rule(table, info, &ordinary, &rules, token) {
                let name = grammar
                    .variables
                    .get(other as usize)
                    .map_or("another production", |v| strings.resolve(v.name));
                return Err(ParseTableBuilderError::AmbiguousScopeOpener {
                    context: names.join(", "),
                    other: name.into(),
                });
            }
        }
    }
    Ok(())
}

fn scope_context_openers(
    grammar: &SyntaxGrammar,
    strings: &StrPool,
    names: &[String],
    requires_exclusive_shift: bool,
) -> BuildTableResult<BTreeMap<Symbol, BTreeSet<Symbol>>> {
    let mut rules_by_opener = BTreeMap::<Symbol, BTreeSet<Symbol>>::new();
    for (index, variable) in grammar.variables.iter().enumerate() {
        let name = strings.resolve(variable.name);
        if !names.iter().any(|rule| rule == name) {
            continue;
        }
        let rule = Symbol::non_terminal(index);
        if grammar.extra_symbols.contains(&rule) {
            return Err(ParseTableBuilderError::ExtraScopeContext(name.into()));
        }
        if requires_exclusive_shift {
            for opener in grammar
                .variable_prod_ids(index)
                .filter_map(|id| grammar.production(id).first_symbol())
            {
                rules_by_opener.entry(opener).or_default().insert(rule);
            }
        }
    }
    Ok(rules_by_opener)
}

fn competing_opener_rule(
    table: &ParseTable,
    info: &ParseStateInfo,
    ordinary: &[bool],
    owners: &BTreeSet<Symbol>,
    opener: Symbol,
) -> Option<u32> {
    table
        .states
        .iter()
        .zip(ordinary)
        .filter(|(state, reachable)| {
            **reachable
                && owners
                    .iter()
                    .any(|owner| state.nonterminal_entries.contains_key(owner))
        })
        .flat_map(|(state, _)| state.terminal_entries.iter())
        .filter(|(token, _)| **token == opener)
        .flat_map(|(_, id)| table.action_lists.get(*id))
        .find_map(|action| {
            let ParseAction::Shift {
                state,
                starts_extra: false,
            } = action
            else {
                return None;
            };
            let kernel = info.item_set(table.states[*state as usize].id);
            kernel
                .entries
                .iter()
                .map(|e| &e.item)
                .find(|item| {
                    !owners.contains(&Symbol::non_terminal(item.variable_index as usize))
                        || item.step_index != 1
                })
                .map(|item| item.variable_index)
        })
}

// code-gauge-allow functionCognitiveComplexity -- accumulates adjacent production token pairs and extra-token transitions in one pass
fn get_following_tokens(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    builder: &ParseItemSetBuilder,
) -> Vec<TokenSet> {
    let n_terminals = lexical_grammar.variables.len();
    let n_externals = syntax_grammar.external_tokens.len();
    let mut result = vec![TokenSet::with_capacity(n_terminals, n_externals); n_terminals];
    let all_tokens = (0..result.len())
        .map(Symbol::terminal)
        .collect::<TokenSet>();
    for production in &syntax_grammar.productions {
        let steps = &syntax_grammar.steps[production.step_range()];
        for i in 1..steps.len() {
            let left_tokens = builder.last_set(steps[i - 1].symbol());
            let right_tokens = builder.first_set(steps[i].symbol());
            let right_reserved_tokens = builder.reserved_first_set(steps[i].symbol());
            for left_token in left_tokens.iter() {
                if left_token.is_terminal() {
                    result[left_token.index as usize].insert_all_terminals(right_tokens);
                    if let Some(reserved_tokens) = right_reserved_tokens {
                        result[left_token.index as usize].insert_all_terminals(reserved_tokens);
                    }
                }
            }
        }
    }
    for extra in &syntax_grammar.extra_symbols {
        if extra.is_terminal() {
            for entry in &mut result {
                entry.insert(*extra);
            }
            result[extra.index as usize] = all_tokens.clone();
        }
    }
    result
}

// code-gauge-allow functionParameterCount -- error-state recovery builder takes grammar tables and precomputed conflict maps
fn populate_error_state(
    parse_table: &mut ParseTable,
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    coincident_token_index: &CoincidentTokenIndex,
    token_conflict_map: &TokenConflictMap,
    keywords: &TokenSet,
    str_pool: &StrPool,
) {
    let n = lexical_grammar.variables.len();

    let conflict_free_tokens = (0..n)
        .filter_map(|i| {
            let conflicts_with_other_tokens = (0..n).any(|j| {
                j != i
                    && !coincident_token_index.contains(Symbol::terminal(i), Symbol::terminal(j))
                    && token_conflict_map.does_match_shorter_or_longer(i, j)
            });
            if conflicts_with_other_tokens {
                None
            } else {
                debug!(
                    "error recovery - token {} has no conflicts",
                    str_pool.resolve(lexical_grammar.variables[i].name)
                );
                Some(Symbol::terminal(i))
            }
        })
        .collect::<TokenSet>();

    let recover_entry = ActionListId::new(
        parse_table.action_lists.push(&[ParseAction::Recover]),
        false,
    );
    let state = &mut parse_table.states[0];
    let existing_symbols = state.terminal_entries.keys().copied().collect::<TokenSet>();
    let mut recovery_entries = Vec::new();

    for i in 0..n {
        let symbol = Symbol::terminal(i);
        if !conflict_free_tokens.contains(symbol)
            && !keywords.contains(symbol)
            && syntax_grammar.word_token != Some(symbol)
            && let Some(t) = conflict_free_tokens.iter().find(|t| {
                !coincident_token_index.contains(symbol, *t)
                    && token_conflict_map.does_conflict(symbol.index as usize, t.index as usize)
            })
        {
            debug!(
                "error recovery - exclude token {} because of conflict with {}",
                str_pool.resolve(lexical_grammar.variables[i].name),
                str_pool.resolve(lexical_grammar.variables[t.index as usize].name)
            );
            continue;
        }
        debug!(
            "error recovery - include token {}",
            str_pool.resolve(lexical_grammar.variables[i].name)
        );
        if !existing_symbols.contains(symbol) {
            recovery_entries.push((symbol, recover_entry));
        }
    }

    for (i, external_token) in syntax_grammar.external_tokens.iter().enumerate() {
        let symbol = Symbol::external(i);
        if external_token.corresponding_internal_token.is_none()
            && !existing_symbols.contains(symbol)
        {
            recovery_entries.push((symbol, recover_entry));
        }
    }

    state.terminal_entries.extend(recovery_entries);
    state.terminal_entries.insert(Symbol::end(), recover_entry);
}

// code-gauge-allow functionCognitiveComplexity -- collects terminal, external, and non-terminal usage flags and assigns ordered symbol indices
fn populate_used_symbols(
    parse_table: &mut ParseTable,
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
) {
    let mut terminal_usages = vec![false; lexical_grammar.variables.len()];
    let mut non_terminal_usages = vec![false; syntax_grammar.variables.len()];
    let mut external_usages = vec![false; syntax_grammar.external_tokens.len()];
    for state in &parse_table.states {
        for symbol in state
            .terminal_entries
            .keys()
            .copied()
            .chain(state.reserved_words.iter())
        {
            match symbol.kind {
                SymbolType::Terminal => terminal_usages[symbol.index as usize] = true,
                SymbolType::External => external_usages[symbol.index as usize] = true,
                _ => {}
            }
        }
        for symbol in state.nonterminal_entries.keys() {
            non_terminal_usages[symbol.index as usize] = true;
        }
    }
    for token in &syntax_grammar.external_tokens {
        if let Some(symbol) = token.corresponding_internal_token {
            terminal_usages[symbol.index as usize] = true;
        }
    }
    parse_table.symbols.push(Symbol::end());
    for (i, value) in terminal_usages.into_iter().enumerate() {
        if value {
            // Assign the grammar's word token a low numerical index. This ensures that
            // it can be stored in a subtree with no heap allocations, even for grammars with
            // very large numbers of tokens. This is an optimization, but it's also important to
            // ensure that a subtree's symbol can be successfully reassigned to the word token
            // without having to move the subtree to the heap.
            // See `tree-sitter/tree-sitter#258`.
            if syntax_grammar.word_token == Some(Symbol::terminal(i)) {
                parse_table.symbols.insert(1, Symbol::terminal(i));
            } else {
                parse_table.symbols.push(Symbol::terminal(i));
            }
        }
    }
    for (i, value) in external_usages.into_iter().enumerate() {
        if value {
            parse_table.symbols.push(Symbol::external(i));
        }
    }
    for (i, value) in non_terminal_usages.into_iter().enumerate() {
        if value {
            parse_table.symbols.push(Symbol::non_terminal(i));
        }
    }
}

fn populate_external_lex_states(
    parse_table: &mut ParseTable,
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
) {
    let mut external_tokens_by_corresponding_internal_token = FxHashMap::default();
    for (i, external_token) in syntax_grammar.external_tokens.iter().enumerate() {
        if let Some(symbol) = external_token.corresponding_internal_token {
            external_tokens_by_corresponding_internal_token.insert(symbol.index, i);
        }
    }

    // Ensure that external lex state 0 represents the absence of any
    // external tokens.
    parse_table.external_lex_states.push(TokenSet::new());

    for i in 0..parse_table.states.len() {
        let mut external_tokens = TokenSet::new();
        for token in parse_table.states[i].terminal_entries.keys() {
            if token.is_external() {
                external_tokens.insert(*token);
            } else if token.is_terminal()
                && let Some(index) =
                    external_tokens_by_corresponding_internal_token.get(&token.index)
            {
                external_tokens.insert(Symbol::external(*index));
            }
        }

        let mut tokens_after_extra = TokenSet::new();
        for token in external_tokens.iter() {
            let internal =
                syntax_grammar.external_tokens[token.index as usize].corresponding_internal_token;
            if internal
                .is_none_or(|symbol| !lexical_grammar.variables[symbol.index as usize].is_immediate)
            {
                tokens_after_extra.insert(token);
            }
        }
        let [regular, after_extra] = [external_tokens, tokens_after_extra].map(|tokens| {
            parse_table
                .external_lex_states
                .iter()
                .position(|state| *state == tokens)
                .unwrap_or_else(|| {
                    parse_table.external_lex_states.push(tokens);
                    parse_table.external_lex_states.len() - 1
                }) as u32
        });
        parse_table.states[i].external_lex_state_id = regular;
        parse_table.states[i].external_lex_state_id_after_extra = after_extra;
    }
}

// code-gauge-allow functionCognitiveComplexity -- classifies candidate, immediate, shadowed, and conflict-deferred keywords together
// code-gauge-allow functionNcss -- classifies candidate, immediate, shadowed, and conflict-deferred keywords together
fn identify_keywords(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    word_token: Option<Symbol>,
    token_conflict_map: &TokenConflictMap,
    coincident_token_index: &CoincidentTokenIndex,
    str_pool: &StrPool,
) -> (TokenSet, Vec<(Symbol, Symbol)>, TokenSet) {
    let word_token = match word_token {
        Some(token) if token.is_terminal() => token,
        // An external token has no lexical rule to compare with keywords.
        Some(Symbol {
            kind: SymbolType::External,
            ..
        })
        | None => return (TokenSet::new(), Vec::new(), TokenSet::new()),
        // INVARIANT: Token extraction rejects a non-terminal word token.
        Some(_) => unreachable!(),
    };
    let mut unsafe_pairs: Vec<(Symbol, Symbol)> = Vec::new();
    let mut guard_demoted = TokenSet::new();
    let mut immediate_keywords = TokenSet::new();

    let keyword_candidates = lexical_grammar
        .variables
        .iter()
        .enumerate()
        .filter_map(|(i, variable)| {
            if variable.is_nonkeyword {
                return None;
            }
            let is_candidate = token_conflict_map
                .does_match_same_string(i, word_token.index as usize)
                && !token_conflict_map.does_match_different_string(i, word_token.index as usize);
            if !is_candidate {
                return None;
            }
            debug!(
                "Keywords - add candidate {}",
                str_pool.resolve(lexical_grammar.variables[i].name)
            );
            if variable.is_immediate {
                immediate_keywords.insert(Symbol::terminal(i));
            }
            let explicitly_reserved = syntax_grammar
                .reserved_word_sets
                .iter()
                .any(|tokens| tokens.contains(Symbol::terminal(i)));
            if variable.is_immediate && !explicitly_reserved {
                debug!(
                    "Keywords - exclude {} because it is an immediate token",
                    str_pool.resolve(lexical_grammar.variables[i].name)
                );
                guard_demoted.insert(Symbol::terminal(i));
                return None;
            }
            Some(Symbol::terminal(i))
        })
        .collect::<TokenSet>();

    let keywords = remove_shadowed_keywords(
        &keyword_candidates,
        lexical_grammar,
        token_conflict_map,
        str_pool,
    );

    for token in keywords.iter().chain(guard_demoted.iter()) {
        for other_index in 0..lexical_grammar.variables.len() {
            if keyword_candidates.contains(Symbol::terminal(other_index)) {
                continue;
            }
            if guard_demoted.contains(Symbol::terminal(other_index)) {
                debug!(
                    "Keywords - skip phantom conflict {} ~ {} (partner was demoted by the immediate guard)",
                    str_pool.resolve(lexical_grammar.variables[token.index as usize].name),
                    str_pool.resolve(lexical_grammar.variables[other_index].name),
                );
                continue;
            }

            // If the word token was already valid in every state containing
            // this keyword candidate, then substituting the word token won't
            // introduce any new lexical conflicts.
            if coincident_token_index
                .all_coincident_states_have_word(token, Symbol::terminal(other_index))
            {
                continue;
            }

            let nonkeyword_word_overlap = lexical_grammar.variables[other_index].is_nonkeyword
                && token_conflict_map.does_overlap(word_token.index as usize, other_index);
            if nonkeyword_word_overlap
                || !token_conflict_map.has_same_conflict_status(
                    token.index as usize,
                    word_token.index as usize,
                    other_index,
                )
            {
                let name = str_pool.resolve(lexical_grammar.variables[token.index as usize].name);
                let other_name = str_pool.resolve(lexical_grammar.variables[other_index].name);
                debug!(
                    "Keywords - defer {name} (conflict with {other_name} deferred to per-state substitution)"
                );
                unsafe_pairs.push((token, Symbol::terminal(other_index)));
            }
        }

        debug!(
            "Keywords - {} {}",
            if keywords.contains(token) {
                "include"
            } else {
                "guard-immediate"
            },
            str_pool.resolve(lexical_grammar.variables[token.index as usize].name),
        );
    }
    (keywords, unsafe_pairs, immediate_keywords)
}

fn remove_shadowed_keywords(
    candidates: &TokenSet,
    lexical_grammar: &LexicalGrammar,
    token_conflict_map: &TokenConflictMap,
    str_pool: &StrPool,
) -> TokenSet {
    candidates
        .iter()
        .filter(|token| {
            for other_token in candidates.iter() {
                if other_token != *token
                    && token_conflict_map
                        .does_match_same_string(other_token.index as usize, token.index as usize)
                {
                    debug!(
                        "Keywords - exclude {} because it matches the same string as {}",
                        str_pool.resolve(lexical_grammar.variables[token.index as usize].name),
                        str_pool
                            .resolve(lexical_grammar.variables[other_token.index as usize].name)
                    );
                    return false;
                }
            }
            true
        })
        .collect::<TokenSet>()
}

// code-gauge-allow functionCognitiveComplexity -- checks pairwise overlap among terminal lookaheads in each parse state
fn mark_fragile_tokens(parse_table: &mut ParseTable, token_conflict_map: &TokenConflictMap) {
    let mut valid_terminal_indices = Vec::new();
    for state in &mut parse_table.states {
        valid_terminal_indices.clear();
        for token in state.terminal_entries.keys() {
            if token.is_terminal() {
                valid_terminal_indices.push(token.index);
            }
        }
        for (token, id) in state.terminal_entries.iter_mut() {
            if token.is_terminal() {
                for &i in &valid_terminal_indices {
                    if token_conflict_map.does_overlap(i as usize, token.index as usize) {
                        id.set_reusable(false);
                        break;
                    }
                }
            }
        }
    }
}

struct ReportedState {
    core_id: u32,
    item_sets: Vec<u32>,
}

// code-gauge-allow functionCognitiveComplexity -- aggregates state indices per symbol and logs diagnostic item sets
// code-gauge-allow functionNcss -- aggregates state indices per symbol and logs diagnostic item sets
fn report_state_info<'a>(
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    states: &[ReportedState],
    parse_state_info: &ParseStateInfo<'a>,
    str_pool: &StrPool,
    report_symbol_name: &'a str,
) {
    let mut all_state_indices = BTreeSet::new();
    // A rule and the ends split from it have the same name.
    let mut state_indices_by_name = syntax_grammar
        .variables
        .iter()
        .map(|variable| (str_pool.resolve(variable.name), BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();

    for (i, state) in states.iter().enumerate() {
        all_state_indices.insert(i);
        for &id in &state.item_sets {
            for entry in &parse_state_info.item_set(id).entries {
                if !entry.item.is_augmented() {
                    let variable = &syntax_grammar.variables[entry.item.variable_index as usize];
                    state_indices_by_name
                        .get_mut(str_pool.resolve(variable.name))
                        .unwrap()
                        .insert(i);
                }
            }
        }
    }

    let mut rows = state_indices_by_name.iter().collect::<Vec<_>>();
    rows.sort_by_key(|(_, states)| Reverse(states.len()));
    let max_name_length = rows.iter().map(|(name, _)| name.len()).max().unwrap();
    for (name, states) in rows {
        info!("{name:max_name_length$}\t{}", states.len());
    }
    info!("");

    let state_indices = if report_symbol_name == "*" {
        Some(&all_state_indices)
    } else {
        state_indices_by_name.get(report_symbol_name)
    };

    if let Some(state_indices) = state_indices {
        let mut state_indices = state_indices.iter().copied().collect::<Vec<_>>();
        state_indices.sort_unstable_by_key(|i| (states[*i].core_id, *i));
        let (syntax_grammar, str_pool) = &number_repeated_names(syntax_grammar, str_pool);

        for state_index in state_indices {
            info!("state index: {state_index}");
            for &id in &states[state_index].item_sets {
                let preceding_symbols = &parse_state_info.preceding_symbols_by_id[id as usize];
                let item_set = parse_state_info.item_set(id);
                info!("state id: {id}");
                info!(
                    "symbol sequence: {}",
                    preceding_symbols
                        .iter()
                        .map(|symbol| {
                            if symbol.is_terminal() {
                                str_pool
                                    .resolve(lexical_grammar.variables[symbol.index as usize].name)
                            } else if symbol.is_external() {
                                str_pool.resolve(
                                    syntax_grammar.external_tokens[symbol.index as usize].name,
                                )
                            } else {
                                str_pool
                                    .resolve(syntax_grammar.variables[symbol.index as usize].name)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                info!(
                    "\nitems:\n{}",
                    item::ParseItemSetDisplay(
                        item_set,
                        syntax_grammar,
                        lexical_grammar,
                        str_pool,
                        &parse_state_info.lookaheads
                    ),
                );
            }
        }
    }
}

/// Number the names that several rules have, such as a rule and the ends split from it.
fn number_repeated_names(
    syntax_grammar: &SyntaxGrammar,
    str_pool: &StrPool,
) -> (SyntaxGrammar, StrPool) {
    let mut grammar = syntax_grammar.clone();
    let mut pool = str_pool.clone();
    let mut names = FxHashSet::default();
    for (index, variable) in grammar.variables.iter_mut().enumerate() {
        if !names.insert(variable.name) {
            let label = format!("{} #{index}", str_pool.resolve(variable.name));
            variable.name = pool.intern(&label);
        }
    }
    (grammar, pool)
}

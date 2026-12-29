// code-gauge-allow-file fileNcss -- cohesive lexical NFA-to-DFA table builder and minimizer
use std::{
    collections::{VecDeque, hash_map::Entry},
    mem,
};

use rustc_hash::{FxHashMap, FxHashSet};

use log::debug;

use super::{
    ReservedWordFallback, SymbolIndexer, coincident_tokens::CoincidentTokenIndex,
    token_conflicts::TokenConflictMap,
};
use crate::{
    dedup::{SplitCriterion, split_state_id_groups},
    grammars::{LexicalGrammar, SyntaxGrammar},
    nfa::{CharacterSet, NfaCursor, NfaState, NfaTransition},
    rules::{Symbol, TokenSet},
    strpool::StrPool,
    tables::{
        AdvanceAction, LexState, LexStateId, LexTable, ParseAction, ParseState, ParseStateId,
        ParseTable,
    },
};

pub struct LexTables {
    pub main_lex_table: LexTable,
    pub keyword_lex_table: LexTable,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LexStateKey {
    raw_reservations: TokenSet,
    tokens: TokenSet,
    guard_keywords: TokenSet,
    keywords_after_extra: TokenSet,
    preserve_fallback: bool,
    accepts_word: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "all parameters are required for lex table building"
)]
// code-gauge-allow functionParameterCount -- the lexer shares grammar, keyword classification and conflict analysis with the parser minimizer
pub fn build_lex_table(
    parse_table: &mut ParseTable,
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    keywords: &TokenSet,
    coincident_token_index: &CoincidentTokenIndex,
    token_conflict_map: &TokenConflictMap,
    unsafe_keyword_pairs: &[(Symbol, Symbol)],
    immediate_keywords: &TokenSet,
    fallback: Option<&ReservedWordFallback>,
    str_pool: &StrPool,
) -> LexTables {
    let keyword_lex_table = if syntax_grammar.word_token.is_some() {
        let mut builder = LexTableBuilder::new(lexical_grammar, str_pool);
        builder.add_state_for_tokens(keywords);
        loop {
            minimize_lex_table(&mut builder.table);
            if !coalesce_lex_transitions(&mut builder.table) {
                break;
            }
        }
        builder.table
    } else {
        LexTable::default()
    };

    let mut groups = Vec::<(LexStateKey, Vec<ParseStateId>)>::new();
    let mut group_ids = FxHashMap::default();
    let starting_chars = token_conflict_map.starting_chars();
    let word_start_chars: CharacterSet = syntax_grammar
        .word_token
        .filter(|token| token.is_terminal())
        .map(|w| starting_chars[w.index as usize].clone())
        .unwrap_or_default();
    let word_is_immediate = syntax_grammar
        .word_token
        .filter(|token| token.is_terminal())
        .is_some_and(|word| lexical_grammar.variables[word.index as usize].is_immediate);
    let mut continuation_cache: FxHashMap<usize, CharacterSet> = FxHashMap::default();
    let token_precedence: Vec<i32> = {
        let mut prec = vec![0i32; lexical_grammar.variables.len()];
        for state in &lexical_grammar.nfa.states {
            if let NfaState::Accept {
                variable_index,
                precedence,
            } = state
            {
                prec[*variable_index] = *precedence;
            }
        }
        prec
    };
    let mut seen_keywords = FxHashSet::default();
    let deferred_keywords: Vec<Symbol> = unsafe_keyword_pairs
        .iter()
        .map(|&(keyword, _)| keyword)
        .chain(immediate_keywords.iter())
        .filter(|&keyword| seen_keywords.insert(keyword))
        .collect();
    let end_sensitive_tokens = EndSensitiveTokens::new(lexical_grammar);
    let indexer = SymbolIndexer::new(syntax_grammar, lexical_grammar);
    let mut entries_by_symbol = vec![None; indexer.token_count() as usize];
    let mut extra_end_states = Vec::new();
    for i in 0..parse_table.states.len() {
        if parse_table.states[i].split_extra_return_if_needed() {
            extra_end_states.push(i);
            continue;
        }
        let state = &parse_table.states[i];
        for (&symbol, &entry) in state.terminal_entries.iter() {
            entries_by_symbol[indexer.index(symbol)] = Some(entry);
        }
        let has_entry = |symbol| entries_by_symbol[indexer.index(symbol)].is_some();
        let mut retained: Vec<Symbol> = Vec::new();
        if let Some(word_token) = syntax_grammar
            .word_token
            .filter(|token| token.is_terminal())
        {
            for &(pair_kw, other) in unsafe_keyword_pairs {
                if has_entry(pair_kw) && has_entry(other) && !has_entry(word_token) {
                    retained.push(pair_kw);
                    if log::log_enabled!(log::Level::Debug) {
                        debug!(
                            "Keywords - exclude {} in state {} because of conflict with {} (retaining raw keyword)",
                            str_pool
                                .resolve(lexical_grammar.variables[pair_kw.index as usize].name),
                            i,
                            str_pool.resolve(lexical_grammar.variables[other.index as usize].name),
                        );
                    }
                }
            }
            for &pair_kw in &deferred_keywords {
                if retained.contains(&pair_kw)
                    || !has_entry(pair_kw)
                    || (has_entry(word_token)
                        && token_precedence[pair_kw.index as usize]
                            <= token_precedence[word_token.index as usize])
                {
                    continue;
                }
                let keyword_index = pair_kw.index as usize;
                let mut forced = continuation_cache
                    .entry(keyword_index)
                    .or_insert_with(|| {
                        word_continuation_chars(
                            lexical_grammar,
                            word_token.index as usize,
                            keyword_index,
                        )
                    })
                    .clone();
                if !has_entry(word_token) {
                    let mut word_starts = word_start_chars.clone();
                    forced.remove_intersection(&mut word_starts);
                }
                if forced.is_empty() {
                    continue;
                }
                let Some(entry_id) = entries_by_symbol[indexer.index(pair_kw)] else {
                    continue;
                };
                let actions = parse_table.action_lists.get(entry_id);
                let reduction_follows = actions
                    .iter()
                    .any(|action| matches!(action, ParseAction::Reduce { .. }))
                    .then(|| token_conflict_map.following_tokens(keyword_index));
                let culprit = actions
                    .iter()
                    .filter_map(|action| match action {
                        ParseAction::Shift { state: after, .. } => Some(*after),
                        _ => None,
                    })
                    .flat_map(|after| {
                        parse_table.states[after as usize]
                            .terminal_entries
                            .keys()
                            .copied()
                    })
                    .chain(reduction_follows.into_iter().flat_map(TokenSet::iter))
                    .find(|&follow| {
                        follow.is_terminal()
                            && follow != word_token
                            && follow != pair_kw
                            && !keywords.contains(follow)
                            && starting_chars[follow.index as usize].does_intersect_chars(&forced)
                    });
                if let Some(follow) = culprit {
                    retained.push(pair_kw);
                    if log::log_enabled!(log::Level::Debug) {
                        debug!(
                            "Keywords - retain-follow {} in state {} (follow-token {} starts with a word-continuation char; retaining raw keyword)",
                            str_pool.resolve(lexical_grammar.variables[keyword_index].name),
                            i,
                            str_pool.resolve(lexical_grammar.variables[follow.index as usize].name),
                        );
                    }
                }
            }
        }
        let raw_reservations = state
            .reserved_words
            .iter()
            .filter(|&symbol| {
                symbol.is_terminal() && !keywords.contains(symbol) && !has_entry(symbol)
            })
            .collect::<TokenSet>();
        retain_keywords_overlapping_reservations(
            state,
            keywords,
            &raw_reservations,
            token_conflict_map,
            &mut retained,
        );
        let mut fallback_keywords = unsafe_keyword_pairs
            .iter()
            .filter_map(|&(keyword, other)| {
                (lexical_grammar.variables[other.index as usize].is_nonkeyword
                    && has_entry(other)
                    && retained.contains(&keyword))
                .then_some(keyword)
            })
            .collect::<TokenSet>();
        let accepts_word = syntax_grammar
            .word_token
            .filter(|word| word.is_terminal())
            .is_some_and(has_entry);
        if !accepts_word {
            retain_keywords_with_conflicting_word(
                state,
                syntax_grammar.word_token,
                lexical_grammar,
                keywords,
                immediate_keywords,
                token_conflict_map,
                &mut retained,
            );
        }
        if !fallback_keywords.is_empty() {
            for keyword in keywords.iter().filter(|keyword| has_entry(*keyword)) {
                if !retained.contains(&keyword) {
                    retained.push(keyword);
                }
                fallback_keywords.insert(keyword);
            }
        } else if !accepts_word && let Some(fallback) = fallback {
            fallback.guard_keywords(state, keywords, &mut retained, &mut fallback_keywords);
        }
        let guard_keywords = immediate_keywords
            .iter()
            .filter(|keyword| {
                has_entry(*keyword)
                    && !retained.contains(keyword)
                    && syntax_grammar.word_token.is_some_and(Symbol::is_terminal)
            })
            .chain(fallback_keywords.iter())
            .collect::<TokenSet>();
        let preserve_fallback = !accepts_word && !fallback_keywords.is_empty();
        let accepts_word = accepts_word && !guard_keywords.is_empty();
        let tokens: TokenSet = state
            .terminal_entries
            .keys()
            .copied()
            .chain(state.reserved_words.iter())
            .filter(|token| !syntax_grammar.external_only_extra_symbols.contains(token))
            .filter_map(|token| {
                if token.is_terminal() {
                    let immediate_syntax = lexical_grammar.variables[token.index as usize]
                        .is_immediate
                        && has_entry(token);
                    if keywords.contains(token) && !retained.contains(&token) && !immediate_syntax {
                        syntax_grammar.word_token
                    } else {
                        Some(token)
                    }
                } else if token.is_eof() {
                    Some(token)
                } else {
                    None
                }
            })
            .collect();
        let keywords_after_extra = if word_is_immediate {
            keywords
                .iter()
                .filter(|keyword| {
                    has_entry(*keyword)
                        && !retained.contains(keyword)
                        && !lexical_grammar.variables[keyword.index as usize].is_immediate
                })
                .collect::<TokenSet>()
        } else {
            TokenSet::new()
        };

        let key = LexStateKey {
            raw_reservations,
            tokens,
            guard_keywords,
            keywords_after_extra,
            preserve_fallback,
            accepts_word,
        };
        let group_id = group_ids.entry(key).or_insert_with_key(|key| {
            let has_terminals = key.tokens.terminals().next().is_some();
            for (id, (group, _)) in groups.iter_mut().enumerate() {
                if group.merge(
                    key,
                    has_terminals,
                    &end_sensitive_tokens,
                    token_conflict_map,
                    coincident_token_index,
                ) {
                    return id;
                }
            }
            groups.push((key.clone(), Vec::new()));
            groups.len() - 1
        });
        groups[*group_id].1.push(i as u32);
        for &symbol in state.terminal_entries.keys() {
            entries_by_symbol[indexer.index(symbol)] = None;
        }
    }

    drop(group_ids);
    let mut builder = LexTableBuilder::new(lexical_grammar, str_pool);
    builder.word_token = syntax_grammar
        .word_token
        .filter(|token| token.is_terminal());
    builder.immediate_keywords = immediate_keywords.clone();
    for (key, parse_state_ids) in groups {
        let LexStateKey {
            raw_reservations,
            tokens,
            guard_keywords,
            keywords_after_extra,
            preserve_fallback,
            accepts_word,
        } = key;
        let lex_state_id = builder.add_state_for_tokens_with_word_guard(
            &tokens,
            &guard_keywords,
            &raw_reservations,
            preserve_fallback,
            accepts_word,
        );

        let tokens_after_extra = tokens
            .iter()
            .filter(|symbol| {
                !symbol.is_terminal()
                    || !lexical_grammar.variables[symbol.index as usize].is_immediate
            })
            .chain(keywords_after_extra.iter())
            .collect::<TokenSet>();
        let guards_after_extra = guard_keywords
            .iter()
            .filter(|symbol| !lexical_grammar.variables[symbol.index as usize].is_immediate)
            .chain(keywords_after_extra.iter())
            .collect::<TokenSet>();
        let accepts_word_after_extra = accepts_word
            && builder
                .word_token
                .is_some_and(|word| tokens_after_extra.contains(word));
        let preserve_fallback_after_extra = !accepts_word_after_extra
            && guards_after_extra
                .iter()
                .any(|keyword| tokens_after_extra.contains(keyword));
        let lex_state_id_after_extra = builder.add_state_for_tokens_with_word_guard(
            &tokens_after_extra,
            &guards_after_extra,
            &raw_reservations,
            preserve_fallback_after_extra,
            accepts_word_after_extra,
        );
        for id in parse_state_ids {
            parse_table.states[id as usize].lex_state_id = lex_state_id;
            parse_table.states[id as usize].lex_state_id_after_extra = lex_state_id_after_extra;
        }
    }

    if !extra_end_states.is_empty() {
        // Extra returns probe for EOF without consuming a token from their caller.
        // Only separators and EOF participate, even if another state's lexer could be shared.
        let start = lexical_grammar.eof_states.end - 1;
        let (lex_state, _) = builder.add_state(vec![(start, None)], true, 0);
        builder.populate_queued_states();
        for id in extra_end_states {
            parse_table.states[id].lex_state_id = lex_state;
            parse_table.states[id].lex_state_id_after_extra = lex_state;
        }
    }

    let mut main_lex_table = mem::take(&mut builder.table);
    loop {
        let state_map = minimize_lex_table(&mut main_lex_table);
        for state in &mut parse_table.states {
            state.lex_state_id = state_map[state.lex_state_id as usize];
            state.lex_state_id_after_extra = state_map[state.lex_state_id_after_extra as usize];
        }
        if !coalesce_lex_transitions(&mut main_lex_table) {
            break;
        }
    }
    sort_states(&mut main_lex_table, parse_table);

    LexTables {
        main_lex_table,
        keyword_lex_table,
    }
}

impl LexStateKey {
    fn merge(
        &mut self,
        other: &Self,
        other_has_terminals: bool,
        end_sensitive_tokens: &EndSensitiveTokens,
        token_conflict_map: &TokenConflictMap,
        coincident_token_index: &CoincidentTokenIndex,
    ) -> bool {
        if self.raw_reservations != other.raw_reservations
            || self.keywords_after_extra != other.keywords_after_extra
        {
            return false;
        }
        let has_terminals = self.tokens.terminals().next().is_some();
        let both_have_terminals = has_terminals && other_has_terminals;
        if both_have_terminals
            && (self.guard_keywords != other.guard_keywords
                || self.preserve_fallback != other.preserve_fallback
                || self.accepts_word != other.accepts_word)
        {
            return false;
        }
        if self.tokens != other.tokens
            && (!self.raw_reservations.is_empty()
                || (both_have_terminals && !other.guard_keywords.is_empty())
                || !merge_token_set(
                    &mut self.tokens,
                    &other.tokens,
                    end_sensitive_tokens,
                    token_conflict_map,
                    coincident_token_index,
                ))
        {
            return false;
        }
        if !has_terminals {
            self.guard_keywords.clone_from(&other.guard_keywords);
            self.preserve_fallback = other.preserve_fallback;
            self.accepts_word = other.accepts_word;
        }
        true
    }
}

fn retain_keywords_overlapping_reservations(
    state: &ParseState,
    keywords: &TokenSet,
    reservations: &TokenSet,
    conflicts: &TokenConflictMap,
    retained: &mut Vec<Symbol>,
) {
    if reservations.is_empty() {
        return;
    }
    for &keyword in state
        .terminal_entries
        .keys()
        .filter(|&&s| keywords.contains(s))
    {
        let overlaps = reservations.iter().any(|reserved| {
            let (a, b) = (keyword.index as usize, reserved.index as usize);
            conflicts.does_match_same_string(a, b) || conflicts.does_match_same_string(b, a)
        });
        if overlaps && !retained.contains(&keyword) {
            retained.push(keyword);
        }
    }
}

// code-gauge-allow functionParameterCount -- Shares the lexer inputs for grammar rules, keyword classification, and the output list.
fn retain_keywords_with_conflicting_word(
    state: &ParseState,
    word: Option<Symbol>,
    lexical_grammar: &LexicalGrammar,
    keywords: &TokenSet,
    immediate_keywords: &TokenSet,
    conflicts: &TokenConflictMap,
    retained: &mut Vec<Symbol>,
) {
    let Some(word) = word.and_then(Symbol::terminal_index) else {
        return;
    };
    for keyword in keywords.iter() {
        let keyword_index = keyword.index as usize;
        if (!state.terminal_entries.contains_key(keyword)
            && !state.reserved_words.contains(keyword))
            || retained.contains(&keyword)
            || immediate_keywords.contains(keyword)
        {
            continue;
        }
        if state.terminal_entries.keys().any(|&direct| {
            direct.terminal_index().is_some_and(|index| {
                !keywords.contains(direct)
                    && (state.reserved_words.contains(keyword)
                        || (lexical_grammar.variables[index].is_nonkeyword
                            && (conflicts.does_overlap(keyword_index, index)
                                || conflicts.does_overlap(index, keyword_index))))
                    && (conflicts.does_overlap(word, index) || conflicts.does_overlap(index, word))
            })
        }) {
            retained.push(keyword);
        }
    }
}

// code-gauge-allow functionCognitiveComplexity -- BFS over paired word and keyword NFA states collects post-keyword continuation characters
// code-gauge-allow functionNcss -- BFS over paired word and keyword NFA states collects post-keyword continuation characters
fn word_continuation_chars(
    grammar: &LexicalGrammar,
    word_index: usize,
    keyword_index: usize,
) -> CharacterSet {
    let mut w_cursor = NfaCursor::new(&grammar.nfa, Vec::new());
    let mut k_cursor = NfaCursor::new(&grammar.nfa, Vec::new());

    let expand = |cursor: &mut NfaCursor, states: &[u32]| -> Vec<u32> {
        cursor.reset(states.iter().copied());
        cursor.state_ids.clone()
    };

    let mut result = CharacterSet::empty();
    let mut visited: FxHashSet<(Vec<u32>, Vec<u32>)> = FxHashSet::default();
    let mut queue: Vec<(Vec<u32>, Vec<u32>)> = Vec::with_capacity(8);
    queue.push((
        expand(&mut w_cursor, &[grammar.variables[word_index].start_state]),
        expand(
            &mut k_cursor,
            &[grammar.variables[keyword_index].start_state],
        ),
    ));

    while let Some((ws, ks)) = queue.pop() {
        if !visited.insert((ws.clone(), ks.clone())) {
            continue;
        }

        let k_complete = ks.iter().any(|&s| {
            matches!(
                grammar.nfa.states[s as usize],
                NfaState::Accept { variable_index, .. } if variable_index == keyword_index
            )
        });

        w_cursor.reset(ws);
        let w_transitions = w_cursor.transitions();

        if k_complete {
            for t in &w_transitions {
                result = result.add(&t.characters);
            }
        }

        k_cursor.reset(ks);
        let k_transitions = k_cursor.transitions();
        for wt in &w_transitions {
            for kt in &k_transitions {
                let mut wc = wt.characters.clone();
                let mut kc = kt.characters.clone();
                let shared = wc.remove_intersection(&mut kc);
                if shared.is_empty() {
                    continue;
                }
                queue.push((
                    expand(&mut w_cursor, &wt.states),
                    expand(&mut k_cursor, &kt.states),
                ));
            }
        }
    }

    result
}

type TaggedState = (u32, Option<u32>);

#[derive(Clone, Copy)]
struct LexCompletion {
    variable: usize,
    precedence: i32,
    start_tag: Option<u32>,
}

struct TaggedAdvance {
    states: Vec<TaggedState>,
    start_tags: Vec<(u32, Option<u32>)>,
}

struct QueueEntry {
    state_id: LexStateId,
    nfa_states: Vec<TaggedState>,
    prefer_eof_to_nul: bool,
    guard_id: usize,
}

#[derive(Default, PartialEq, Eq)]
struct WordGuard {
    keywords: TokenSet,
    preserve_fallback: bool,
    accepts_word: bool,
    raw_reservations: TokenSet,
}

struct LexTableBuilder<'a> {
    lexical_grammar: &'a LexicalGrammar,
    str_pool: &'a StrPool,
    word_token: Option<Symbol>,
    immediate_keywords: TokenSet,
    word_guards: Vec<WordGuard>,
    cursor: NfaCursor<'a>,
    table: LexTable,
    eof_state: Option<LexStateId>,
    state_queue: VecDeque<QueueEntry>,
    state_ids_by_nfa_state_set: FxHashMap<(Vec<TaggedState>, bool, usize), LexStateId>,
}

impl<'a> LexTableBuilder<'a> {
    fn new(lexical_grammar: &'a LexicalGrammar, str_pool: &'a StrPool) -> Self {
        Self {
            lexical_grammar,
            str_pool,
            word_token: None,
            immediate_keywords: TokenSet::new(),
            word_guards: vec![WordGuard::default()],
            cursor: NfaCursor::new(&lexical_grammar.nfa, vec![]),
            table: LexTable::default(),
            eof_state: None,
            state_queue: VecDeque::new(),
            state_ids_by_nfa_state_set: FxHashMap::default(),
        }
    }

    fn add_state_for_tokens(&mut self, tokens: &TokenSet) -> LexStateId {
        self.add_state_for_tokens_with_word_guard(
            tokens,
            &TokenSet::new(),
            &TokenSet::new(),
            false,
            false,
        )
    }

    fn add_state_for_tokens_with_word_guard(
        &mut self,
        tokens: &TokenSet,
        guard_keywords: &TokenSet,
        raw_reservations: &TokenSet,
        preserve_fallback: bool,
        accepts_word: bool,
    ) -> LexStateId {
        let accepts_word = accepts_word && !guard_keywords.is_empty();
        let guard = WordGuard {
            keywords: guard_keywords.clone(),
            raw_reservations: raw_reservations.clone(),
            preserve_fallback,
            accepts_word,
        };
        let guard_id = self
            .word_guards
            .iter()
            .position(|other| other == &guard)
            .unwrap_or_else(|| {
                self.word_guards.push(guard);
                self.word_guards.len() - 1
            });
        let mut prefer_eof_to_nul = false;
        let mut nfa_states: Vec<u32> = tokens
            .iter()
            .map(|token| {
                if token.is_terminal() {
                    self.lexical_grammar.variables[token.index as usize].start_state
                } else {
                    prefer_eof_to_nul = true;
                    self.lexical_grammar.eof_states.end - 1
                }
            })
            .collect();
        if !self.word_guards[guard_id].keywords.is_empty()
            && !tokens.contains(self.word_token.unwrap())
        {
            let word = self.word_token.unwrap();
            self.cursor
                .reset([self.lexical_grammar.variables[word.index as usize].start_state]);
            nfa_states.extend(self.cursor.state_ids.iter().copied().filter(|&id| {
                preserve_fallback
                    || !matches!(
                        self.lexical_grammar.nfa.states[id as usize],
                        NfaState::Advance { is_sep: true, .. }
                    )
            }));
        }
        let (state_id, is_new) = self.add_state(
            nfa_states.into_iter().map(|id| (id, None)).collect(),
            prefer_eof_to_nul,
            guard_id,
        );

        if is_new {
            debug!(
                "entry point state: {state_id}, tokens: {:?}",
                tokens
                    .iter()
                    .map(|token| {
                        if token.is_eof() {
                            "<EOF>"
                        } else {
                            debug_assert!(token.is_terminal());
                            self.str_pool
                                .resolve(self.lexical_grammar.variables[token.index as usize].name)
                        }
                    })
                    .collect::<Vec<_>>()
            );
        }

        self.populate_queued_states();
        state_id
    }

    fn populate_queued_states(&mut self) {
        while let Some(QueueEntry {
            state_id,
            nfa_states,
            prefer_eof_to_nul,
            guard_id,
        }) = self.state_queue.pop_front()
        {
            self.populate_state(state_id, &nfa_states, prefer_eof_to_nul, guard_id);
        }
    }

    fn add_state(
        &mut self,
        nfa_states: Vec<TaggedState>,
        prefer_eof_to_nul: bool,
        guard_id: usize,
    ) -> (LexStateId, bool) {
        let nfa_states = self.expand_start_tags(nfa_states);
        match self
            .state_ids_by_nfa_state_set
            .entry((nfa_states, prefer_eof_to_nul, guard_id))
        {
            Entry::Occupied(o) => (*o.get(), false),
            Entry::Vacant(v) => {
                let state_id = self.table.states.len() as u32;
                self.table.states.push(LexState::default());
                self.state_queue.push_back(QueueEntry {
                    state_id,
                    nfa_states: v.key().0.clone(),
                    prefer_eof_to_nul,
                    guard_id,
                });
                v.insert(state_id);
                (state_id, true)
            }
        }
    }

    // code-gauge-allow functionCognitiveComplexity -- resolves completions, word guards, NUL/EOF transitions, and advance actions per DFA state
    // code-gauge-allow functionNcss -- resolves completions, word guards, NUL/EOF transitions, and advance actions per DFA state
    fn populate_state(
        &mut self,
        state_id: LexStateId,
        nfa_states: &[TaggedState],
        prefer_eof_to_nul: bool,
        guard_id: usize,
    ) {
        self.cursor
            .force_reset(nfa_states.iter().map(|&(id, _)| id).collect());

        let selected_completion = self.select_completion(nfa_states, guard_id, false);
        let completion_tag = selected_completion.and_then(|completion| completion.start_tag);
        let completion =
            selected_completion.map(|completion| (completion.variable, completion.precedence));

        let fallback_completion = self.word_guards[guard_id]
            .preserve_fallback
            .then(|| self.select_completion(nfa_states, guard_id, true))
            .flatten();
        let transition_completion = if self.word_guards[guard_id].preserve_fallback
            && completion.is_some_and(|(id, _)| self.word_token == Some(Symbol::terminal(id)))
        {
            fallback_completion
        } else {
            selected_completion
        };

        let shadow_word_complete = self.word_guards[guard_id].preserve_fallback
            && !self.word_guards[guard_id].accepts_word
            && completion.is_some_and(|(id, _)| self.word_token == Some(Symbol::terminal(id)));
        let retained_immediate_complete = !self.word_guards[guard_id].keywords.is_empty()
            && completion.is_some_and(|(id, _)| {
                let token = Symbol::terminal(id);
                (self.immediate_keywords.contains(token)
                    || (self.lexical_grammar.variables[id].is_nonkeyword
                        && !self.word_guards[guard_id].accepts_word))
                    && !self.word_guards[guard_id].keywords.contains(token)
            });
        let token_state_limit = self.lexical_grammar.eof_states.start;
        let (transitions, has_sep) = self
            .cursor
            .partitioned_transitions_and_any_sep(token_state_limit);
        let eof_valid = nfa_states.iter().any(|&(id, _)| {
            matches!(
                self.lexical_grammar.nfa.states[id as usize],
                NfaState::AcceptEof
            )
        });
        if eof_valid && transition_completion.is_none() {
            let next_state_id = *self.eof_state.get_or_insert_with(|| {
                let id = self.table.states.len() as LexStateId;
                self.table.states.push(LexState {
                    accept_action: Some(Symbol::end()),
                    ..LexState::default()
                });
                id
            });
            self.table.states[state_id as usize].eof_action = Some(AdvanceAction {
                start_tags: Vec::new(),
                state: next_state_id,
                in_main_token: true,
            });
        }

        for mut transition in transitions {
            let guarded_keyword_pending = !self.word_guards[guard_id].keywords.is_empty()
                && self
                    .lexical_grammar
                    .variable_indices_for_nfa_states(&transition.states)
                    .any(|index| {
                        self.word_guards[guard_id]
                            .keywords
                            .contains(Symbol::terminal(index))
                    });
            if (retained_immediate_complete || shadow_word_complete) && !guarded_keyword_pending {
                let word = self.word_token.unwrap();
                transition.states.retain(|&id| {
                    !self
                        .lexical_grammar
                        .variable_indices_for_nfa_states(&[id])
                        .any(|index| index == word.index as usize)
                });
                if transition.states.is_empty() {
                    continue;
                }
            }
            let preserve_word = completion.is_some_and(|(completed_id, _)| {
                !self.word_guards[guard_id].keywords.is_empty()
                    && (self.word_guards[guard_id]
                        .keywords
                        .contains(Symbol::terminal(completed_id))
                        || (retained_immediate_complete && guarded_keyword_pending))
                    && self.word_token.is_some_and(|word| {
                        self.lexical_grammar
                            .variable_indices_for_nfa_states(&transition.states)
                            .any(|index| index == word.index as usize)
                    })
            });
            if let Some(LexCompletion {
                variable: completed_id,
                precedence: completed_precedence,
                ..
            }) = transition_completion
                && !preserve_word
                && !TokenConflictMap::prefer_transition(
                    self.lexical_grammar,
                    &transition,
                    completed_id,
                    completed_precedence,
                    has_sep,
                )
            {
                continue;
            }

            let Some(TaggedAdvance {
                states: next_tags,
                start_tags,
            }) = self.advance_start_tags(nfa_states, &transition, transition_completion)
            else {
                continue;
            };
            let (next_state_id, _) = self.add_state(
                next_tags,
                prefer_eof_to_nul && transition.is_separator,
                guard_id,
            );
            if !prefer_eof_to_nul && transition.characters.contains('\0') {
                self.add_standalone_nul_eof(
                    state_id,
                    nfa_states,
                    &transition,
                    guard_id,
                    transition_completion,
                );
            }
            self.table.states[state_id as usize].advance_actions.push((
                transition.characters,
                AdvanceAction {
                    start_tags,
                    state: next_state_id,
                    in_main_token: !transition.is_separator,
                },
            ));
        }

        if self.word_guards[guard_id].preserve_fallback {
            self.table.states[state_id as usize].fallback_accept =
                fallback_completion.map(|candidate| {
                    (
                        Symbol::terminal(candidate.variable),
                        candidate.precedence,
                        candidate.start_tag,
                    )
                });
            self.table.states[state_id as usize].restore_fallback =
                completion.is_some_and(|(id, _)| {
                    !self.word_guards[guard_id]
                        .keywords
                        .contains(Symbol::terminal(id))
                });
            self.table.states[state_id as usize].guarded_precedence = completion
                .filter(|(id, _)| {
                    self.word_guards[guard_id]
                        .keywords
                        .contains(Symbol::terminal(*id))
                })
                .map(|(_, precedence)| precedence);
        }
        if let Some((complete_id, _)) = completion {
            self.table.states[state_id as usize].start_tag = completion_tag;
            self.table.states[state_id as usize].accept_action =
                Some(Symbol::terminal(complete_id));
        }
    }

    fn add_standalone_nul_eof(
        &mut self,
        state_id: LexStateId,
        nfa_states: &[TaggedState],
        transition: &NfaTransition,
        guard_id: usize,
        completion: Option<LexCompletion>,
    ) {
        let unstarted = nfa_states
            .iter()
            .copied()
            .filter(|&(id, tag)| {
                tag.is_none()
                    && self.lexical_grammar.nfa.states[id as usize].is_standalone_nul_advance()
            })
            .collect::<Vec<_>>();
        let Some(mut advance) = self.advance_start_tags(&unstarted, transition, completion) else {
            return;
        };
        advance.states.retain(|&(id, _)| {
            matches!(
                self.lexical_grammar.nfa.states[id as usize],
                NfaState::Accept { .. }
            )
        });
        if advance.states.is_empty() {
            return;
        }
        let (target, _) = self.add_state(advance.states, false, guard_id);
        self.table.states[state_id as usize].eof_action = Some(AdvanceAction {
            state: target,
            in_main_token: true,
            start_tags: advance.start_tags,
        });
    }

    // code-gauge-allow functionCognitiveComplexity -- selects highest-precedence completion subject to word-guard and fallback rules
    fn select_completion(
        &self,
        nfa_states: &[TaggedState],
        guard_id: usize,
        fallback_only: bool,
    ) -> Option<LexCompletion> {
        let immediate_complete = !self.word_guards[guard_id].keywords.is_empty()
            && self.cursor.completions().any(|(id, _)| {
                self.immediate_keywords.contains(Symbol::terminal(id))
                    || self.word_guards[guard_id]
                        .keywords
                        .contains(Symbol::terminal(id))
                    || (self.lexical_grammar.variables[id].is_nonkeyword
                        && !self.word_guards[guard_id].accepts_word)
            });
        let reservations = &self.word_guards[guard_id].raw_reservations;
        let has_action_match = !reservations.is_empty()
            && self.cursor.completions().any(|(id, _)| {
                let symbol = Symbol::terminal(id);
                self.word_token != Some(symbol)
                    && !reservations.contains(symbol)
                    && (!fallback_only || !self.word_guards[guard_id].keywords.contains(symbol))
            });
        let mut completion = None;
        let mut completion_tag = None;
        for (id, prec) in self.cursor.completions() {
            if has_action_match && reservations.contains(Symbol::terminal(id)) {
                continue;
            }
            if fallback_only
                && (self.word_guards[guard_id]
                    .keywords
                    .contains(Symbol::terminal(id))
                    || self.word_token == Some(Symbol::terminal(id)))
            {
                continue;
            }
            let tag = nfa_states.iter().filter_map(|&(state, tag)| {
                matches!(self.lexical_grammar.nfa.states[state as usize], NfaState::Accept { variable_index, .. } if variable_index == id).then_some(tag).flatten()
            }).min();
            if immediate_complete
                && self
                    .word_token
                    .is_some_and(|word| word.index as usize == id)
            {
                continue;
            }
            if let Some((prev_id, prev_precedence)) = completion
                && (prev_precedence > prec
                    || (prev_precedence == prec && completion_tag < tag)
                    || (prev_precedence == prec
                        && completion_tag == tag
                        && TokenConflictMap::prefer_token(
                            self.lexical_grammar,
                            (prev_precedence, prev_id),
                            (prec, id),
                        )))
            {
                continue;
            }
            completion = Some((id, prec));
            completion_tag = tag;
        }

        completion.map(|(variable, precedence)| LexCompletion {
            variable,
            precedence,
            start_tag: completion_tag,
        })
    }

    fn advance_start_tags(
        &self,
        nfa_states: &[TaggedState],
        transition: &NfaTransition,
        completion: Option<LexCompletion>,
    ) -> Option<TaggedAdvance> {
        let earlier_completion = completion
            .and_then(|complete| complete.start_tag.map(|start| (start, complete.precedence)));
        let new_tag = nfa_states
            .iter()
            .filter_map(|&(_, tag)| tag)
            .max()
            .map_or(0, |tag| tag + 1);
        let mut next_tags = Vec::new();
        for &(id, tag) in nfa_states {
            if let NfaState::Advance {
                chars,
                state_id,
                is_sep,
                precedence,
            } = &self.lexical_grammar.nfa.states[id as usize]
                && transition.states.contains(state_id)
                && chars.does_intersect(&transition.characters)
            {
                let tag = if *is_sep {
                    None
                } else {
                    Some(tag.unwrap_or(new_tag))
                };
                if let Some((start, completed_precedence)) = earlier_completion
                    && *precedence < completed_precedence
                    && tag.is_some_and(|tag| tag > start)
                {
                    continue;
                }
                next_tags.push((*state_id, tag));
            }
        }
        if next_tags.is_empty() {
            return None;
        }
        let mut next_tags = self.expand_start_tags(next_tags);
        let mut retained: Vec<_> = next_tags.iter().filter_map(|&(_, tag)| tag).collect();
        retained.sort_unstable();
        retained.dedup();
        let start_tags = retained
            .iter()
            .enumerate()
            .filter_map(|(next, &old)| {
                (next as u32 != old || old == new_tag)
                    .then_some((next as u32, (old != new_tag).then_some(old)))
            })
            .collect();
        for (_, tag) in &mut next_tags {
            if let Some(old) = tag {
                *old = retained.binary_search(old).unwrap() as u32;
            }
        }
        Some(TaggedAdvance {
            states: next_tags,
            start_tags,
        })
    }

    fn expand_start_tags(&self, states: Vec<TaggedState>) -> Vec<TaggedState> {
        let mut pending = states;
        let mut tags: FxHashMap<u32, Option<u32>> = FxHashMap::default();
        while let Some((id, tag)) = pending.pop() {
            if let Some(previous) = tags.get(&id)
                && (previous == &tag
                    || previous.is_some_and(|previous| tag.is_none_or(|tag| previous <= tag)))
            {
                continue;
            }
            tags.insert(id, tag);
            if let NfaState::Split(left, right) = self.lexical_grammar.nfa.states[id as usize] {
                pending.extend([(left, tag), (right, tag)]);
            }
        }
        let mut result: Vec<_> = tags
            .into_iter()
            .filter(|&(id, _)| {
                !matches!(
                    self.lexical_grammar.nfa.states[id as usize],
                    NfaState::Split(..)
                )
            })
            .collect();
        result.sort_unstable();
        result
    }
}

fn check_token_conflicts(
    i: usize,
    set_without_terminal: &TokenSet,
    token_conflict_map: &TokenConflictMap,
    coincident_token_index: &CoincidentTokenIndex,
) -> bool {
    let wpr = token_conflict_map.row_words;
    let row_start = i * wpr;
    let set_bits = set_without_terminal.terminal_bits_words();

    // Does terminal i conflict with or match-prefix any terminal in the set?
    let conflict_row = &token_conflict_map.conflict_or_prefix_bits[row_start..row_start + wpr];
    for (&c, &s) in conflict_row.iter().zip(set_bits) {
        if c & s != 0 {
            return true;
        }
    }

    // Does terminal i overlap (in either direction) with any non-coincident terminal in the set?
    let overlap_row = &token_conflict_map.overlap_either_bits[row_start..row_start + wpr];
    let coincident_row = &coincident_token_index.row_bits[row_start..row_start + wpr];
    for ((&o, &s), &c) in overlap_row.iter().zip(set_bits).zip(coincident_row) {
        if o & s & !c != 0 {
            return true;
        }
    }

    false
}

/// The tokens that lex differently depending on what shares their lex state: those that can match
/// the empty string and those that can start with exactly `'\0'`. They decide whether two token
/// sets can share a lex state beyond what their pairwise token conflicts show.
struct EndSensitiveTokens<'a> {
    lexical_grammar: &'a LexicalGrammar,
    empty_tokens: TokenSet,
    nul_tokens: TokenSet,
    separators_exist: bool,
}

impl<'a> EndSensitiveTokens<'a> {
    fn new(lexical_grammar: &'a LexicalGrammar) -> Self {
        let empty_tokens = lexical_grammar.tokens_matching_empty();
        let nul_tokens = lexical_grammar.tokens_starting_with_nul();
        // `eof_states` holds `AcceptEof` followed by the separator states, if any.
        let separators_exist = lexical_grammar.eof_states.len() > 1;
        Self {
            lexical_grammar,
            empty_tokens,
            nul_tokens,
            separators_exist,
        }
    }

    /// Whether `a` and `b` sharing a lex state would change what the lexer returns for one of them.
    /// The lexer accepts a token that can match the empty string before reading a character, so:
    /// - when only one set has such a token, the lexer can stop before skipping separators or
    ///   lexing the other set's tokens;
    /// - when only one set has `End`, the other gains its end-of-input states, so after a separator
    ///   the lexer can reach a state with no completion but an end-of-input action, and return `End`
    ///   instead of the empty token it had accepted;
    /// - when only one set has a token that can follow separators, the lexer prefers the completed
    ///   empty token over the other tokens of the same precedence.
    ///
    /// A token starting with exactly `'\0'` matches the end of input only in a lex state without
    /// `End`, so neither set may gain `End` when one of them has such a token.
    fn prevent_merge(&self, a: &TokenSet, b: &TokenSet) -> bool {
        if a.contains(Symbol::end()) != b.contains(Symbol::end())
            && self
                .nul_tokens
                .iter()
                .any(|token| a.contains(token) || b.contains(token))
        {
            return true;
        }
        let mut has_empty = false;
        for empty in self.empty_tokens.iter() {
            let in_a = a.contains(empty);
            if in_a != b.contains(empty) {
                return true;
            }
            has_empty |= in_a;
        }
        has_empty
            && (a.contains(Symbol::end()) != b.contains(Symbol::end())
                || self.has_separators(a) != self.has_separators(b))
    }

    /// Whether separators precede a token in `set`, as `populate_state` decides whether to prefer a
    /// completed token: the end of input's own separators don't count.
    fn has_separators(&self, set: &TokenSet) -> bool {
        self.separators_exist
            && set
                .terminals()
                .any(|token| !self.lexical_grammar.variables[token.index as usize].is_immediate)
    }
}

fn merge_token_set(
    tokens: &mut TokenSet,
    other: &TokenSet,
    end_sensitive_tokens: &EndSensitiveTokens,
    token_conflict_map: &TokenConflictMap,
    coincident_token_index: &CoincidentTokenIndex,
) -> bool {
    if end_sensitive_tokens.prevent_merge(tokens, other) {
        return false;
    }

    if tokens
        .terminals()
        .filter(|terminal| !other.contains_terminal(terminal.index as usize))
        .any(|terminal| {
            check_token_conflicts(
                terminal.index as usize,
                other,
                token_conflict_map,
                coincident_token_index,
            )
        })
    {
        return false;
    }

    if other
        .terminals()
        .filter(|terminal| !tokens.contains_terminal(terminal.index as usize))
        .any(|terminal| {
            check_token_conflicts(
                terminal.index as usize,
                tokens,
                token_conflict_map,
                coincident_token_index,
            )
        })
    {
        return false;
    }

    tokens.insert_all(other);
    true
}

fn coalesce_lex_transitions(table: &mut LexTable) -> bool {
    let mut changed = false;
    let mut action_indices = FxHashMap::<_, usize>::default();
    for state in &mut table.states {
        action_indices.clear();
        let mut actions: Vec<(CharacterSet, AdvanceAction)> = Vec::new();
        for (chars, action) in mem::take(&mut state.advance_actions) {
            let key = (
                action.state,
                action.in_main_token,
                action.start_tags.clone(),
            );
            if let Some(&index) = action_indices.get(&key) {
                let (existing_chars, _) = &mut actions[index];
                *existing_chars = mem::take(existing_chars).add(&chars);
                changed = true;
            } else {
                action_indices.insert(key, actions.len());
                actions.push((chars, action));
            }
        }
        actions.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        state.advance_actions = actions;
    }
    changed
}

fn minimize_lex_table(table: &mut LexTable) -> Vec<LexStateId> {
    // Initially group the states by their accept action and their
    // valid lookahead characters.
    let mut state_ids_by_signature = FxHashMap::default();
    for (i, state) in table.states.iter().enumerate() {
        let signature = (
            i == 0,
            state.accept_action,
            state.start_tag,
            state.fallback_accept,
            state.restore_fallback,
            state.guarded_precedence,
            state
                .eof_action
                .as_ref()
                .map(|action| (action.in_main_token, action.start_tags.clone())),
            state
                .advance_actions
                .iter()
                .map(|(characters, action)| {
                    (
                        characters.clone(),
                        action.in_main_token,
                        action.start_tags.clone(),
                    )
                })
                .collect::<Vec<_>>(),
        );
        state_ids_by_signature
            .entry(signature)
            .or_insert(Vec::new())
            .push(i as u32);
    }
    let mut state_ids_by_group_id = state_ids_by_signature
        .into_iter()
        .map(|e| e.1)
        .collect::<Vec<_>>();
    state_ids_by_group_id.sort();
    let error_group_index = state_ids_by_group_id
        .iter()
        .position(|g| g.contains(&0))
        .unwrap();
    state_ids_by_group_id.swap(error_group_index, 0);

    let mut group_ids_by_state_id = vec![0u32; table.states.len()];
    for (group_id, state_ids) in state_ids_by_group_id.iter().enumerate() {
        for state_id in state_ids {
            group_ids_by_state_id[*state_id as usize] = group_id as u32;
        }
    }

    while split_state_id_groups(
        &table.states,
        &mut state_ids_by_group_id,
        &mut group_ids_by_state_id,
        1,
        &mut LexStateSplit,
    ) {}

    let mut new_states = Vec::with_capacity(state_ids_by_group_id.len());
    for state_ids in &state_ids_by_group_id {
        let mut new_state = LexState::default();
        mem::swap(&mut new_state, &mut table.states[state_ids[0] as usize]);

        for (_, advance_action) in &mut new_state.advance_actions {
            advance_action.state = group_ids_by_state_id[advance_action.state as usize];
        }
        if let Some(eof_action) = &mut new_state.eof_action {
            eof_action.state = group_ids_by_state_id[eof_action.state as usize];
        }
        new_states.push(new_state);
    }

    table.states = new_states;
    group_ids_by_state_id
}

struct LexStateSplit;

impl SplitCriterion<LexState> for LexStateSplit {
    fn should_split(
        &mut self,
        left: &LexState,
        right: &LexState,
        group_ids_by_state_id: &[LexStateId],
    ) -> bool {
        lex_states_differ(left, right, group_ids_by_state_id)
    }

    /// Initial groups share transition shapes, and refinement compares every destination,
    /// including EOF. Matching the representative therefore matches every kept state.
    fn compatible_with_all(
        &mut self,
        _state: &LexState,
        _kept: &[u32],
        _group_ids_by_state_id: &[LexStateId],
    ) -> bool {
        true
    }
}

fn lex_states_differ(
    left: &LexState,
    right: &LexState,
    group_ids_by_state_id: &[LexStateId],
) -> bool {
    left.advance_actions
        .iter()
        .map(|(_, action)| action)
        .chain(left.eof_action.iter())
        .zip(
            right
                .advance_actions
                .iter()
                .map(|(_, action)| action)
                .chain(right.eof_action.iter()),
        )
        .any(|(left, right)| {
            group_ids_by_state_id[left.state as usize]
                != group_ids_by_state_id[right.state as usize]
        })
}

fn sort_states(table: &mut LexTable, parse_table: &mut ParseTable) {
    // Get a mapping of old state index -> new_state_index
    let mut old_ids_by_new_id = (0..table.states.len()).collect::<Vec<_>>();
    old_ids_by_new_id[1..].sort_by_key(|id| &table.states[*id]);

    // Get the inverse mapping
    let mut new_ids_by_old_id = vec![0u32; old_ids_by_new_id.len()];
    for (id, old_id) in old_ids_by_new_id.iter().enumerate() {
        new_ids_by_old_id[*old_id] = id as u32;
    }

    // Reorder the parse states and update their references to reflect
    // the new ordering.
    table.states = old_ids_by_new_id
        .iter()
        .map(|old_id| {
            let mut state = LexState::default();
            mem::swap(&mut state, &mut table.states[*old_id]);
            for (_, advance_action) in &mut state.advance_actions {
                advance_action.state = new_ids_by_old_id[advance_action.state as usize];
            }
            if let Some(eof_action) = &mut state.eof_action {
                eof_action.state = new_ids_by_old_id[eof_action.state as usize];
            }
            state
        })
        .collect();

    // Update the parse table's lex state references
    for state in &mut parse_table.states {
        state.lex_state_id = new_ids_by_old_id[state.lex_state_id as usize];
        state.lex_state_id_after_extra = new_ids_by_old_id[state.lex_state_id_after_extra as usize];
    }
}

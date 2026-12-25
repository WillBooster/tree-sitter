// code-gauge-allow-file fileNcss -- the minimizer's passes share private helpers and state
use std::{
    cmp::Ordering,
    hash::{Hash, Hasher},
    mem,
};

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use log::debug;

use super::{SymbolIndexer, token_conflicts::TokenConflictMap};
use crate::{
    OptLevel,
    dedup::{SplitCriterion, split_state_id_groups},
    grammars::{LexicalGrammar, SyntaxGrammar, VariableType},
    name_roles::NameRoles,
    rules::{AliasMap, Symbol, SymbolType, TokenSet},
    strpool::StrPool,
    tables::{
        ActionList, ActionListId, GotoAction, ParseAction, ParseState, ParseStateEntries,
        ParseStateId, ParseTable,
    },
};

type NonterminalIndex = u32;

/// A [`Symbol`]'s position from [`SymbolIndexer::index`]. Positions follow [`Symbol`]'s
/// order, so keys sort like their symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SymbolKey(u32);

impl SymbolKey {
    #[inline]
    const fn new(indexer: SymbolIndexer, symbol: Symbol) -> Self {
        Self(indexer.index(symbol) as u32)
    }

    #[inline]
    const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline]
    const fn symbol(self, indexer: SymbolIndexer) -> Symbol {
        indexer.symbol(self.index())
    }
}

struct StateLists<T> {
    items: Vec<T>,
    /// Where each state's list starts in `items`, by state id, then where the last one ends.
    /// State `i`'s list is `items[starts[i]..starts[i + 1]]`.
    starts: Vec<u32>,
}

impl<T> StateLists<T> {
    fn collect<L, K>(lists: impl ExactSizeIterator<Item = L>, key: impl Fn(&T) -> K) -> Self
    where
        L: IntoIterator<Item = T>,
        K: Ord,
    {
        let mut starts = Vec::with_capacity(lists.len() + 1);
        starts.push(0);
        let mut items = Vec::new();
        for list in lists {
            let start = items.len();
            items.extend(list);
            items[start..].sort_unstable_by_key(&key);
            starts.push(items.len() as u32);
        }
        items.shrink_to_fit();
        Self { items, starts }
    }

    #[inline]
    fn get(&self, state: &ParseState) -> &[T] {
        let id = state.id as usize;
        let offsets = &self.starts[id..id + 2];
        &self.items[offsets[0] as usize..offsets[1] as usize]
    }
}

pub(super) struct KeywordMergeConstraints<'a> {
    pub(super) raw_keyword_pairs: &'a [(Symbol, Symbol)],
    pub(super) fallback_exclusions: Option<&'a TokenSet>,
    pub(super) always_substituted: TokenSet,
    pub(super) substituted_keywords: &'a TokenSet,
    pub(super) context_dependent: TokenSet,
}

#[expect(
    clippy::too_many_arguments,
    reason = "all parameters are required for parse table minimization"
)]
// code-gauge-allow functionParameterCount -- table minimization uses the distinct grammar, alias, keyword and role inputs from this generation
pub(super) fn minimize_parse_table(
    parse_table: &mut ParseTable,
    syntax_grammar: &SyntaxGrammar,
    lexical_grammar: &LexicalGrammar,
    simple_aliases: &AliasMap,
    token_conflict_map: &TokenConflictMap,
    keyword_constraints: &KeywordMergeConstraints<'_>,
    str_pool: &StrPool,
    name_roles: Option<&NameRoles>,
    optimizations: OptLevel,
) {
    let mut minimizer = Minimizer {
        parse_table,
        syntax_grammar,
        lexical_grammar,
        indexer: SymbolIndexer::new(syntax_grammar, lexical_grammar),
        token_conflict_map,
        keyword_constraints,
        simple_aliases,
        str_pool,
        end_sensitive_tokens: {
            let mut tokens = lexical_grammar.tokens_matching_empty();
            tokens.insert_all_terminals(&lexical_grammar.tokens_starting_with_nul());
            tokens
        },
        internal_merge_blockers: syntax_grammar
            .external_tokens
            .iter()
            .filter_map(|external| {
                let blockers = external.merge_blockers.as_deref()?;
                (!blockers.is_empty()).then_some((external.corresponding_internal_token?, blockers))
            })
            .collect(),
        contextual_keywords: contextual_keywords(syntax_grammar, name_roles),
    };
    if optimizations.contains(OptLevel::MergeStates) {
        minimizer.merge_compatible_states();
    }
    minimizer.remove_unit_reductions(name_roles);
    minimizer.remove_unused_states();
    minimizer.reorder_states_by_descending_size();
}

/// Word-aligned bitsets precomputed for `token_conflicts`, all indexed by terminal
/// index. `state_terminals` and `conflict_rows` are flattened two dimensional vectors:
/// row `i` spans `[i * row_words, (i + 1) * row_words)`.
struct ConflictBits {
    blocked_raw_imports: Vec<TokenSet>,
    row_words: usize,
    /// Per state: which terminals have entries
    state_terminals: Vec<u64>,
    /// Per state: which terminals it reserves
    reserved_rows: Vec<u64>,
    /// Every keyword, which the lexer reads as the word token where a state only reserves it.
    /// The lexer matches any other reserved token directly.
    keywords: Vec<u64>,
    word: Option<usize>,
    check_implicit_word_conflicts: Vec<bool>,
    states_with_context_dependent_keywords: Vec<bool>,
    /// Per token: which terminals it lexically conflicts with
    conflict_rows: Vec<u64>,
    implicit_word_rows: Vec<u64>,
    /// Tokens that are also external tokens that aren't mergeable.
    internal_external: Vec<u64>,
}

impl ConflictBits {
    // code-gauge-allow functionCognitiveComplexity -- builds each precomputed bitset in one pass over its source
    // code-gauge-allow functionNcss -- builds each precomputed bitset in one pass over its source
    fn new(minimizer: &Minimizer) -> Self {
        // Precompute word-aligned bitsets so `token_conflicts` can test a candidate
        // token against a whole state's terminals.
        //   - per state: which terminal indices have entries
        //   - per token: which terminal indices it lexically conflicts with
        let n_terminals = minimizer.lexical_grammar.variables.len();
        let row_words = n_terminals.div_ceil(64);
        let set = |bits: &mut [u64], index: usize| bits[index / 64] |= 1 << (index % 64);

        let states = &minimizer.parse_table.states;
        let state_terminals = terminal_rows(
            row_words,
            states
                .iter()
                .map(|state| state.terminal_entries.keys().copied()),
        );
        let reserved_rows = terminal_rows(
            row_words,
            states.iter().map(|state| state.reserved_words.terminals()),
        );
        let keywords = terminal_rows(
            row_words,
            [minimizer
                .keyword_constraints
                .substituted_keywords
                .terminals()],
        );

        let is_substituted = (0..n_terminals)
            .map(|index| {
                minimizer
                    .keyword_constraints
                    .substituted_keywords
                    .contains(Symbol::terminal(index))
            })
            .collect::<Vec<_>>();
        let word = minimizer
            .syntax_grammar
            .word_token
            .and_then(Symbol::terminal_index);
        let has_contextual_word_modes = minimizer
            .syntax_grammar
            .reserved_word_sets
            .iter()
            .any(|set| !set.is_empty())
            || minimizer
                .lexical_grammar
                .variables
                .iter()
                .any(|variable| variable.is_nonkeyword);
        let raw_word_mode_conflicts = (0..n_terminals)
            .map(|raw| {
                !is_substituted[raw]
                    && Some(raw) != word
                    && word.is_some_and(|word| {
                        let map = minimizer.token_conflict_map;
                        map.does_match_same_string(word, raw)
                            || (has_contextual_word_modes
                                && (map.does_overlap(word, raw) || map.does_overlap(raw, word)))
                    })
            })
            .collect::<Vec<_>>();
        let keyword_prefix_conflicts = |raw: usize, keyword: usize| {
            Some(raw) != word
                && !is_substituted[raw]
                && (minimizer
                    .token_conflict_map
                    .wins_shared_valid_continuation(keyword, raw)
                    || minimizer.token_conflict_map.does_match_prefix(keyword, raw)
                    || minimizer
                        .token_conflict_map
                        .wins_prefix_by_precedence(raw, keyword)
                    || (minimizer.lexical_grammar.variables[raw].implicit_precedence
                        < crate::grammars::LITERAL_IMPLICIT_PRECEDENCE
                        && minimizer.token_conflict_map.does_match_prefix(raw, keyword)))
        };
        let changes_word_mode = |raw: usize, keyword: usize| {
            let map = minimizer.token_conflict_map;
            raw_word_mode_conflicts[raw]
                && !map.does_match_same_string(raw, keyword)
                && !map.does_match_same_string(keyword, raw)
                && word.is_some_and(|word| !map.has_same_conflict_status(keyword, word, raw))
        };
        let mut conflict_rows = vec![0u64; n_terminals * row_words];
        let mut implicit_word_rows = vec![0u64; n_terminals * row_words];
        for i in 0..n_terminals {
            let base = i * row_words;
            let row = &mut conflict_rows[base..base + row_words];
            let word_row = &mut implicit_word_rows[base..base + row_words];
            for j in 0..n_terminals {
                let raw_prefix = (is_substituted[i] && keyword_prefix_conflicts(j, i))
                    || (is_substituted[j] && keyword_prefix_conflicts(i, j));
                let word_follow_conflict = word == Some(i)
                    && !minimizer.lexical_grammar.variables[j].is_immediate
                    && minimizer
                        .token_conflict_map
                        .matches_shared_valid_continuation(i, j);
                if raw_prefix
                    || word_follow_conflict
                    || minimizer.token_conflict_map.does_conflict(i, j)
                {
                    set(row, j);
                }
                if (is_substituted[i] && changes_word_mode(j, i))
                    || (is_substituted[j] && changes_word_mode(i, j))
                {
                    set(word_row, j);
                }
            }
        }

        let blocked_raw_imports = Self::blocked_raw_imports(minimizer, &state_terminals);

        let mut internal_external = vec![0u64; row_words];
        for external in &minimizer.syntax_grammar.external_tokens {
            if external.merge_blockers.is_none()
                && let Some(index) = external
                    .corresponding_internal_token
                    .and_then(Symbol::terminal_index)
            {
                set(&mut internal_external, index);
            }
        }

        Self {
            row_words,
            blocked_raw_imports,
            state_terminals,
            reserved_rows,
            keywords,
            word,
            check_implicit_word_conflicts: states
                .iter()
                .map(|state| {
                    !minimizer.lexes_word(state)
                        && minimizer
                            .keyword_constraints
                            .fallback_exclusions
                            .is_none_or(|excluded| {
                                state
                                    .terminal_entries
                                    .keys()
                                    .any(|token| excluded.contains(*token))
                            })
                })
                .collect(),
            states_with_context_dependent_keywords: minimizer
                .parse_table
                .states
                .iter()
                .map(|state| {
                    state.terminal_entries.keys().any(|&symbol| {
                        minimizer
                            .keyword_constraints
                            .context_dependent
                            .contains(symbol)
                    })
                })
                .collect(),
            conflict_rows,
            implicit_word_rows,
            internal_external,
        }
    }

    /// An unsafe pair retains its raw keyword when both tokens are present without
    /// the identifier. Importing the first such partner would remove the keyword's
    /// word boundary in a context that previously checked it.
    fn blocked_raw_imports(minimizer: &Minimizer, present: &[u64]) -> Vec<TokenSet> {
        if minimizer.keyword_constraints.fallback_exclusions.is_none() {
            return Vec::new();
        }
        let word = minimizer.syntax_grammar.word_token.unwrap();
        let terminals = minimizer.lexical_grammar.variables.len();
        let mut partners = vec![TokenSet::new(); terminals];
        for &(keyword, raw) in minimizer.keyword_constraints.raw_keyword_pairs {
            partners[keyword.index as usize].insert(raw);
        }
        minimizer
            .parse_table
            .states
            .iter()
            .zip(present.chunks_exact(terminals.div_ceil(64)))
            .map(|(state, row)| {
                let mut blocked = TokenSet::new();
                if !state.terminal_entries.contains_key(word) {
                    for keyword in state
                        .terminal_entries
                        .keys()
                        .filter_map(|s| s.terminal_index())
                    {
                        let raw = &partners[keyword];
                        if !raw.is_empty()
                            && !raw
                                .terminal_bits_words()
                                .iter()
                                .zip(row)
                                .any(|(a, b)| a & b != 0)
                        {
                            blocked.insert_all(raw);
                        }
                    }
                }
                blocked
            })
            .collect()
    }

    #[inline]
    fn get_conflict_row(&self, token: usize) -> &[u64] {
        let base = token * self.row_words;
        &self.conflict_rows[base..base + self.row_words]
    }

    #[inline]
    fn get_implicit_word_row(&self, token: usize) -> &[u64] {
        let base = token * self.row_words;
        &self.implicit_word_rows[base..base + self.row_words]
    }

    #[inline]
    fn get_state_row(&self, state: usize) -> &[u64] {
        let base = state * self.row_words;
        &self.state_terminals[base..base + self.row_words]
    }

    fn accepts_word(&self, state: usize) -> bool {
        self.word
            .is_some_and(|word| self.get_state_row(state)[word / 64] & (1 << (word % 64)) != 0)
    }

    #[inline]
    fn get_reserved_row(&self, state: usize) -> &[u64] {
        let base = state * self.row_words;
        &self.reserved_rows[base..base + self.row_words]
    }

    /// Whether either state would lex its valid input differently after the merge, which
    /// reserves every token that either state reserves.
    fn reservations_conflict(&self, state1: usize, state2: usize) -> bool {
        self.reserves_beyond(self.get_reserved_row(state1), state2)
            || self.reserves_beyond(self.get_reserved_row(state2), state1)
    }

    /// Whether also reserving `reserved` changes how `state` lexes its valid input: the lexer
    /// returns a reserved keyword in place of the word token, and matches any other reserved
    /// token alongside the state's own tokens.
    fn reserves_beyond(&self, reserved: &[u64], state: usize) -> bool {
        let state_present = self.get_state_row(state);
        let accepts_word = self.accepts_word(state);
        reserved
            .iter()
            .zip(state_present)
            .zip(self.get_reserved_row(state))
            .zip(&self.keywords)
            .enumerate()
            .any(|(w, (((&reserved, &present), &own), &keywords))| {
                let added = reserved & !(present | own);
                (accepts_word && added & keywords != 0)
                    || self.any_conflicts(w, added & !keywords, state_present)
            })
    }

    /// Whether `present` holds a terminal that conflicts with one of the `w`th word of
    /// `tokens`.
    fn any_conflicts(&self, w: usize, mut tokens: u64, present: &[u64]) -> bool {
        while tokens != 0 {
            let token = w * 64 + tokens.trailing_zeros() as usize;
            if self
                .get_conflict_row(token)
                .iter()
                .zip(present)
                .any(|(&conflicts, &present)| conflicts & present != 0)
            {
                return true;
            }
            tokens &= tokens - 1;
        }
        false
    }
}

fn contextual_keywords(grammar: &SyntaxGrammar, name_roles: Option<&NameRoles>) -> TokenSet {
    let sets = &grammar.reserved_word_sets;
    if name_roles.is_none_or(|roles| roles.guarded_uses.is_empty()) {
        return TokenSet::new();
    }
    sets.iter()
        .flat_map(TokenSet::iter)
        .filter(|&keyword| !sets.iter().all(|set| set.contains(keyword)))
        .collect()
}

/// The first pass of [`Minimizer::merge_compatible_states`]: splits states whose terminal
/// entries can't be merged.
struct ConflictPass<'min, 'a> {
    minimizer: &'min Minimizer<'a>,
    entry_maps: StateLists<(SymbolKey, ActionListId)>,
    bits: ConflictBits,
    /// A hash of each state's reserved words and terminal entries, apart from its shift
    /// targets, whose groups change as groups split.
    static_signatures: Vec<u64>,
    shift_maps: &'min StateLists<(SymbolKey, ParseStateId)>,
    kept: KeptStates,
}

impl<'min, 'a> ConflictPass<'min, 'a> {
    fn new(
        minimizer: &'min Minimizer<'a>,
        shift_maps: &'min StateLists<(SymbolKey, ParseStateId)>,
    ) -> Self {
        // Precompute sorted terminal entry references for merge-join in states_conflict.
        // entry_maps.get(state)[i] = (symbol_key, action_list_id). Keys are symbol positions
        // for easy comparison.
        let entry_maps = StateLists::collect(
            minimizer.parse_table.states.iter().map(|state| {
                state
                    .terminal_entries
                    .iter()
                    .map(|(sym, id)| (SymbolKey::new(minimizer.indexer, *sym), *id))
            }),
            |&(key, _)| key,
        );

        // Hash each state's terminal entries once, apart from its shift targets, whose groups
        // change as groups split.
        let static_signatures = minimizer
            .parse_table
            .states
            .iter()
            .map(|state| {
                let mut hasher = FxHasher::default();
                state.reserved_words.hash(&mut hasher);
                for &(key, id) in entry_maps.get(state) {
                    key.0.hash(&mut hasher);
                    for action in minimizer.parse_table.action_lists.get(id) {
                        match *action {
                            ParseAction::Shift { starts_extra, .. } => {
                                starts_extra.hash(&mut hasher);
                            }
                            action => action.hash(&mut hasher),
                        }
                    }
                }
                hasher.finish()
            })
            .collect::<Vec<_>>();

        let bits = ConflictBits::new(minimizer);
        let kept = KeptStates::new(minimizer.indexer, bits.row_words);
        Self {
            minimizer,
            entry_maps,
            bits,
            static_signatures,
            shift_maps,
            kept,
        }
    }

    fn has_token(&self, state: &ParseState, key: SymbolKey) -> bool {
        if let Some(index) = key.symbol(self.minimizer.indexer).terminal_index() {
            let row = self.bits.get_state_row(state.id as usize);
            row[index / 64] & (1 << (index % 64)) != 0
        } else {
            self.entry_maps
                .get(state)
                .binary_search_by_key(&key, |&(key, _)| key)
                .is_ok()
        }
    }

    fn can_take(&self, target: &ParseState, entry: (SymbolKey, ActionListId)) -> bool {
        self.has_token(target, entry.0)
            || self
                .minimizer
                .token_conflicts(target, &self.bits, self.entry_maps.get(target), entry)
                .is_none()
    }

    fn compatible_with_merged(
        &self,
        kept_states: &mut KeptStates,
        state: &ParseState,
        kept: &[u32],
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        let states = &self.minimizer.parse_table.states;
        for &(key, action_list) in self.entry_maps.get(state) {
            let token = kept_states.tokens[key.index()];
            if let Some(kept_action_list) = token.action_list
                && self
                    .minimizer
                    .entries_conflict(kept_action_list, action_list, group_ids_by_state_id)
                    .is_some()
            {
                return false;
            }
            if (token.count as usize) < kept.len()
                && !kept_states.addable_to_all((key, action_list), kept, |kept_id| {
                    self.can_take(&states[kept_id as usize], (key, action_list))
                })
            {
                return false;
            }
        }
        kept_states.merged_tokens.iter().all(|&key| {
            self.can_take(
                state,
                (key, kept_states.tokens[key.index()].action_list.unwrap()),
            )
        })
    }
}

/// What the states kept so far in a group of the conflict pass have in common, to check a state
/// against all of them at once. Kept states never need to be split from each other, so any two
/// agree on every token they share, and one entry per token stands for all of them.
#[derive(Default)]
struct KeptStates {
    tokens: Vec<KeptToken>,
    merged_count: usize,
    merged_tokens: Vec<SymbolKey>,
    checked_tokens: Vec<SymbolKey>,
    /// The terminals that any kept state has entries for.
    present: Vec<u64>,
    /// The terminals that any kept state reserves.
    reserved: Vec<u64>,
    /// The terminals that every kept state has entries for or reserves.
    covered: Vec<u64>,
    /// The terminals that every kept state accepting the word token has entries for or
    /// reserves.
    covered_by_word_states: Vec<u64>,
}

#[derive(Clone, Copy, Default)]
struct KeptToken {
    action_list: Option<ActionListId>,
    count: u32,
    addable: Option<(ActionListId, Addable)>,
}

/// Whether a token can be added to the kept states that lack it, as far as they've been
/// checked, in order.
#[derive(Clone, Copy)]
enum Addable {
    UpTo(u32),
    Blocked,
}

impl KeptStates {
    fn new(indexer: SymbolIndexer, row_words: usize) -> Self {
        Self {
            tokens: vec![KeptToken::default(); indexer.token_count() as usize],
            merged_count: 0,
            merged_tokens: Vec::new(),
            checked_tokens: Vec::new(),
            present: vec![0; row_words],
            reserved: vec![0; row_words],
            covered: vec![u64::MAX; row_words],
            covered_by_word_states: vec![u64::MAX; row_words],
        }
    }

    fn clear(&mut self) {
        for key in self
            .merged_tokens
            .drain(..)
            .chain(self.checked_tokens.drain(..))
        {
            self.tokens[key.index()] = KeptToken::default();
        }
        self.merged_count = 0;
        self.present.fill(0);
        self.reserved.fill(0);
        self.covered.fill(u64::MAX);
        self.covered_by_word_states.fill(u64::MAX);
    }

    fn merge(
        &mut self,
        kept: &[u32],
        states: &[ParseState],
        entry_maps: &StateLists<(SymbolKey, ActionListId)>,
        bits: &ConflictBits,
    ) {
        for &state_id in &kept[self.merged_count..] {
            let state_id = state_id as usize;
            let accepts_word = bits.accepts_word(state_id);
            for (w, (&present, &reserved)) in bits
                .get_state_row(state_id)
                .iter()
                .zip(bits.get_reserved_row(state_id))
                .enumerate()
            {
                self.present[w] |= present;
                self.reserved[w] |= reserved;
                self.covered[w] &= present | reserved;
                if accepts_word {
                    self.covered_by_word_states[w] &= present | reserved;
                }
            }
        }
        for &state_id in &kept[self.merged_count..] {
            for &(key, action_list) in entry_maps.get(&states[state_id as usize]) {
                let token = &mut self.tokens[key.index()];
                if token.action_list.is_none() {
                    token.action_list = Some(action_list);
                    self.merged_tokens.push(key);
                }
                token.count += 1;
            }
        }
        self.merged_count = kept.len();
    }

    /// Whether [`ConflictBits::reservations_conflict`] may hold for `state` and a kept state.
    /// It holds whenever this does not.
    fn reservations_conflict(&self, bits: &ConflictBits, state: usize) -> bool {
        bits.reserves_beyond(&self.reserved, state)
            || bits
                .get_reserved_row(state)
                .iter()
                .zip(&self.covered)
                .zip(&self.covered_by_word_states)
                .zip(&bits.keywords)
                .enumerate()
                .any(
                    |(w, (((&reserved, &covered), &covered_by_word_states), &keywords))| {
                        reserved & keywords & !covered_by_word_states != 0
                            || bits.any_conflicts(w, reserved & !keywords & !covered, &self.present)
                    },
                )
    }

    /// Cache the check for the most recent action list proposed for each token.
    fn addable_to_all(
        &mut self,
        (key, actions): (SymbolKey, ActionListId),
        kept: &[u32],
        mut can_take: impl FnMut(u32) -> bool,
    ) -> bool {
        let token = &mut self.tokens[key.index()];
        let checked = match token.addable {
            Some((previous, Addable::Blocked)) if previous == actions => return false,
            Some((previous, Addable::UpTo(checked))) if previous == actions => checked,
            Some(_) => 0,
            None => {
                self.checked_tokens.push(key);
                0
            }
        };
        for &kept_id in &kept[checked as usize..] {
            if !can_take(kept_id) {
                token.addable = Some((actions, Addable::Blocked));
                return false;
            }
        }
        token.addable = Some((actions, Addable::UpTo(kept.len() as u32)));
        true
    }
}

impl SplitCriterion<ParseState> for ConflictPass<'_, '_> {
    fn should_split(
        &mut self,
        left: &ParseState,
        right: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        if self
            .bits
            .reservations_conflict(left.id as usize, right.id as usize)
        {
            debug!(
                "split states {} {} - merging changes how one lexes its reserved words",
                left.id, right.id,
            );
            return true;
        }

        self.minimizer.states_conflict(
            left,
            right,
            group_ids_by_state_id,
            &self.entry_maps,
            &self.bits,
        )
    }

    fn signature(
        &mut self,
        state: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> Option<u64> {
        let mut hasher = FxHasher::default();
        self.static_signatures[state.id as usize].hash(&mut hasher);
        for &(_, successor) in self.shift_maps.get(state) {
            group_ids_by_state_id[successor as usize].hash(&mut hasher);
        }
        Some(hasher.finish())
    }

    /// Whether two states have the same reserved words and terminal entries, with shift
    /// targets compared by group. Then [`Minimizer::states_conflict`] never separates them,
    /// and separates either from exactly the same states.
    fn equivalent(
        &mut self,
        left: &ParseState,
        right: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        let entries1 = self.entry_maps.get(left);
        let entries2 = self.entry_maps.get(right);
        left.reserved_words == right.reserved_words
            && entries1.len() == entries2.len()
            && entries1
                .iter()
                .zip(entries2)
                .all(|(&(key1, id1), &(key2, id2))| {
                    key1 == key2
                        && self
                            .minimizer
                            .entries_conflict(id1, id2, group_ids_by_state_id)
                            .is_none()
                })
    }

    fn start_group(&mut self) {
        self.kept.clear();
    }

    /// Checks `state` against what the kept states have in common, which covers everything
    /// [`Minimizer::states_conflict`] compares:
    /// - the tokens `state` shares with kept states, whose entries all agree.
    /// - `state`'s tokens that some kept state lacks, which must be addable to it.
    /// - the kept states' tokens that `state` lacks, which must be addable to `state`.
    fn compatible_with_all(
        &mut self,
        state: &ParseState,
        kept: &[u32],
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        self.kept.merge(
            kept,
            &self.minimizer.parse_table.states,
            &self.entry_maps,
            &self.bits,
        );
        if self
            .kept
            .reservations_conflict(&self.bits, state.id as usize)
        {
            return false;
        }
        // The check reads the rest of `self` while it updates the scratch.
        let mut kept_states = mem::take(&mut self.kept);
        let compatible =
            self.compatible_with_merged(&mut kept_states, state, kept, group_ids_by_state_id);
        self.kept = kept_states;
        compatible
    }
}

/// The second pass of [`Minimizer::merge_compatible_states`], repeated until nothing splits:
/// splits states whose successors are in different groups.
struct SuccessorPass<'min, 'a> {
    minimizer: &'min Minimizer<'a>,
    shift_maps: StateLists<(SymbolKey, ParseStateId)>,
    nonterminal_maps: StateLists<(NonterminalIndex, GotoAction)>,
}

impl<'min, 'a> SuccessorPass<'min, 'a> {
    fn new(
        minimizer: &'min Minimizer<'a>,
        shift_maps: StateLists<(SymbolKey, ParseStateId)>,
    ) -> Self {
        // Store only the symbol index: all nonterminal entries share the same kind,
        // so index alone is sufficient for sorting and comparison.
        let nonterminal_maps = StateLists::collect(
            minimizer.parse_table.states.iter().map(|state| {
                state.nonterminal_entries.iter().map(|(sym, action)| {
                    let Some(index) = sym.non_terminal_index() else {
                        unreachable!();
                    };
                    (index as u32, *action)
                })
            }),
            |&(index, _)| index,
        );

        Self {
            minimizer,
            shift_maps,
            nonterminal_maps,
        }
    }
}

impl SplitCriterion<ParseState> for SuccessorPass<'_, '_> {
    fn should_split(
        &mut self,
        left: &ParseState,
        right: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        self.minimizer.state_successors_differ(
            left,
            right,
            group_ids_by_state_id,
            &self.shift_maps,
            &self.nonterminal_maps,
        )
    }

    fn signature(
        &mut self,
        state: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> Option<u64> {
        let mut hasher = FxHasher::default();
        for &(key, successor) in self.shift_maps.get(state) {
            (key.0, group_ids_by_state_id[successor as usize]).hash(&mut hasher);
        }
        for &(index, action) in self.nonterminal_maps.get(state) {
            let group = match action {
                GotoAction::Goto(successor) => Some(group_ids_by_state_id[successor as usize]),
                GotoAction::ShiftExtra => None,
            };
            (index, group).hash(&mut hasher);
        }
        Some(hasher.finish())
    }

    /// Whether two states shift and go to on the same symbols, with successors in the same
    /// groups. Then [`Minimizer::state_successors_differ`] never separates them, and separates
    /// either from exactly the same states.
    fn equivalent(
        &mut self,
        left: &ParseState,
        right: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
    ) -> bool {
        let shifts1 = self.shift_maps.get(left);
        let shifts2 = self.shift_maps.get(right);
        let gotos1 = self.nonterminal_maps.get(left);
        let gotos2 = self.nonterminal_maps.get(right);
        shifts1
            .iter()
            .map(|(key, _)| key)
            .eq(shifts2.iter().map(|(key, _)| key))
            && gotos1
                .iter()
                .map(|(index, _)| index)
                .eq(gotos2.iter().map(|(index, _)| index))
            && !self.minimizer.state_successors_differ(
                left,
                right,
                group_ids_by_state_id,
                &self.shift_maps,
                &self.nonterminal_maps,
            )
    }
}

/// Why two states can't be merged: either their entries for a token differ, or a token that
/// only one of them has can't be added to the other.
#[derive(Clone, Copy)]
enum Conflict {
    ActionCounts,
    SplitSuccessors(ParseStateId, ParseStateId),
    UnequalActions,
    EndOfNonTerminalExtra,
    EndSensitiveToken,
    ExternalToken,
    InternalExternalToken,
    KeywordLexMode,
    Lexical(usize),
}

struct Minimizer<'a> {
    parse_table: &'a mut ParseTable,
    syntax_grammar: &'a SyntaxGrammar,
    lexical_grammar: &'a LexicalGrammar,
    indexer: SymbolIndexer,
    token_conflict_map: &'a TokenConflictMap,
    keyword_constraints: &'a KeywordMergeConstraints<'a>,
    simple_aliases: &'a AliasMap,
    str_pool: &'a StrPool,
    /// The tokens that lex differently at the end of input once `End` shares their state: a token
    /// that can match the empty string completes there instead of `End`, and one starting with
    /// exactly `'\0'` matches the end of input only in a lex state without `End` (see
    /// `add_standalone_nul_eof`). `End` conflicts with these and with no other token.
    end_sensitive_tokens: TokenSet,
    /// The nonempty [`ExternalToken::merge_blockers`] of tokens that are both internal and
    /// external, by their internal token.
    internal_merge_blockers: FxHashMap<Symbol, &'a [Symbol]>,
    /// The words that only some of the declared sets reserve, in a grammar with guarded names.
    ///
    /// The parser retries a keyword that a guard rejects as the word token unless the state
    /// reserves it. The reserved words of a state do not tell whether every use of the word token
    /// in it reserves the keyword, because `ParseTableBuilder` keeps only one set per state, so
    /// merged states that accept such a keyword must not reserve it.
    contextual_keywords: TokenSet,
}

impl Minimizer<'_> {
    /// Whether the state's lexer reads the word token, for the word token itself or for a
    /// keyword that it replaces.
    fn lexes_word(&self, state: &ParseState) -> bool {
        let constraints = self.keyword_constraints;
        state.terminal_entries.keys().any(|&token| {
            Some(token) == self.syntax_grammar.word_token
                || constraints.always_substituted.contains(token)
        }) || state
            .reserved_words
            .iter()
            .any(|token| constraints.substituted_keywords.contains(token))
    }

    // code-gauge-allow functionCognitiveComplexity -- goto and shift chains share the same per-state positions and action-list identities through each rewrite
    // code-gauge-allow functionNcss -- all rewrites of the state must converge before publishing its action lists
    fn remove_unit_reductions(&mut self, name_roles: Option<&NameRoles>) {
        let retained_symbols = self.retained_reduction_symbols(name_roles);
        let unit_reduction_symbols_by_state = self.unit_reductions(&retained_symbols);
        if unit_reduction_symbols_by_state.is_empty() {
            return;
        }

        let mut action_list_ids = FxHashMap::default();
        let indexer = self.indexer;
        let mut positions = vec![None; indexer.symbol_count() as usize];
        for state_index in 0..self.parse_table.states.len() {
            set_positions(
                &self.parse_table.states[state_index].nonterminal_entries,
                &mut positions,
                indexer,
            );
            let nonterminal_action = |state: &ParseState, symbol: Symbol| {
                positions[indexer.index(symbol)].map(|position| {
                    let (entry_symbol, action) =
                        state.nonterminal_entries.get_index(position).unwrap();
                    debug_assert_eq!(*entry_symbol, symbol);
                    *action
                })
            };
            let mut done = false;
            while !done {
                done = true;
                let ParseTable {
                    states,
                    action_lists,
                    ..
                } = self.parse_table;
                let state = &mut states[state_index];

                state.update_nonterminal_references(|other_state_id, state| {
                    unit_reduction_symbols_by_state.get(&other_state_id).map_or(
                        other_state_id,
                        |symbol| {
                            done = false;
                            match nonterminal_action(state, *symbol) {
                                Some(GotoAction::Goto(state_id)) => state_id,
                                _ => other_state_id,
                            }
                        },
                    )
                });

                for i in 0..state.terminal_entries.len() {
                    let old_id = state.terminal_entries.get_index(i).unwrap().1;
                    let mut actions = ActionList::from_slice(action_lists.get(*old_id));
                    let mut changed = false;
                    for action in &mut *actions {
                        // A Shift onto a unit-reduction state (one whose only action reduces a
                        // single `symbol`) can skip it. Shift then reduce then goto is equivalent
                        // to shifting straight to the the goto target for `symbol` in this case.
                        if let ParseAction::Shift { state: target, .. } = action
                            && let Some(symbol) = unit_reduction_symbols_by_state.get(target)
                            && let Some(GotoAction::Goto(new_target)) =
                                nonterminal_action(state, *symbol)
                            && new_target != *target
                        {
                            *target = new_target;
                            changed = true;
                            done = false;
                        }
                    }
                    if changed {
                        let index = action_lists.intern(&mut action_list_ids, actions);
                        *state.terminal_entries.get_index_mut(i).unwrap().1 =
                            ActionListId::new(index, old_id.reusable());
                    }
                }
            }
            for symbol in self.parse_table.states[state_index]
                .nonterminal_entries
                .keys()
            {
                positions[indexer.index(*symbol)] = None;
            }
        }
    }

    fn unit_reductions(&self, retained_symbols: &FxHashSet<Symbol>) -> FxHashMap<u32, Symbol> {
        let mut unit_reduction_symbols_by_state = FxHashMap::default();
        'states: for (i, state) in self.parse_table.states.iter().enumerate() {
            if state.has_eof_gated_reduce {
                continue;
            }
            let mut unit_reduction_symbol = None;
            for action in state
                .terminal_entries
                .values()
                .flat_map(|id| self.parse_table.action_lists.get(*id))
            {
                match action {
                    ParseAction::ShiftExtra => {}
                    ParseAction::Reduce {
                        child_count: 1,
                        production_id: 0,
                        dynamic_precedence: 0,
                        symbol,
                        ..
                    } if !self.simple_aliases.contains_key(symbol)
                        && !self.syntax_grammar.supertype_symbols.contains(symbol)
                        && !self.syntax_grammar.extra_symbols.contains(symbol)
                        && !retained_symbols.contains(symbol)
                        && matches!(symbol.non_terminal_index(), Some(index)
                                if self.syntax_grammar.variables[index].kind
                                    != VariableType::Named
                        )
                        && (unit_reduction_symbol.is_none()
                            || unit_reduction_symbol == Some(symbol)) =>
                    {
                        unit_reduction_symbol = Some(symbol);
                    }
                    _ => continue 'states,
                }
            }

            if let Some(symbol) = unit_reduction_symbol {
                unit_reduction_symbols_by_state.insert(i as u32, *symbol);
            }
        }
        unit_reduction_symbols_by_state
    }

    fn retained_reduction_symbols(&self, name_roles: Option<&NameRoles>) -> FxHashSet<Symbol> {
        let mut retained_symbols = FxHashSet::default();
        if let Some(profile) = name_roles {
            let names = profile.referenced_rules();
            retained_symbols.extend(self.syntax_grammar.variables.iter().enumerate().filter_map(
                |(index, rule)| {
                    names
                        .contains(self.str_pool.resolve(rule.name))
                        .then_some(Symbol::non_terminal(index))
                },
            ));
        }
        // Include the productions that inlining appends, where an inlined step's alias is copied
        // onto the symbols that replace it.
        retained_symbols.extend(
            self.syntax_grammar
                .steps
                .iter()
                .filter(|step| step.alias().is_some())
                .map(|step| step.symbol()),
        );
        retained_symbols
    }

    // code-gauge-allow functionNcss -- grouping states, ordering the groups, and building merged states are one pass over the groups
    fn merge_compatible_states(&mut self) {
        let core_count = 1 + self
            .parse_table
            .states
            .iter()
            .map(|state| state.core_id)
            .max()
            .unwrap();

        // Initially group the states by their parse item set core.
        let mut group_ids_by_state_id = Vec::with_capacity(self.parse_table.states.len());
        // Pre-allocate for the maximum possible number of groups (one per state) to
        // avoid reallocs as split_state_id_groups pushes new groups.
        let mut state_ids_by_group_id = Vec::with_capacity(self.parse_table.states.len());
        state_ids_by_group_id.resize(core_count as usize, Vec::new());
        for (i, state) in self.parse_table.states.iter().enumerate() {
            state_ids_by_group_id[state.core_id as usize].push(i as u32);
            group_ids_by_state_id.push(state.core_id);
        }

        // Precompute per-state sorted shift actions, for both passes.
        // State actions are stable across loop iterations; only group assignments change.
        // Keys are symbol positions, for single-instruction comparison.
        let shift_maps = StateLists::collect(
            self.parse_table.states.iter().map(|state| {
                state.terminal_entries.iter().filter_map(|(sym, entry)| {
                    let action = self.parse_table.action_lists.get(*entry).last()?;
                    if let ParseAction::Shift { state: s, .. } = action {
                        Some((SymbolKey::new(self.indexer, *sym), *s))
                    } else {
                        None
                    }
                })
            }),
            |&(key, _)| key,
        );

        let mut conflict_pass = ConflictPass::new(self, &shift_maps);
        split_state_id_groups(
            &self.parse_table.states,
            &mut state_ids_by_group_id,
            &mut group_ids_by_state_id,
            0,
            &mut conflict_pass,
        );
        drop(conflict_pass); // The rest only looks at successors.

        let mut successor_pass = SuccessorPass::new(self, shift_maps);

        while split_state_id_groups(
            &self.parse_table.states,
            &mut state_ids_by_group_id,
            &mut group_ids_by_state_id,
            0,
            &mut successor_pass,
        ) {}
        drop(successor_pass);

        let error_group_index = state_ids_by_group_id
            .iter()
            .position(|g| g.contains(&0))
            .unwrap();
        let start_group_index = state_ids_by_group_id
            .iter()
            .position(|g| g.contains(&1))
            .unwrap();
        state_ids_by_group_id.swap(error_group_index, 0);
        state_ids_by_group_id.swap(start_group_index, 1);

        // Create a list of new parse states: one state for each group of old states.
        let mut new_states = Vec::with_capacity(state_ids_by_group_id.len());
        // Scratch for merging: the position of each symbol's entry in the new state, by
        // `SymbolIndexer::index`.
        let mut positions = vec![None; self.indexer.symbol_count() as usize];
        for state_ids in &state_ids_by_group_id {
            // Initialize the new state based on the first old state in the group.
            let mut parse_state = mem::take(&mut self.parse_table.states[state_ids[0] as usize]);
            set_positions(&parse_state.terminal_entries, &mut positions, self.indexer);
            set_positions(
                &parse_state.nonterminal_entries,
                &mut positions,
                self.indexer,
            );

            // Extend the new state with all of the actions from the other old states
            // in the group.
            for state_id in &state_ids[1..] {
                let other_parse_state = mem::take(&mut self.parse_table.states[*state_id as usize]);
                merge_state(
                    &mut parse_state,
                    other_parse_state,
                    &mut positions,
                    self.indexer,
                );
            }
            let accepts_word = self
                .syntax_grammar
                .word_token
                .is_some_and(|word| parse_state.terminal_entries.contains_key(word));
            if state_ids.len() > 1 && accepts_word {
                for keyword in self.contextual_keywords.iter() {
                    if parse_state.terminal_entries.contains_key(keyword) {
                        parse_state.reserved_words.remove(keyword);
                    }
                }
            }

            for symbol in parse_state
                .terminal_entries
                .keys()
                .chain(parse_state.nonterminal_entries.keys())
            {
                positions[self.indexer.index(*symbol)] = None;
            }

            // Update the new state's outgoing references using the new grouping.
            parse_state.update_nonterminal_references(|state_id, _| {
                group_ids_by_state_id[state_id as usize]
            });
            new_states.push(parse_state);
        }

        self.parse_table.states = new_states;
        self.parse_table
            .remap_terminal_references(|state_id| group_ids_by_state_id[state_id as usize]);
    }

    fn states_conflict(
        &self,
        state1: &ParseState,
        state2: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
        entry_maps: &StateLists<(SymbolKey, ActionListId)>,
        bits: &ConflictBits,
    ) -> bool {
        let entries1 = entry_maps.get(state1);
        let entries2 = entry_maps.get(state2);
        let len1 = entries1.len();
        let len2 = entries2.len();
        let mut i = 0;
        let mut j = 0;
        while i < len1 || j < len2 {
            // SAFETY: each branch only accesses entries1[i] when i < len1
            // and entries2[j] when j < len2, both of which hold by construction.
            let ord = if i < len1 && j < len2 {
                unsafe { entries1.get_unchecked(i) }
                    .0
                    .cmp(&unsafe { entries2.get_unchecked(j) }.0)
            } else if i < len1 {
                Ordering::Less
            } else {
                Ordering::Greater
            };
            match ord {
                Ordering::Equal => {
                    // SAFETY: Equal is only reachable when i < len1 && j < len2.
                    let e1 = unsafe { entries1.get_unchecked(i) };
                    let e2 = unsafe { entries2.get_unchecked(j) };
                    if let Some(conflict) = self.entries_conflict(e1.1, e2.1, group_ids_by_state_id)
                    {
                        self.log_conflict(state1.id, state2.id, e1.0, conflict);
                        return true;
                    }
                    i += 1;
                    j += 1;
                }
                Ordering::Less => {
                    // SAFETY: Less is only reachable when i < len1.
                    let e1 = unsafe { entries1.get_unchecked(i) };
                    if let Some(conflict) = self.token_conflicts(state2, bits, entries2, *e1) {
                        self.log_conflict(state1.id, state2.id, e1.0, conflict);
                        return true;
                    }
                    i += 1;
                }
                Ordering::Greater => {
                    // SAFETY: Greater is only reachable when j < len2.
                    let e2 = unsafe { entries2.get_unchecked(j) };
                    if let Some(conflict) = self.token_conflicts(state1, bits, entries1, *e2) {
                        self.log_conflict(state1.id, state2.id, e2.0, conflict);
                        return true;
                    }
                    j += 1;
                }
            }
        }
        false
    }

    fn state_successors_differ(
        &self,
        state1: &ParseState,
        state2: &ParseState,
        group_ids_by_state_id: &[ParseStateId],
        shift_maps: &StateLists<(SymbolKey, ParseStateId)>,
        nonterminal_maps: &StateLists<(NonterminalIndex, GotoAction)>,
    ) -> bool {
        let shifts1 = shift_maps.get(state1);
        let shifts2 = shift_maps.get(state2);
        let mut i = 0;
        let mut j = 0;
        while i < shifts1.len() && j < shifts2.len() {
            // SAFETY: loop condition ensures i < shifts1.len() and j < shifts2.len().
            let (k1, s1) = *unsafe { shifts1.get_unchecked(i) };
            let (k2, s2) = *unsafe { shifts2.get_unchecked(j) };
            match k1.cmp(&k2) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    let group1 = group_ids_by_state_id[s1 as usize];
                    let group2 = group_ids_by_state_id[s2 as usize];
                    if group1 != group2 {
                        debug!(
                            "split states {} {} - successors for {} are split: {s1} {s2}",
                            state1.id,
                            state2.id,
                            self.symbol_name(k1.symbol(self.indexer)),
                        );
                        return true;
                    }
                    i += 1;
                    j += 1;
                }
            }
        }

        let nonterms1 = nonterminal_maps.get(state1);
        let nonterms2 = nonterminal_maps.get(state2);
        let mut i = 0;
        let mut j = 0;
        while i < nonterms1.len() && j < nonterms2.len() {
            // SAFETY: loop condition ensures i < nonterms1.len() and j < nonterms2.len().
            let (idx1, s1) = *unsafe { nonterms1.get_unchecked(i) };
            let (idx2, s2) = *unsafe { nonterms2.get_unchecked(j) };
            match idx1.cmp(&idx2) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    match (s1, s2) {
                        (GotoAction::ShiftExtra, GotoAction::ShiftExtra) => {}
                        (GotoAction::Goto(s1), GotoAction::Goto(s2)) => {
                            let group1 = group_ids_by_state_id[s1 as usize];
                            let group2 = group_ids_by_state_id[s2 as usize];
                            if group1 != group2 {
                                debug!(
                                    "split states {} {} - successors for {} are split: {s1} {s2}",
                                    state1.id,
                                    state2.id,
                                    self.str_pool
                                        .resolve(self.syntax_grammar.variables[idx1 as usize].name),
                                );
                                return true;
                            }
                        }
                        _ => return true,
                    }
                    i += 1;
                    j += 1;
                }
            }
        }

        false
    }

    #[inline]
    fn entries_conflict(
        &self,
        id1: ActionListId,
        id2: ActionListId,
        group_ids_by_state_id: &[ParseStateId],
    ) -> Option<Conflict> {
        // To be compatible, entries need to have the same actions.
        if id1.index() == id2.index() {
            None
        } else {
            self.action_lists_conflict(id1, id2, group_ids_by_state_id)
        }
    }

    fn action_lists_conflict(
        &self,
        id1: ActionListId,
        id2: ActionListId,
        group_ids_by_state_id: &[ParseStateId],
    ) -> Option<Conflict> {
        let actions1 = self.parse_table.action_lists.get(id1);
        let actions2 = self.parse_table.action_lists.get(id2);
        if actions1.len() != actions2.len() {
            return Some(Conflict::ActionCounts);
        }

        for (action1, action2) in actions1.iter().zip(actions2.iter()) {
            // Two shift actions are equivalent if their destinations are in the same group.
            if let (
                ParseAction::Shift {
                    state: s1,
                    starts_extra: e1,
                },
                ParseAction::Shift {
                    state: s2,
                    starts_extra: e2,
                },
            ) = (action1, action2)
            {
                if e1 != e2 {
                    return Some(Conflict::UnequalActions);
                }
                let group1 = group_ids_by_state_id[*s1 as usize];
                let group2 = group_ids_by_state_id[*s2 as usize];
                if group1 == group2 {
                    continue;
                }
                return Some(Conflict::SplitSuccessors(*s1, *s2));
            } else if action1 != action2 {
                return Some(Conflict::UnequalActions);
            }
        }

        None
    }

    #[inline]
    // code-gauge-allow functionCognitiveComplexity -- applies every rule that keeps a token out of a state in one place
    // code-gauge-allow functionNcss -- applies every rule that keeps a token out of a state in one place
    fn token_conflicts(
        &self,
        right_state: &ParseState,
        bits: &ConflictBits,
        target_entries: &[(SymbolKey, ActionListId)],
        new_entry: (SymbolKey, ActionListId),
    ) -> Option<Conflict> {
        let (new_token, new_actions) = new_entry;
        let symbol = new_token.symbol(self.indexer);
        if bits
            .blocked_raw_imports
            .get(right_state.id as usize)
            .is_some_and(|tokens| tokens.contains(symbol))
            || self
                .keyword_constraints
                .fallback_exclusions
                .is_some_and(|excluded| excluded.contains(symbol))
        {
            return Some(Conflict::KeywordLexMode);
        }
        if symbol.is_eof() && right_state.is_end_of_non_terminal_extra() {
            return Some(Conflict::EndOfNonTerminalExtra);
        }
        let new_token_index = match symbol.kind {
            SymbolType::EndOfNonTerminalExtra => return Some(Conflict::EndOfNonTerminalExtra),
            // Do not add external tokens, as they could conflict lexically with
            // any of the state's existing lookahead tokens, unless the grammar declares
            // that the scanner doesn't confuse them with the tokens of this state.
            SymbolType::External => {
                let external = &self.syntax_grammar.external_tokens[symbol.index as usize];
                return external
                    .merge_blockers
                    .as_ref()
                    .is_none_or(|blockers| accepts_any(right_state, blockers))
                    .then_some(Conflict::ExternalToken);
            }
            SymbolType::End => {
                return right_state
                    .terminal_entries
                    .keys()
                    .any(|&token| self.end_sensitive_tokens.contains(token))
                    .then_some(Conflict::EndSensitiveToken);
            }
            SymbolType::Terminal => {
                if self.end_sensitive_tokens.contains(symbol)
                    && right_state.terminal_entries.contains_key(Symbol::end())
                {
                    return Some(Conflict::EndSensitiveToken);
                }
                symbol.index as usize
            }
            SymbolType::NonTerminal => unreachable!(),
        };

        // Do not add tokens which are both internal and external. Their validity could
        // influence the behavior of the external scanner.
        if bits.internal_external[new_token_index / 64] & (1 << (new_token_index % 64)) != 0 {
            return Some(Conflict::InternalExternalToken);
        }
        if self
            .internal_merge_blockers
            .get(&symbol)
            .is_some_and(|blockers| accepts_any(right_state, blockers))
        {
            return Some(Conflict::InternalExternalToken);
        }

        // With the reserved-word fallback, a state that reserves any keyword
        // explicitly accepts the word token. It already classifies its complete
        // text as that keyword, even if another state needs the raw spelling.
        if right_state.reserved_words.contains(symbol)
            && (self.keyword_constraints.fallback_exclusions.is_some()
                || !self.keyword_constraints.context_dependent.contains(symbol))
        {
            return None;
        }

        let word = self.syntax_grammar.word_token;
        if word == Some(symbol)
            && bits.states_with_context_dependent_keywords[right_state.id as usize]
        {
            return Some(Conflict::KeywordLexMode);
        }

        let row = bits.get_conflict_row(new_token_index);
        let right_terminal_bits = bits.get_state_row(right_state.id as usize);
        let implicit_word_row = bits.get_implicit_word_row(new_token_index);
        // An excluded raw token stays in every merged member because it cannot be
        // imported. Keep the ordinary implicit-word conflicts in those states.
        // The fallback covers the other states' punctuation.
        let implicit_word =
            bits.check_implicit_word_conflicts[right_state.id as usize] && word.is_some();
        let word_mask = if implicit_word { u64::MAX } else { 0 };
        for (w, ((&candidate, &mode_conflict), &present)) in row
            .iter()
            .zip(implicit_word_row)
            .zip(right_terminal_bits)
            .enumerate()
        {
            let mut candidates = (candidate | (mode_conflict & word_mask)) & present;
            while candidates != 0 {
                let index = w * 64 + candidates.trailing_zeros() as usize;
                let existing = Symbol::terminal(index);
                // The lexer reads a keyword of the state as the word token and then replaces
                // it, so the word token can join. A keyword joining a state that accepts the
                // word token instead takes the place of the word token for its text, which only
                // parses the same when both reduce the same way: the parser then retries the
                // keyword as the word token in any state that has no actions for it.
                //
                // Two of these keywords never conflict, because the lexer accepts them only as
                // whole words: it either looks the longest word up among all keywords or, in
                // the states of `ReservedWordFallback`, guards each keyword with the word token.
                let always_substituted = &self.keyword_constraints.always_substituted;
                let interchangeable = (always_substituted.contains(existing)
                    && (word == Some(symbol) || always_substituted.contains(symbol)))
                    || (word == Some(existing)
                        && always_substituted.contains(symbol)
                        && self
                            .parse_table
                            .action_lists
                            .get(new_actions)
                            .iter()
                            .all(|action| matches!(action, ParseAction::Reduce { .. }))
                        && target_entries
                            .binary_search_by_key(
                                &SymbolKey::new(self.indexer, existing),
                                |&(key, _)| key,
                            )
                            .is_ok_and(|index| target_entries[index].1 == new_actions));
                if !interchangeable {
                    return Some(Conflict::Lexical(index));
                }
                candidates &= candidates - 1;
            }
        }

        None
    }

    fn log_conflict(
        &self,
        id1: ParseStateId,
        id2: ParseStateId,
        token: SymbolKey,
        conflict: Conflict,
    ) {
        match conflict {
            Conflict::ActionCounts => debug!(
                "split states {id1} {id2} - differing action counts for token {}",
                self.symbol_name(token.symbol(self.indexer))
            ),
            Conflict::SplitSuccessors(s1, s2) => debug!(
                "split states {id1} {id2} - successors for {} are split: {s1} {s2}",
                self.symbol_name(token.symbol(self.indexer)),
            ),
            Conflict::UnequalActions => debug!(
                "split states {id1} {id2} - unequal actions for {}",
                self.symbol_name(token.symbol(self.indexer)),
            ),
            Conflict::EndOfNonTerminalExtra => {
                debug!("split states {id1} {id2} - end of non-terminal extra");
            }
            Conflict::EndSensitiveToken => debug!(
                "split states {id1} {id2} - {} and a token that lexes differently at <EOF>",
                self.symbol_name(token.symbol(self.indexer))
            ),
            Conflict::ExternalToken => debug!(
                "split states {id1} {id2} - external token {}",
                self.symbol_name(token.symbol(self.indexer)),
            ),
            Conflict::InternalExternalToken => debug!(
                "split states {id1} {id2} - internal/external token {}",
                self.symbol_name(token.symbol(self.indexer)),
            ),
            Conflict::KeywordLexMode => {
                debug!(
                    "split states {id1} {id2} - adding word token changes deferred keyword lexing"
                );
            }
            Conflict::Lexical(terminal) => debug!(
                "split states {id1} {id2} - token {} conflicts with {}",
                self.symbol_name(token.symbol(self.indexer)),
                self.symbol_name(Symbol::terminal(terminal)),
            ),
        }
    }

    fn symbol_name(&self, symbol: Symbol) -> &str {
        match symbol.kind {
            SymbolType::NonTerminal => self
                .str_pool
                .resolve(self.syntax_grammar.variables[symbol.index as usize].name),
            SymbolType::External => self
                .str_pool
                .resolve(self.syntax_grammar.external_tokens[symbol.index as usize].name),
            SymbolType::Terminal => self
                .str_pool
                .resolve(self.lexical_grammar.variables[symbol.index as usize].name),
            SymbolType::End => "<EOF>",
            SymbolType::EndOfNonTerminalExtra => "<END_OF_NONTERMINAL_EXTRA>",
        }
    }

    fn remove_unused_states(&mut self) {
        let mut state_usage_map = vec![false; self.parse_table.states.len()];

        state_usage_map[..2].fill(true);
        let mut pending = vec![0, 1];
        while let Some(id) = pending.pop() {
            for next in
                self.parse_table.states[id].referenced_states(&self.parse_table.action_lists, true)
            {
                if !mem::replace(&mut state_usage_map[next as usize], true) {
                    pending.push(next as usize);
                }
            }
        }
        let mut next_id = 0;
        let state_replacement_map: Vec<_> = state_usage_map
            .iter()
            .map(|&used| {
                let id = next_id;
                next_id += u32::from(used);
                id
            })
            .collect();
        let mut usage = state_usage_map.into_iter();
        self.parse_table.states.retain_mut(|state| {
            let keep = usage.next().unwrap();
            if keep {
                state.update_nonterminal_references(|id, _| state_replacement_map[id as usize]);
            }
            keep
        });
        self.parse_table
            .remap_terminal_references(|state_id| state_replacement_map[state_id as usize]);
    }

    fn reorder_states_by_descending_size(&mut self) {
        // Get a mapping of old state index -> new_state_index
        let mut old_ids_by_new_id = (0..self.parse_table.states.len()).collect::<Vec<_>>();
        old_ids_by_new_id.sort_unstable_by_key(|i| {
            // Don't change states 0 (the error state) or 1 (the start state).
            if *i <= 1 {
                return *i as i64 - 1_000_000;
            }

            // Reorder all the other states by descending symbol count.
            let state = &self.parse_table.states[*i];
            -((state.terminal_entries.len() + state.nonterminal_entries.len()) as i64)
        });

        // Get the inverse mapping
        let mut new_ids_by_old_id = vec![0; old_ids_by_new_id.len()];
        for (id, old_id) in old_ids_by_new_id.iter().enumerate() {
            new_ids_by_old_id[*old_id] = id as u32;
        }

        // Reorder the parse states and update their references to reflect
        // the new ordering.
        self.parse_table.states = old_ids_by_new_id
            .iter()
            .map(|old_id| {
                let mut state = ParseState::default();
                mem::swap(&mut state, &mut self.parse_table.states[*old_id]);
                state.update_nonterminal_references(|id, _| new_ids_by_old_id[id as usize]);
                state
            })
            .collect();
        self.parse_table
            .remap_terminal_references(|id| new_ids_by_old_id[id as usize]);
    }
}

fn accepts_any(state: &ParseState, tokens: &[Symbol]) -> bool {
    tokens
        .iter()
        .any(|token| state.terminal_entries.contains_key(token))
}

/// One bitset of terminals for each list of symbols, flattened like [`ConflictBits`]'s.
fn terminal_rows(
    row_words: usize,
    lists: impl IntoIterator<Item = impl Iterator<Item = Symbol>>,
) -> Vec<u64> {
    let mut rows = Vec::new();
    for symbols in lists {
        let base = rows.len();
        rows.resize(base + row_words, 0);
        for index in symbols.filter_map(Symbol::terminal_index) {
            rows[base + index / 64] |= 1 << (index % 64);
        }
    }
    rows
}

fn merge_state(
    state: &mut ParseState,
    other: ParseState,
    positions: &mut [Option<usize>],
    indexer: SymbolIndexer,
) {
    state.has_eof_gated_reduce |= other.has_eof_gated_reduce;
    // The reservation checks of `should_split` assume that the merged state reserves every
    // token that any member reserves.
    state.reserved_words.insert_all(&other.reserved_words);
    merge_entries(
        &mut state.terminal_entries,
        other.terminal_entries,
        positions,
        indexer,
    );
    merge_entries(
        &mut state.nonterminal_entries,
        other.nonterminal_entries,
        positions,
        indexer,
    );
}

fn set_positions<V>(
    entries: &ParseStateEntries<V>,
    positions: &mut [Option<usize>],
    indexer: SymbolIndexer,
) {
    for (position, symbol) in entries.keys().enumerate() {
        positions[indexer.index(*symbol)] = Some(position);
    }
}

/// Merges `other` into `entries` like `IndexMap::extend`: a symbol that `entries` already has
/// keeps its place and takes `other`'s value, and the rest are added in order. `positions` holds
/// the position of each of `entries`' symbols, by [`SymbolIndexer::index`].
fn merge_entries<V>(
    entries: &mut ParseStateEntries<V>,
    other: ParseStateEntries<V>,
    positions: &mut [Option<usize>],
    indexer: SymbolIndexer,
) {
    let mut added = Vec::new();
    for (symbol, value) in other {
        let position = &mut positions[indexer.index(symbol)];
        if let Some(position) = *position {
            *entries.get_index_mut(position).unwrap().1 = value;
        } else {
            *position = Some(entries.len() + added.len());
            added.push((symbol, value));
        }
    }
    if !added.is_empty() {
        entries.extend(added);
    }
}

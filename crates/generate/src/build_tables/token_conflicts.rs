use std::cmp::Ordering;

use rustc_hash::FxHashSet;

use bitflags::bitflags;

use crate::{
    build_tables::item::TokenSetDisplay,
    grammars::{LexicalGrammar, SyntaxGrammar},
    nfa::{CharacterSet, NfaCursor, NfaState, NfaTransition},
    rules::TokenSet,
    strpool::StrPool,
};

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct TokenConflictStatus: u16 {
        const MATCHES_PREFIX              = 1 << 0;
        const DOES_MATCH_CONTINUATION     = 1 << 1;
        const DOES_MATCH_VALID_CONT       = 1 << 2;
        const DOES_MATCH_SEPARATORS       = 1 << 3;
        const MATCHES_SAME_STRING         = 1 << 4;
        const MATCHES_DIFFERENT_STRING    = 1 << 5;
        const WINS_PREFIX_BY_PRECEDENCE   = 1 << 6;
        const MATCHES_SHARED_VALID_CONT  = 1 << 7;
        const WINS_SHARED_VALID_CONT     = 1 << 8;
    }
}

pub struct TokenConflictMap {
    n: usize,
    word: Option<usize>,
    status_matrix: Vec<TokenConflictStatus>,
    following_tokens: Vec<TokenSet>,
    starting_chars_by_index: Vec<CharacterSet>,
    #[expect(dead_code, reason = "Debugging aid")]
    following_chars_by_index: Vec<CharacterSet>,
    /// Includes lexical conflicts, prefixes, and shared continuations by the word token.
    pub(crate) conflict_or_prefix_bits: Vec<u64>,
    overlap_bits: Vec<u64>,
    /// Includes overlaps and shared word continuations in either direction.
    pub(crate) overlap_either_bits: Vec<u64>,
    pub(crate) row_words: usize,
}

#[derive(Default)]
struct ConflictScratch {
    visited_state_sets: FxHashSet<u64>,
    state_set_queue: Vec<Vec<u32>>,
    current_states: Vec<u32>,
}

impl TokenConflictMap {
    #[must_use]
    pub fn starting_chars(&self) -> &[CharacterSet] {
        &self.starting_chars_by_index
    }

    #[must_use]
    pub fn following_tokens(&self, token_index: usize) -> &TokenSet {
        &self.following_tokens[token_index]
    }

    #[must_use]
    pub fn new(
        grammar: &LexicalGrammar,
        following_tokens: Vec<TokenSet>,
        word: Option<usize>,
    ) -> Self {
        let mut cursor = NfaCursor::new(&grammar.nfa, Vec::new());
        let (starting_chars, body_starts) = get_token_starts(&mut cursor, grammar);
        let following_chars = get_following_chars(&starting_chars, &following_tokens);

        let nfa_state_to_var = (0..grammar.nfa.states.len())
            .map(|id| grammar.variable_index_for_nfa_state(id as u32))
            .collect::<Vec<usize>>();

        let n = grammar.variables.len();
        let mut status_matrix = vec![TokenConflictStatus::empty(); n * n];
        let mut scratch = ConflictScratch::default();
        for i in 0..n {
            for j in 0..i {
                let status = if let (Some(left), Some(right)) = (&body_starts[i], &body_starts[j])
                    && !left.does_intersect(right)
                {
                    let different = TokenConflictStatus::MATCHES_DIFFERENT_STRING;
                    (different, different)
                } else {
                    compute_conflict_status(
                        &mut cursor,
                        grammar,
                        &following_chars,
                        &nfa_state_to_var,
                        i,
                        j,
                        &mut scratch,
                    )
                };
                status_matrix[matrix_index(n, i, j)] = status.0;
                status_matrix[matrix_index(n, j, i)] = status.1;
            }
        }

        let row_words = n.div_ceil(64);
        let mut map = Self {
            n,
            word,
            status_matrix,
            following_tokens,
            starting_chars_by_index: starting_chars,
            following_chars_by_index: following_chars,
            conflict_or_prefix_bits: vec![0; n * row_words],
            overlap_bits: vec![0; n * row_words],
            overlap_either_bits: vec![0; n * row_words],
            row_words,
        };
        map.index_conflicts();
        map
    }

    fn index_conflicts(&mut self) {
        let conflict_mask = TokenConflictStatus::DOES_MATCH_VALID_CONT
            | TokenConflictStatus::DOES_MATCH_SEPARATORS
            | TokenConflictStatus::MATCHES_SAME_STRING
            | TokenConflictStatus::MATCHES_PREFIX;
        let overlap_mask = TokenConflictStatus::DOES_MATCH_SEPARATORS
            | TokenConflictStatus::MATCHES_PREFIX
            | TokenConflictStatus::MATCHES_SAME_STRING
            | TokenConflictStatus::DOES_MATCH_CONTINUATION;

        for i in 0..self.n {
            let row_base = i * self.row_words;
            for j in 0..self.n {
                let entry = self.status_matrix[matrix_index(self.n, i, j)];
                let shared_word = self.word == Some(i)
                    && entry.contains(TokenConflictStatus::MATCHES_SHARED_VALID_CONT);
                let index = row_base + j / 64;
                let bit = 1u64 << (j % 64);
                if entry.intersects(conflict_mask) || shared_word {
                    self.conflict_or_prefix_bits[index] |= bit;
                }
                let overlaps = entry.intersects(overlap_mask);
                if overlaps {
                    self.overlap_bits[index] |= bit;
                }
                if overlaps || shared_word {
                    self.overlap_either_bits[index] |= bit;
                    self.overlap_either_bits[j * self.row_words + i / 64] |= 1u64 << (i % 64);
                }
            }
        }
    }

    #[must_use]
    pub fn has_same_conflict_status(&self, a: usize, b: usize, other: usize) -> bool {
        let left = &self.status_matrix[matrix_index(self.n, a, other)];
        let right = &self.status_matrix[matrix_index(self.n, b, other)];
        (*left ^ *right)
            .difference(
                TokenConflictStatus::WINS_PREFIX_BY_PRECEDENCE
                    | TokenConflictStatus::MATCHES_SHARED_VALID_CONT
                    | TokenConflictStatus::WINS_SHARED_VALID_CONT,
            )
            .is_empty()
    }

    #[must_use]
    pub fn does_match_different_string(&self, i: usize, j: usize) -> bool {
        self.status_matrix[matrix_index(self.n, i, j)]
            .contains(TokenConflictStatus::MATCHES_DIFFERENT_STRING)
    }

    #[inline]
    #[must_use]
    pub fn does_match_same_string(&self, i: usize, j: usize) -> bool {
        self.status_matrix[matrix_index(self.n, i, j)]
            .contains(TokenConflictStatus::MATCHES_SAME_STRING)
    }

    #[inline]
    #[must_use]
    pub fn does_conflict(&self, i: usize, j: usize) -> bool {
        debug_assert!(i < self.n && j < self.n, "token indices out of bounds");
        // Safety: i < n and j < n imply n*i+j < n*n == status_matrix.len().
        let entry = unsafe { *self.status_matrix.get_unchecked(matrix_index(self.n, i, j)) };
        entry.intersects(
            TokenConflictStatus::DOES_MATCH_VALID_CONT
                | TokenConflictStatus::DOES_MATCH_SEPARATORS
                | TokenConflictStatus::MATCHES_SAME_STRING,
        )
    }

    #[inline]
    #[must_use]
    #[allow(dead_code)]
    pub fn does_match_prefix(&self, i: usize, j: usize) -> bool {
        self.status_matrix[matrix_index(self.n, i, j)].contains(TokenConflictStatus::MATCHES_PREFIX)
    }

    #[must_use]
    pub fn wins_prefix_by_precedence(&self, shorter: usize, longer: usize) -> bool {
        self.status_matrix[matrix_index(self.n, shorter, longer)]
            .contains(TokenConflictStatus::WINS_PREFIX_BY_PRECEDENCE)
    }

    pub fn matches_shared_valid_continuation(&self, longer: usize, shorter: usize) -> bool {
        self.status_matrix[matrix_index(self.n, longer, shorter)]
            .contains(TokenConflictStatus::MATCHES_SHARED_VALID_CONT)
    }

    pub fn wins_shared_valid_continuation(&self, longer: usize, shorter: usize) -> bool {
        self.status_matrix[matrix_index(self.n, longer, shorter)]
            .contains(TokenConflictStatus::WINS_SHARED_VALID_CONT)
    }

    #[must_use]
    pub fn does_match_shorter_or_longer(&self, i: usize, j: usize) -> bool {
        let entry = self.status_matrix[matrix_index(self.n, i, j)];
        let reverse_entry = self.status_matrix[matrix_index(self.n, j, i)];
        (entry.intersects(
            TokenConflictStatus::DOES_MATCH_VALID_CONT | TokenConflictStatus::DOES_MATCH_SEPARATORS,
        ) || (self.word == Some(i)
            && entry.contains(TokenConflictStatus::MATCHES_SHARED_VALID_CONT)))
            && !reverse_entry.contains(TokenConflictStatus::DOES_MATCH_SEPARATORS)
    }

    #[inline]
    #[must_use]
    pub fn does_overlap(&self, i: usize, j: usize) -> bool {
        self.overlaps(i)[j / 64] & (1u64 << (j % 64)) != 0
    }

    pub(super) fn overlaps(&self, i: usize) -> &[u64] {
        let start = i * self.row_words;
        &self.overlap_bits[start..start + self.row_words]
    }

    #[must_use]
    pub fn prefer_token(grammar: &LexicalGrammar, left: (i32, usize), right: (i32, usize)) -> bool {
        match left.0.cmp(&right.0) {
            Ordering::Less => false,
            Ordering::Greater => true,
            Ordering::Equal => match grammar.variables[left.1]
                .implicit_precedence
                .cmp(&grammar.variables[right.1].implicit_precedence)
            {
                Ordering::Less => false,
                Ordering::Greater => true,
                Ordering::Equal => left.1 < right.1,
            },
        }
    }

    #[must_use]
    pub fn prefer_transition(
        grammar: &LexicalGrammar,
        t: &NfaTransition,
        completed_id: usize,
        completed_precedence: i32,
        has_separator_transitions: bool,
    ) -> bool {
        if t.precedence < completed_precedence {
            return false;
        }
        if t.precedence == completed_precedence {
            if t.is_separator {
                return false;
            }
            if has_separator_transitions
                && !grammar
                    .variable_indices_for_nfa_states(&t.states)
                    .any(|i| i == completed_id)
            {
                return false;
            }
        }
        true
    }
}

#[expect(dead_code, reason = "Debugging aid")]
struct TokenConflictMapDisplay<'a>(
    pub &'a TokenConflictMap,
    pub &'a LexicalGrammar,
    pub &'a StrPool,
);

impl std::fmt::Debug for TokenConflictMapDisplay<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f, "TokenConflictMap {{")?;

        let syntax_grammar = SyntaxGrammar::default();

        writeln!(f, "  following_tokens: {{")?;
        for (i, following_tokens) in self.0.following_tokens.iter().enumerate() {
            writeln!(
                f,
                "    follow({:?}): {},",
                self.2.resolve(self.1.variables[i].name),
                TokenSetDisplay(following_tokens, &syntax_grammar, self.1, self.2)
            )?;
        }
        writeln!(f, "  }},")?;

        writeln!(f, "  starting_characters: {{")?;
        for i in 0..self.0.n {
            writeln!(
                f,
                "    {:?}: {:?},",
                self.2.resolve(self.1.variables[i].name),
                self.0.starting_chars_by_index[i]
            )?;
        }
        writeln!(f, "  }},")?;

        writeln!(f, "  following_characters: {{")?;
        for i in 0..self.0.n {
            writeln!(
                f,
                "    {:?}: {:?},",
                self.2.resolve(self.1.variables[i].name),
                self.0.following_chars_by_index[i]
            )?;
        }
        writeln!(f, "  }},")?;

        writeln!(f, "  status_matrix: {{")?;
        for i in 0..self.0.n {
            writeln!(f, "    {:?}: {{", self.2.resolve(self.1.variables[i].name))?;
            for j in 0..self.0.n {
                writeln!(
                    f,
                    "      {:?}: {:?},",
                    self.2.resolve(self.1.variables[j].name),
                    self.0.status_matrix[matrix_index(self.0.n, i, j)]
                )?;
            }
            writeln!(f, "    }},")?;
        }
        write!(f, "  }},")?;
        write!(f, "}}")?;
        Ok(())
    }
}

#[inline]
const fn matrix_index(variable_count: usize, i: usize, j: usize) -> usize {
    variable_count * i + j
}

fn get_token_starts(
    cursor: &mut NfaCursor,
    grammar: &LexicalGrammar,
) -> (Vec<CharacterSet>, Vec<Option<CharacterSet>>) {
    // EOF shares the separator prefix of every non-immediate token. Include even
    // continuation characters: a shorter separator can end while another continues.
    let mut separators = CharacterSet::empty();
    for id in grammar.eof_states.clone() {
        if let NfaState::Advance { chars, .. } = &grammar.nfa.states[id as usize] {
            separators = separators.add(chars);
        }
    }
    let mut result = Vec::with_capacity(grammar.variables.len());
    let mut body_starts = Vec::with_capacity(grammar.variables.len());
    for variable in &grammar.variables {
        cursor.reset([variable.start_state]);
        let mut all_chars = CharacterSet::empty();
        let mut body = CharacterSet::empty();
        for (chars, is_separator) in cursor.transition_chars() {
            all_chars = all_chars.add(chars);
            if !is_separator {
                body = body.add(chars);
            }
        }
        result.push(all_chars);
        let distinct = !body.is_empty()
            && !body.does_intersect(&separators)
            && cursor.completions().next().is_none();
        body_starts.push(distinct.then_some(body));
    }
    (result, body_starts)
}

fn get_following_chars(
    starting_chars: &[CharacterSet],
    following_tokens: &[TokenSet],
) -> Vec<CharacterSet> {
    following_tokens
        .iter()
        .map(|following_tokens| {
            let mut chars = CharacterSet::empty();
            for token in following_tokens.iter() {
                if token.is_terminal() {
                    chars = chars.add(&starting_chars[token.index as usize]);
                }
            }
            chars
        })
        .collect()
}

/// A collision skips a state set because the traversal stores only the hash.
#[inline]
fn hash_state_set(states: &[u32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    states.hash(&mut h);
    h.finish()
}

// code-gauge-allow functionParameterCount -- each token pair shares the grammar, cursor, lookup tables and traversal scratch
fn compute_conflict_status(
    cursor: &mut NfaCursor,
    grammar: &LexicalGrammar,
    following_chars: &[CharacterSet],
    nfa_state_to_var: &[usize],
    i: usize,
    j: usize,
    scratch: &mut ConflictScratch,
) -> (TokenConflictStatus, TokenConflictStatus) {
    scratch.visited_state_sets.clear();
    scratch.current_states.clear();
    scratch.current_states.extend([
        grammar.variables[i].start_state,
        grammar.variables[j].start_state,
    ]);
    scratch
        .state_set_queue
        .push(std::mem::take(&mut scratch.current_states));
    let mut result = (TokenConflictStatus::empty(), TokenConflictStatus::empty());

    while let Some(state_set) = scratch.state_set_queue.pop() {
        let first_live_variable_index = nfa_state_to_var[state_set[0] as usize];
        if state_set
            .iter()
            .all(|&s| nfa_state_to_var[s as usize] == first_live_variable_index)
        {
            if first_live_variable_index == i {
                result
                    .0
                    .insert(TokenConflictStatus::MATCHES_DIFFERENT_STRING);
            } else {
                result
                    .1
                    .insert(TokenConflictStatus::MATCHES_DIFFERENT_STRING);
            }
            scratch.reuse_states(state_set);
            continue;
        }
        cursor.reset(state_set.iter().copied());
        scratch.reuse_states(state_set);

        let mut within_separator: Option<bool> = None;

        let mut completion = None;
        for (id, precedence) in cursor.completions() {
            let sep = *within_separator
                .get_or_insert_with(|| cursor.transition_chars().any(|(_, sep)| sep));
            if sep {
                if id == i {
                    result.0.insert(TokenConflictStatus::DOES_MATCH_SEPARATORS);
                } else {
                    result.1.insert(TokenConflictStatus::DOES_MATCH_SEPARATORS);
                }
            }

            if let Some((prev_id, prev_precedence)) = completion {
                if id == prev_id {
                    continue;
                }

                let preferred_id;
                if TokenConflictMap::prefer_token(
                    grammar,
                    (prev_precedence, prev_id),
                    (precedence, id),
                ) {
                    preferred_id = prev_id;
                } else {
                    preferred_id = id;
                    completion = Some((id, precedence));
                }

                if preferred_id == i {
                    result.0.insert(TokenConflictStatus::MATCHES_SAME_STRING);
                } else {
                    result.1.insert(TokenConflictStatus::MATCHES_SAME_STRING);
                }
            } else {
                completion = Some((id, precedence));
            }
        }

        for transition in cursor.transitions() {
            // Shared transitions can still change the winner or consume part of
            // the completed token's valid follow input.
            if let Some((completed_id, completed_precedence)) = completion {
                let mut advanced_id = None;
                let mut successor_contains_completed_id = false;
                let mut prev_var = None;
                for &state_id in &transition.states {
                    let var_id = nfa_state_to_var[state_id as usize];
                    if prev_var == Some(var_id) {
                        continue;
                    }
                    prev_var = Some(var_id);
                    if var_id == completed_id {
                        successor_contains_completed_id = true;
                    } else {
                        advanced_id = Some(var_id);
                    }
                }

                if advanced_id.is_some() && transition.precedence < completed_precedence {
                    let prefix = if completed_id == i {
                        &mut result.0
                    } else {
                        &mut result.1
                    };
                    prefix.insert(
                        TokenConflictStatus::MATCHES_PREFIX
                            | TokenConflictStatus::WINS_PREFIX_BY_PRECEDENCE,
                    );
                } else if let Some(advanced_id) = advanced_id {
                    if TokenConflictMap::prefer_transition(
                        grammar,
                        &transition,
                        completed_id,
                        completed_precedence,
                        within_separator.unwrap_or(false),
                    ) {
                        let continuation = if advanced_id == i {
                            &mut result.0
                        } else {
                            &mut result.1
                        };
                        let meets_follow = transition
                            .characters
                            .does_intersect(&following_chars[completed_id]);
                        continuation.insert(
                            match (successor_contains_completed_id, meets_follow) {
                                (true, true) if transition.precedence > completed_precedence => {
                                    TokenConflictStatus::MATCHES_SHARED_VALID_CONT
                                        | TokenConflictStatus::WINS_SHARED_VALID_CONT
                                }
                                (true, true) => TokenConflictStatus::MATCHES_SHARED_VALID_CONT,
                                (true, false) => TokenConflictStatus::empty(),
                                (false, true) => {
                                    TokenConflictStatus::DOES_MATCH_CONTINUATION
                                        | TokenConflictStatus::DOES_MATCH_VALID_CONT
                                }
                                (false, false) => TokenConflictStatus::DOES_MATCH_CONTINUATION,
                            },
                        );
                    } else if !successor_contains_completed_id {
                        let prefix = if completed_id == i {
                            &mut result.0
                        } else {
                            &mut result.1
                        };
                        prefix.insert(TokenConflictStatus::MATCHES_PREFIX);
                    }
                }
            }

            if scratch
                .visited_state_sets
                .insert(hash_state_set(&transition.states))
            {
                scratch.state_set_queue.push(transition.states);
            }
        }
    }
    result
}

impl ConflictScratch {
    fn reuse_states(&mut self, states: Vec<u32>) {
        // Single-token successors must not shrink the workspace needed for the next pair.
        if states.capacity() > self.current_states.capacity() {
            self.current_states = states;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        grammars::VariableType,
        prepare_grammar::{LexicalToken, expand_tokens},
        rules::{Precedence, RuleId, RulePool, Symbol},
    };

    #[test]
    fn test_starting_characters() {
        let mut pool = RulePool::default();
        let vars = ["[a-f]1|0x\\d", "d*ef"].map(|regex| LexicalToken {
            name: pool.intern(regex),
            kind: VariableType::Named,
            root: pattern(&mut pool, regex),
        });
        let grammar = expand_tokens(&mut pool, &vars, &[], false).unwrap();

        let token_map = TokenConflictMap::new(&grammar, Vec::new(), None);

        assert_eq!(
            token_map.starting_chars_by_index[0],
            CharacterSet::empty().add_range('a', 'f').add_char('0')
        );
        assert_eq!(
            token_map.starting_chars_by_index[1],
            CharacterSet::empty().add_range('d', 'e')
        );
    }

    #[test]
    fn test_token_conflicts() {
        let mut pool = RulePool::default();
        let vars = [
            literal(&mut pool, "in"),
            LexicalToken {
                name: pool.intern("identifier"),
                kind: VariableType::Named,
                root: pattern(&mut pool, "\\w+"),
            },
            literal(&mut pool, "instanceof"),
        ];
        let grammar = expand_tokens(&mut pool, &vars, &[], false).unwrap();

        let var = |name| index_of_var(&pool, &grammar, name);

        let following = ["identifier", "in", "identifier"]
            .into_iter()
            .map(|name| std::iter::once(Symbol::terminal(var(name))).collect())
            .collect();
        let token_map = TokenConflictMap::new(&grammar, following, Some(var("identifier")));

        assert!(token_map.does_match_same_string(var("in"), var("identifier")));
        assert!(!token_map.does_match_same_string(var("identifier"), var("in")));
        assert!(token_map.does_conflict(var("identifier"), var("in")));
        assert!(token_map.does_conflict(var("identifier"), var("instanceof")));
        assert!(token_map.does_conflict(var("instanceof"), var("in")));
    }

    #[test]
    fn test_token_conflicts_with_separators() {
        let mut pool = RulePool::default();
        let tokens = ["x", "\n"].map(|text| literal(&mut pool, text));
        let map = with_separator(&mut pool, "\\s", &tokens);

        assert!(map.does_conflict(1, 0));
        assert!(!map.does_conflict(0, 1));
    }

    #[test]
    fn test_directional_overlap_across_words() {
        use crate::tables::{ActionListId, ParseState, ParseTable};

        let mut pool = RulePool::default();
        let vars = (0..=64)
            .map(|index| {
                let name = pool.intern(&format!("t{index}"));
                let text = pool.intern(&format!("v{:02}", index % 64));
                LexicalToken {
                    name,
                    kind: VariableType::Named,
                    root: pool.string(text),
                }
            })
            .collect::<Vec<_>>();
        let grammar = expand_tokens(&mut pool, &vars, &[], false).unwrap();
        let map = TokenConflictMap::new(&grammar, vec![TokenSet::new(); vars.len()], None);
        let mut table = ParseTable::default();
        for indices in [[0, 64], [1, 64]] {
            let mut state = ParseState::default();
            for index in indices {
                state
                    .terminal_entries
                    .insert(Symbol::terminal(index), ActionListId::new(0, true));
            }
            table.states.push(state);
        }
        crate::build_tables::mark_fragile_tokens(&mut table, &map);
        let flags = table
            .states
            .iter()
            .flat_map(|state| state.terminal_entries.values().map(|id| id.reusable()))
            .collect::<Vec<_>>();
        assert_eq!(flags, [true, false, true, true]);
    }

    #[test]
    fn test_token_start_inside_a_longer_separator() {
        let mut pool = RulePool::default();
        let tokens = ["x", "y", "z"].map(|text| literal(&mut pool, text));
        let map = with_separator(&mut pool, "_|_x", &tokens);

        assert!(map.does_conflict(0, 1));
        assert!(!map.does_overlap(1, 2));
        assert!(map.does_match_different_string(1, 2));
        assert!(map.does_match_different_string(2, 1));
    }

    #[test]
    fn test_token_conflicts_with_open_ended_tokens() {
        let mut pool = RulePool::default();
        let pat = pattern(&mut pool, ".*");
        let anything = LexicalToken {
            name: pool.intern("anything"),
            kind: VariableType::Named,
            root: pool.prec(Precedence::Integer(-1), pat),
        };
        let x = literal(&mut pool, "x");
        let map = with_separator(&mut pool, "\\s", &[x, anything]);

        assert!(map.does_match_shorter_or_longer(1, 0));
        assert!(!map.does_match_shorter_or_longer(0, 1));
    }

    fn literal(pool: &mut RulePool, text: &str) -> LexicalToken {
        let name = pool.intern(text);
        LexicalToken {
            name,
            kind: VariableType::Named,
            root: pool.string(name),
        }
    }

    fn with_separator(pool: &mut RulePool, sep: &str, tokens: &[LexicalToken]) -> TokenConflictMap {
        let sep = pattern(pool, sep);
        let grammar = expand_tokens(pool, tokens, &[sep], false).unwrap();
        TokenConflictMap::new(&grammar, vec![TokenSet::new(); tokens.len()], None)
    }

    fn pattern(pool: &mut RulePool, regex: &str) -> RuleId {
        let text = pool.intern(regex);
        let empty = pool.intern("");
        pool.pattern(text, empty)
    }

    fn index_of_var(pool: &RulePool, grammar: &LexicalGrammar, name: &str) -> usize {
        grammar
            .variables
            .iter()
            .position(|v| pool.resolve(v.name) == name)
            .unwrap()
    }
}

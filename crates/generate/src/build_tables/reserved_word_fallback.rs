use super::token_conflicts::TokenConflictMap;
use crate::{
    grammars::{LexicalGrammar, SyntaxGrammar},
    nfa::{CharacterSet, NfaCursor, NfaState},
    rules::{Symbol, TokenSet},
    tables::{ParseState, ParseTable},
};

/// A word that can start on a separator competes even with punctuation reached
/// by skipping that separator. A guarded keyword keeps that punctuation as a
/// fallback while using the word to check the keyword boundary.
pub(super) struct ReservedWordFallback {
    pub(super) excluded: TokenSet,
    competitors: TokenSet,
}

impl ReservedWordFallback {
    pub(super) fn new(
        syntax: &SyntaxGrammar,
        grammar: &LexicalGrammar,
        table: &ParseTable,
        keywords: &TokenSet,
        extra_starts: &TokenSet,
        conflicts: &TokenConflictMap,
    ) -> Option<Self> {
        let word = syntax.word_token.filter(|word| word.is_terminal())?;
        if grammar.variables[word.index as usize].is_immediate
            || grammar.variables.iter().any(|v| v.is_nonkeyword)
            || syntax.reserved_word_sets.iter().all(TokenSet::is_empty)
            || syntax
                .reserved_word_sets
                .iter()
                .flat_map(TokenSet::iter)
                .any(|token| !keywords.contains(token))
            || table.states.iter().any(|state| {
                !state.reserved_words.is_empty() && !state.terminal_entries.contains_key(word)
            })
        {
            return None;
        }
        // A keyword with explicit precedence can use a successor's separator
        // transitions even when the source state accepts the word itself.
        if grammar.nfa.states.iter().any(|state| matches!(state,
            NfaState::Accept { variable_index, precedence } if *precedence != 0
                && (*variable_index == word.index as usize || keywords.contains_terminal(*variable_index))
        )) {
            return None;
        }
        let mut cursor = NfaCursor::new(&grammar.nfa, Vec::new());
        let protected_starts = protected_start_chars(grammar, &mut cursor, word, keywords)?;
        let mut excluded = TokenSet::new();
        let mut competitors = TokenSet::new();
        let word_index = word.index as usize;
        for (index, variable) in grammar.variables.iter().enumerate() {
            let token = Symbol::terminal(index);
            if token == word || keywords.contains(token) {
                continue;
            }
            cursor.reset([variable.start_state]);
            if variable.is_immediate
                || cursor.completions().next().is_some()
                || cursor
                    .transition_chars()
                    .any(|(chars, separator)| !separator && chars.does_intersect(&protected_starts))
            {
                excluded.insert(token);
            } else if conflicts.does_overlap(word_index, index)
                || conflicts.does_overlap(index, word_index)
            {
                competitors.insert(token);
            }
        }
        (!competitors.is_empty() && !extra_starts.iter().any(|token| excluded.contains(token)))
            .then_some(Self {
                excluded,
                competitors,
            })
    }

    pub(super) fn guard_keywords(
        &self,
        state: &ParseState,
        keywords: &TokenSet,
        retained: &mut Vec<Symbol>,
        guards: &mut TokenSet,
    ) {
        if state
            .terminal_entries
            .keys()
            .any(|t| self.excluded.contains(*t))
            || !state
                .terminal_entries
                .keys()
                .any(|t| self.competitors.contains(*t))
        {
            return;
        }
        for &token in state.terminal_entries.keys() {
            if keywords.contains(token) && !retained.contains(&token) {
                retained.push(token);
                guards.insert(token);
            }
        }
    }
}

fn protected_start_chars(
    grammar: &LexicalGrammar,
    cursor: &mut NfaCursor<'_>,
    word: Symbol,
    keywords: &TokenSet,
) -> Option<CharacterSet> {
    let separators = independent_separator_chars(grammar, cursor)?;
    let starts = |cursor: &NfaCursor<'_>| {
        cursor
            .transition_chars()
            .filter(|(_, separator)| !separator)
            .fold(CharacterSet::empty(), |set, (chars, _)| set.add(chars))
    };
    cursor.reset([grammar.variables[word.index as usize].start_state]);
    let word_starts = starts(cursor);
    if !word_starts.does_intersect(&separators)
        || keywords.iter().any(|keyword| {
            cursor.reset([grammar.variables[keyword.index as usize].start_state]);
            starts(cursor).does_intersect(&separators)
        })
    {
        return None;
    }
    // A shift destination can retain a raw keyword when its next token starts
    // with a word continuation. Protect such lookaheads throughout the table.
    let word_index = word.index as usize;
    let first = grammar.variables[..word_index]
        .last()
        .map_or(0, |v| v.start_state as usize + 1);
    let last = grammar.variables[word_index].start_state as usize;
    Some(
        grammar.nfa.states[first..=last]
            .iter()
            .fold(separators, |set, state| match state {
                NfaState::Advance { chars, .. } => set.add(chars),
                _ => set,
            }),
    )
}

/// The fallback may skip a separator before recognizing a raw token. This preserves
/// boundaries only if every character used in separators can be skipped on its own.
fn independent_separator_chars(
    grammar: &LexicalGrammar,
    cursor: &mut NfaCursor<'_>,
) -> Option<CharacterSet> {
    let eof = grammar.eof_states.clone();
    cursor.reset([eof.end - 1]);
    let mut single = CharacterSet::empty();
    for transition in cursor.transitions() {
        cursor.reset(transition.states);
        if cursor.state_ids.contains(&eof.start) {
            single = single.add(&transition.characters);
        }
    }
    grammar.nfa.states[eof.start as usize..eof.end as usize]
        .iter()
        .all(|state| match state {
            NfaState::Advance { chars, .. } => chars
                .codepoint_ranges()
                .iter()
                .all(|range| single.contains_codepoint_range(range.clone())),
            _ => true,
        })
        .then_some(single)
}

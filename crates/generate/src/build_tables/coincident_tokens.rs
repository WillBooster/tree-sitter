use rustc_hash::FxHashSet;

use crate::{grammars::LexicalGrammar, rules::Symbol, tables::ParseTable};

pub struct CoincidentTokenIndex {
    pub(crate) row_bits: Vec<u64>,
    without_word_bits: Vec<u64>,
    row_words: usize,
}

impl CoincidentTokenIndex {
    #[must_use]
    pub fn new(
        table: &ParseTable,
        lexical_grammar: &LexicalGrammar,
        word_token: Option<Symbol>,
    ) -> Self {
        let n = lexical_grammar.variables.len();
        let row_words = n.div_ceil(64);
        let mut result = Self {
            row_words,
            row_bits: vec![0; n * row_words],
            without_word_bits: vec![0; n * row_words],
        };
        let mut bits = vec![0; row_words];
        let mut seen_with_word = FxHashSet::default();
        let mut seen_without_word = FxHashSet::default();
        let mut terminals = Vec::with_capacity(n);
        for state in &table.states {
            bits.fill(0);
            terminals.clear();
            for symbol in state.terminal_entries.keys().filter(|s| s.is_terminal()) {
                let i = symbol.index as usize;
                terminals.push(i);
                bits[i / 64] |= 1u64 << (i % 64);
            }
            let has_word = word_token.is_some_and(|w| state.terminal_entries.contains_key(w));
            let seen = if has_word {
                &mut seen_with_word
            } else {
                &mut seen_without_word
            };
            if seen.contains(bits.as_slice()) {
                continue;
            }
            seen.insert(bits.clone());
            for &i in &terminals {
                let start = i * row_words;
                add_terminals(&mut result.row_bits[start..], &bits);
                if !has_word {
                    add_terminals(&mut result.without_word_bits[start..], &bits);
                }
            }
        }
        result
    }

    #[must_use]
    pub fn all_coincident_states_have_word(&self, a: Symbol, b: Symbol) -> bool {
        !self.has_pair(&self.without_word_bits, a, b)
    }

    #[must_use]
    pub fn contains(&self, a: Symbol, b: Symbol) -> bool {
        self.has_pair(&self.row_bits, a, b)
    }

    const fn has_pair(&self, rows: &[u64], a: Symbol, b: Symbol) -> bool {
        let word = a.index as usize * self.row_words + b.index as usize / 64;
        rows[word] & (1u64 << (b.index % 64)) != 0
    }
}

fn add_terminals(row: &mut [u64], bits: &[u64]) {
    for (word, mask) in row.iter_mut().zip(bits) {
        *word |= mask;
    }
}

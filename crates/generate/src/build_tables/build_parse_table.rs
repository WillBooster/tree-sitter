// code-gauge-allow-file fileNcss -- cohesive LR(1)/GLR parse table builder and conflict resolver
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, VecDeque},
    hash::{BuildHasher as _, BuildHasherDefault},
    num::NonZeroU32,
};

use hashbrown::{HashTable, hash_table};
use indexmap::{
    IndexMap,
    map::{RawEntryApiV1, raw_entry_v1::RawEntryMut},
};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet, FxHasher};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    SymbolIndexer,
    item::{ParseItem, ParseItemSet, ParseItemSetCore, ParseItemSetEntry},
    item_set_builder::ParseItemSetBuilder,
};
use crate::{
    Diagnostic,
    build_tables::item::{LookaheadSetPool, START_PRODUCTION_ID, prec_display},
    grammars::{
        LexicalGrammar, PrecedenceEntry, ProductionStep, ReservedWordSetId, SyntaxGrammar,
        VariableType,
    },
    node_types::VariableInfo,
    rules::{Associativity, Precedence, Symbol, SymbolType, TokenSet},
    strpool::StrPool,
    tables::{
        ActionList, ActionListId, ActionListPool, FieldLocation, GotoAction, NonterminalEntries,
        ParseAction, ParseState, ParseStateId, ParseTable, ParseTableEntry, ProductionInfo,
        ProductionInfoId, TerminalEntries,
    },
};

// For conflict reporting, each parse state is associated with an example
// sequence of symbols that could lead to that parse state.
type SymbolSequence = Vec<Symbol>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct AuxiliaryContextId(NonZeroU32);

impl AuxiliaryContextId {
    const fn from_index(index: usize) -> Self {
        Self(NonZeroU32::new(index as u32 + 1).unwrap())
    }

    const fn index(self) -> usize {
        self.0.get() as usize - 1
    }
}

#[derive(Clone, Copy)]
struct AuxiliaryParentSetId(u32);

/// For conflict reporting, each parse state is associated with the auxiliary (repeat)
/// symbols in progress along the path to that state, and the rules using them.
/// Auxiliary symbols can't be named in the grammar's
/// `conflicts`, so a conflict inside a repeat rule is reported in terms of its parents.
///
/// A state's context only holds the auxiliary symbols at a dot in that state, and links
/// to its predecessor: the context of the state that first led to it. Successor states
/// share a context. Both conflict resolution and diagnostic ownership select contexts at
/// each item's origin, so later uses of a shared repeat cannot change its earlier owner.
/// Ownership follows enclosing parents and resumes in an older context when a zero-step
/// cycle would otherwise hide a nameable source owner.
#[derive(Default)]
struct AuxiliarySymbolContexts {
    contexts: Vec<AuxiliaryContext>,
    entries: Vec<(usize, AuxiliaryParentSetId)>,
    parent_uses: Vec<AuxiliaryParentUse>,
    parent_sets: Vec<AuxiliaryParentSet>,
    parent_set_ids: HashTable<AuxiliaryParentSetId>,
}

struct AuxiliaryContext {
    path_length: usize,
    predecessor: Option<AuxiliaryContextId>,
    start: u32,
    len: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AuxiliaryParentUse {
    symbol: Symbol,
    step_index: u32,
}

#[derive(Clone, Copy)]
struct AuxiliaryParentSet {
    start: u32,
    len: u32,
}

impl AuxiliarySymbolContexts {
    /// Adds the context of a state whose predecessor is `predecessor`. `uses` records each
    /// auxiliary symbol at a dot, the containing rule, and its consumed steps. Auxiliary
    /// parents must remain available to follow nested repeats during ownership resolution.
    fn push(
        &mut self,
        predecessor: Option<AuxiliaryContextId>,
        path_length: usize,
        mut uses: Vec<(usize, usize, u32)>,
    ) -> Option<AuxiliaryContextId> {
        if uses.is_empty() {
            return predecessor;
        }
        uses.sort_unstable();
        uses.dedup();
        let start = self.entries.len() as u32;
        let mut parents = Vec::new();
        for group in uses.chunk_by(|a, b| a.0 == b.0) {
            parents.clear();
            parents.extend(
                group
                    .iter()
                    .map(|&(_, parent, step_index)| AuxiliaryParentUse {
                        symbol: Symbol::non_terminal(parent),
                        step_index,
                    }),
            );
            let parent_set = self.intern(&parents);
            let symbol = group[0].0;
            self.entries.push((symbol, parent_set));
        }
        let id = AuxiliaryContextId::from_index(self.contexts.len());
        self.contexts.push(AuxiliaryContext {
            path_length,
            predecessor,
            start,
            len: self.entries.len() as u32 - start,
        });
        Some(id)
    }

    fn find_parents(
        &self,
        mut context: Option<AuxiliaryContextId>,
        symbol: usize,
        accept: impl Fn(&[AuxiliaryParentUse]) -> bool,
    ) -> Option<(AuxiliaryContextId, &[AuxiliaryParentUse])> {
        while let Some(id) = context {
            let AuxiliaryContext {
                predecessor,
                start,
                len,
                ..
            } = self.contexts[id.index()];
            let entries = &self.entries[start as usize..(start + len) as usize];
            if let Some(&(_, parent_set)) = entries.iter().find(|(s, _)| *s == symbol) {
                let parents = Self::parent_set(&self.parent_uses, &self.parent_sets, parent_set);
                if accept(parents) {
                    return Some((id, parents));
                }
            }
            context = predecessor;
        }
        None
    }

    fn at_position(
        &self,
        mut context: Option<AuxiliaryContextId>,
        position: usize,
    ) -> Option<AuxiliaryContextId> {
        while let Some(id) = context {
            let entry = &self.contexts[id.index()];
            if entry.path_length <= position {
                break;
            }
            context = entry.predecessor;
        }
        context
    }

    fn intern(&mut self, parents: &[AuxiliaryParentUse]) -> AuxiliaryParentSetId {
        let Self {
            parent_uses,
            parent_sets,
            parent_set_ids,
            ..
        } = self;
        let hash = FxBuildHasher.hash_one(parents);
        match parent_set_ids.entry(
            hash,
            |&id| Self::parent_set(parent_uses, parent_sets, id) == parents,
            |&id| FxBuildHasher.hash_one(Self::parent_set(parent_uses, parent_sets, id)),
        ) {
            hash_table::Entry::Occupied(entry) => *entry.get(),
            hash_table::Entry::Vacant(entry) => {
                let id = AuxiliaryParentSetId(parent_sets.len() as u32);
                parent_sets.push(AuxiliaryParentSet {
                    start: parent_uses.len() as u32,
                    len: parents.len() as u32,
                });
                parent_uses.extend_from_slice(parents);
                entry.insert(id);
                id
            }
        }
    }

    fn parent_set<'a>(
        parent_uses: &'a [AuxiliaryParentUse],
        parent_sets: &[AuxiliaryParentSet],
        id: AuxiliaryParentSetId,
    ) -> &'a [AuxiliaryParentUse] {
        let AuxiliaryParentSet { start, len } = parent_sets[id.0 as usize];
        &parent_uses[start as usize..(start + len) as usize]
    }
}

pub struct ParseStateInfo<'a> {
    #[cfg(feature = "load")]
    pub surviving_productions: FxHashSet<u32>,
    pub preceding_symbols_by_id: Vec<SymbolSequence>,
    item_sets_by_ids: IndexMap<ParseItemSet<'a>, ParseStateId, BuildHasherDefault<FxHasher>>,
    pub lookaheads: LookaheadSetPool,
}

impl<'a> ParseStateInfo<'a> {
    #[must_use]
    pub fn item_set(&self, id: ParseStateId) -> &ParseItemSet<'a> {
        self.item_sets_by_ids.get_index(id as usize).unwrap().0
    }
}

#[derive(Clone, Copy)]
enum PrecedenceContext {
    ReduceReduce,
    ShiftReduce,
}

#[derive(Clone, Debug)]
struct Reduction {
    action: ParseAction,
    precedence: Precedence,
    symbol: Symbol,
    associativity: Option<Associativity>,
    production_index: u32,
}

#[derive(Clone, Debug, Default)]
struct ReductionInfo {
    reductions: Vec<Reduction>,
}

impl ReductionInfo {
    fn clear(&mut self) {
        self.reductions.clear();
    }
}

struct ReductionInfos {
    indexer: SymbolIndexer,
    /// Each lookahead's reductions, by [`SymbolIndexer::index`]. Only the lookaheads with a
    /// reduction in the current state are up to date: `add_actions` clears a lookahead's info at
    /// its first reduction in each state.
    infos: Vec<ReductionInfo>,
}

impl ReductionInfos {
    fn new(indexer: SymbolIndexer) -> Self {
        Self {
            indexer,
            infos: vec![ReductionInfo::default(); indexer.token_count() as usize],
        }
    }

    fn get(&self, lookahead: Symbol) -> &ReductionInfo {
        &self.infos[self.indexer.index(lookahead)]
    }

    fn get_mut(&mut self, lookahead: Symbol) -> &mut ReductionInfo {
        &mut self.infos[self.indexer.index(lookahead)]
    }
}

struct SuccessorSets<'a> {
    indexer: SymbolIndexer,
    sets: Vec<Option<ParseItemSet<'a>>>,
    symbols: Vec<Symbol>,
    pool: Vec<ParseItemSet<'a>>,
}

impl<'a> SuccessorSets<'a> {
    const MAX_POOLED_CAPACITY: usize = 256;

    fn new(indexer: SymbolIndexer) -> Self {
        Self {
            indexer,
            sets: vec![None; indexer.symbol_count() as usize],
            symbols: Vec::new(),
            pool: Vec::new(),
        }
    }

    fn item_set(&mut self, symbol: Symbol) -> &mut ParseItemSet<'a> {
        let slot = &mut self.sets[self.indexer.index(symbol)];
        if slot.is_none() {
            self.symbols.push(symbol);
        }
        slot.get_or_insert_with(|| self.pool.pop().unwrap_or_default())
    }

    fn take_all(&mut self) -> Vec<(Symbol, ParseItemSet<'a>)> {
        self.symbols.sort_unstable();
        self.symbols
            .drain(..)
            .map(|symbol| {
                // INVARIANT: every symbol in `symbols` has a set
                let set = self.sets[self.indexer.index(symbol)].take().unwrap();
                (symbol, set)
            })
            .collect()
    }

    fn recycle(&mut self, sets: Vec<(Symbol, ParseItemSet<'a>)>) {
        for (_, mut set) in sets {
            if set.entries.capacity() <= Self::MAX_POOLED_CAPACITY {
                set.entries.clear();
                self.pool.push(set);
            }
        }
    }
}

struct TerminalEntryBuilder {
    indexer: SymbolIndexer,
    entries: Vec<Option<ParseTableEntry>>,
    symbols: Vec<Symbol>,
}

impl TerminalEntryBuilder {
    fn new(indexer: SymbolIndexer) -> Self {
        Self {
            indexer,
            entries: vec![None; indexer.token_count() as usize],
            symbols: Vec::new(),
        }
    }

    fn get_or_insert_with(
        &mut self,
        symbol: Symbol,
        create: impl FnOnce() -> ParseTableEntry,
    ) -> &mut ParseTableEntry {
        let slot = &mut self.entries[self.indexer.index(symbol)];
        if slot.is_none() {
            self.symbols.push(symbol);
        }
        slot.get_or_insert_with(create)
    }

    fn get_mut(&mut self, symbol: Symbol) -> Option<&mut ParseTableEntry> {
        self.entries[self.indexer.index(symbol)].as_mut()
    }

    fn contains(&self, symbol: Symbol) -> bool {
        self.entries[self.indexer.index(symbol)].is_some()
    }

    const fn len(&self) -> usize {
        self.symbols.len()
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = (Symbol, &mut ParseTableEntry)> {
        let indexer = self.indexer;
        self.entries
            .iter_mut()
            .enumerate()
            .filter_map(move |(index, entry)| {
                entry.as_mut().map(|entry| (indexer.symbol(index), entry))
            })
    }

    fn unconditional_reduction(&self) -> Option<ParseAction> {
        let mut entries = self
            .symbols
            .iter()
            .map(|&symbol| self.entries[self.indexer.index(symbol)].as_ref().unwrap());
        let [
            action @ ParseAction::Reduce {
                child_count: 1.., ..
            },
        ] = &entries.next()?.actions[..]
        else {
            return None;
        };
        entries
            .all(|entry| entry.actions[..] == [*action])
            .then_some(*action)
    }

    fn drain(&mut self) -> impl Iterator<Item = (Symbol, ParseTableEntry)> + '_ {
        let indexer = self.indexer;
        let entries = &mut self.entries;
        self.symbols
            .drain(..)
            .map(move |symbol| (symbol, entries[indexer.index(symbol)].take().unwrap()))
    }
}

struct ParseStateQueueEntry {
    state_id: ParseStateId,
    preceding_auxiliary_context: Option<AuxiliaryContextId>,
}

struct ParseTableBuilder<'a> {
    item_set_builder: ParseItemSetBuilder<'a>,
    syntax_grammar: &'a SyntaxGrammar,
    lexical_grammar: &'a LexicalGrammar,
    variable_info: &'a [VariableInfo],
    core_ids_by_core: FxHashMap<ParseItemSetCore<'a>, u32>,
    state_ids_by_item_set: IndexMap<ParseItemSet<'a>, ParseStateId, BuildHasherDefault<FxHasher>>,
    preceding_symbols_by_id: Vec<SymbolSequence>,
    production_info_ids_by_prod_id: Vec<Option<ProductionInfoId>>,
    production_info_ids: HashTable<ProductionInfoId>,
    parse_state_queue: VecDeque<ParseStateQueueEntry>,
    auxiliary_contexts: AuxiliarySymbolContexts,
    non_terminal_extra_states: Vec<(Symbol, ParseStateId)>,
    actual_conflicts: FxHashSet<Vec<Symbol>>,
    parse_table: ParseTable,
    action_list_ids: FxHashMap<ActionList, u32>,
    str_pool: &'a StrPool,
    terminal_entries: TerminalEntryBuilder,
    successor_sets: SuccessorSets<'a>,
    reduction_infos: ReductionInfos,
    #[cfg(feature = "load")]
    surviving_reduction_keys: FxHashSet<(u32, u32)>,
}

pub type BuildTableResult<T> = Result<T, ParseTableBuilderError>;

#[derive(Debug, Error, Serialize, Deserialize)]
pub enum ParseTableBuilderError {
    #[error("Unresolved conflict for symbol sequence:\n\n{0}")]
    Conflict(#[from] ConflictError),
    #[error("Extra rules must have unambiguous endings. Conflicting rules: {0}")]
    AmbiguousExtra(#[from] AmbiguousExtraError),
    #[error(
        "The non-terminal rule `{0}` is used in a non-terminal `extra` rule, which is not allowed."
    )]
    ImproperNonTerminalExtra(String),
    #[error(
        "The opening token of scope context `{context}` can also advance `{other}` in the same parse state. Choose an opening token that distinguishes the construct, or scope all occurrences of the delimiter."
    )]
    AmbiguousScopeOpener { context: String, other: String },
    #[error(
        "Nonterminal extra `{0}` cannot select a scope context at its opening token. Put the scope on ordinary grammar syntax, or remove its scope declaration to keep this rule as an extra."
    )]
    ExtraScopeContext(String),
    #[error("State count `{0}` exceeds the max value {max}.", max=u16::MAX)]
    StateCount(usize),
}

#[derive(Default, Debug, Serialize, Error, Deserialize)]
pub struct ConflictError {
    pub symbol_sequence: Vec<String>,
    pub conflicting_lookahead: String,
    pub possible_interpretations: Vec<Interpretation>,
    pub possible_resolutions: Vec<Resolution>,
    pub repetition_rules: Vec<(String, Vec<String>)>,
}

#[derive(Default, Debug, Serialize, Error, Deserialize)]
pub struct Interpretation {
    pub preceding_symbols: Vec<String>,
    pub variable_name: String,
    pub production_step_symbols: Vec<String>,
    pub step_index: u32,
    pub done: bool,
    pub conflicting_lookahead: String,
    pub precedence: Option<String>,
    pub associativity: Option<String>,
    pub requires_eof_lookahead: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Resolution {
    Precedence { symbols: Vec<String> },
    Associativity { symbols: Vec<String> },
    RepeatedAlternative { associativity: bool },
    AddConflict { symbols: Vec<String> },
}

#[derive(Debug, Serialize, Deserialize, Error)]
pub struct AmbiguousExtraError {
    pub parent_symbols: Vec<String>,
}

impl std::fmt::Display for ConflictError {
    // code-gauge-allow functionCognitiveComplexity -- formats conflict lookaheads, aligned interpretations, repetition origins, and resolutions
    // code-gauge-allow functionNcss -- formats conflict lookaheads, aligned interpretations, repetition origins, and resolutions
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        for symbol in &self.symbol_sequence {
            write!(f, "  {symbol}")?;
        }
        writeln!(f, "  •  {}  …\n", self.conflicting_lookahead)?;

        writeln!(f, "Possible interpretations:\n")?;
        let mut interpretations = self
            .possible_interpretations
            .iter()
            .map(|i| {
                let line = i.to_string();
                let mut annotations = Vec::new();
                if let (Some(precedence), Some(associativity)) = (&i.precedence, &i.associativity) {
                    annotations.push(format!(
                        "(precedence: {precedence}, associativity: {associativity})",
                    ));
                } else if let Some(precedence) = &i.precedence {
                    annotations.push(format!("(precedence: {precedence})"));
                }
                if i.requires_eof_lookahead {
                    annotations.push("(reduces only at end of input)".to_string());
                }
                let prec_line = if annotations.is_empty() {
                    None
                } else {
                    Some(annotations.join("  "))
                };

                (line, prec_line)
            })
            .collect::<Vec<_>>();
        let max_interpretation_length = interpretations
            .iter()
            .map(|i| i.0.chars().count())
            .max()
            .unwrap();
        interpretations.sort_unstable();
        for (i, (line, prec_suffix)) in interpretations.into_iter().enumerate() {
            write!(f, "  {}:", i + 1).unwrap();
            write!(f, "{line}")?;
            if let Some(prec_suffix) = prec_suffix {
                write!(
                    f,
                    "{:1$}",
                    "",
                    max_interpretation_length.saturating_sub(line.chars().count()) + 2
                )?;
                write!(f, "{prec_suffix}")?;
            }
            writeln!(f)?;
        }

        if !self.repetition_rules.is_empty() {
            writeln!(f, "\nRepetition rules used in this conflict:\n")?;
            for (name, parents) in &self.repetition_rules {
                if parents.is_empty() {
                    writeln!(f, "  {name}: repetition rule")?;
                } else {
                    writeln!(f, "  {name}: used by {}", parents.join(", "))?;
                }
            }
        }

        writeln!(f, "\nPossible resolutions:\n")?;
        for (i, resolution) in self.possible_resolutions.iter().enumerate() {
            writeln!(f, "  {}:  {resolution}", i + 1)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for Interpretation {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        for symbol in &self.preceding_symbols {
            write!(f, "  {symbol}")?;
        }
        write!(f, "  ({}", self.variable_name)?;
        for (i, symbol) in self.production_step_symbols.iter().enumerate() {
            if i == self.step_index as usize {
                write!(f, "  •")?;
            }
            write!(f, "  {symbol}")?;
        }
        write!(f, ")")?;
        if self.done {
            write!(f, "  •  {}  …", self.conflicting_lookahead)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for Resolution {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (prefix, symbols, separator, suffix) = match self {
            Self::Precedence { symbols } => (
                "Specify a higher precedence in ",
                symbols,
                " and ",
                " than in the other rules.",
            ),
            Self::Associativity { symbols } => (
                "Specify a left or right associativity in ",
                symbols,
                ", ",
                "",
            ),
            Self::RepeatedAlternative { associativity } => {
                let property = if *associativity {
                    "a left or right associativity"
                } else {
                    "a higher precedence"
                };
                return write!(f, "Specify {property} in one of the repeated alternatives");
            }
            Self::AddConflict { symbols } if symbols.is_empty() => {
                return write!(f, "Add an empty set `[]` to `conflicts`");
            }
            Self::AddConflict { symbols } => {
                ("Add a conflict for these rules: ", symbols, ", ", "")
            }
        };
        write!(f, "{prefix}")?;
        for (i, symbol) in symbols.iter().enumerate() {
            if i > 0 {
                write!(f, "{separator}")?;
            }
            write!(f, "`{symbol}`")?;
        }
        write!(f, "{suffix}")
    }
}

impl std::fmt::Display for AmbiguousExtraError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        for (i, symbol) in self.parent_symbols.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{symbol}")?;
        }
        Ok(())
    }
}

impl<'a> ParseTableBuilder<'a> {
    fn new(
        syntax_grammar: &'a SyntaxGrammar,
        lexical_grammar: &'a LexicalGrammar,
        item_set_builder: ParseItemSetBuilder<'a>,
        variable_info: &'a [VariableInfo],
        str_pool: &'a StrPool,
    ) -> Self {
        let symbol_indexer = SymbolIndexer::new(syntax_grammar, lexical_grammar);
        Self {
            syntax_grammar,
            lexical_grammar,
            item_set_builder,
            variable_info,
            non_terminal_extra_states: Vec::new(),
            state_ids_by_item_set: IndexMap::default(),
            core_ids_by_core: FxHashMap::default(),
            preceding_symbols_by_id: Vec::new(),
            production_info_ids_by_prod_id: vec![None; syntax_grammar.productions.len()],
            production_info_ids: HashTable::new(),
            parse_state_queue: VecDeque::new(),
            auxiliary_contexts: AuxiliarySymbolContexts::default(),
            actual_conflicts: syntax_grammar.expected_conflicts.iter().cloned().collect(),
            parse_table: ParseTable {
                states: Vec::new(),
                action_lists: ActionListPool::default(),
                symbols: Vec::new(),
                external_lex_states: Vec::new(),
                production_infos: Vec::new(),
                max_aliased_production_length: 1,
            },
            action_list_ids: FxHashMap::default(),
            str_pool,
            terminal_entries: TerminalEntryBuilder::new(symbol_indexer),
            successor_sets: SuccessorSets::new(symbol_indexer),
            reduction_infos: ReductionInfos::new(symbol_indexer),
            #[cfg(feature = "load")]
            surviving_reduction_keys: FxHashSet::default(),
        }
    }

    // code-gauge-allow functionNcss -- seeds initial and extra states, drains the LR state queue, and finalizes auxiliary symbols
    fn build(
        mut self,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> BuildTableResult<(ParseTable, ParseStateInfo<'a>)> {
        // Ensure that the empty alias sequence has index 0.
        self.parse_table
            .production_infos
            .push(ProductionInfo::default());
        self.production_info_ids.insert_unique(
            FxBuildHasher.hash_one(&self.parse_table.production_infos[0]),
            0,
            |&id| FxBuildHasher.hash_one(&self.parse_table.production_infos[id as usize]),
        );

        // Add the error state at index 0.
        self.add_parse_state(&Vec::new(), None, &ParseItemSet::default());

        // Add the starting state at index 1.
        let end_lookaheads = self.item_set_builder.lookaheads.singleton(Symbol::end());
        self.add_parse_state(
            &Vec::new(),
            None,
            &ParseItemSet {
                entries: vec![ParseItemSetEntry {
                    item: ParseItem::start(self.item_set_builder.key_map),
                    lookaheads: end_lookaheads,
                    following_reserved_word_set: ReservedWordSetId::default(),
                }],
            },
        );

        // Compute the possible item sets for non-terminal extras.
        let mut non_terminal_extra_item_sets_by_first_terminal = BTreeMap::new();
        for extra_non_terminal in self
            .syntax_grammar
            .extra_symbols
            .iter()
            .filter(|s| s.is_non_terminal())
        {
            for prod_id in self
                .syntax_grammar
                .variable_prod_ids(extra_non_terminal.index as usize)
            {
                let production = self.syntax_grammar.production(prod_id);
                let entry = non_terminal_extra_item_sets_by_first_terminal
                    .entry(production.first_symbol().unwrap())
                    .or_insert_with(ParseItemSet::default)
                    .insert(ParseItem {
                        variable_index: extra_non_terminal.index,
                        prod_id,
                        step_index: 1,
                        keys: self.item_set_builder.key_map.keys_for(prod_id),
                        has_preceding_inherited_fields: false,
                        is_extra_root: true,
                    });
                entry.lookaheads = self
                    .item_set_builder
                    .lookaheads
                    .insert(entry.lookaheads, Symbol::end_of_nonterminal_extra());
            }
        }

        let non_terminal_sets_len = non_terminal_extra_item_sets_by_first_terminal.len();
        self.non_terminal_extra_states
            .reserve(non_terminal_sets_len);
        self.preceding_symbols_by_id.reserve(non_terminal_sets_len);
        self.parse_table.states.reserve(non_terminal_sets_len);
        self.parse_state_queue.reserve(non_terminal_sets_len);
        // Add a state for each starting terminal of a non-terminal extra rule.
        for (terminal, item_set) in non_terminal_extra_item_sets_by_first_terminal {
            if terminal.is_non_terminal() {
                Err(ParseTableBuilderError::ImproperNonTerminalExtra(
                    self.symbol_name(terminal),
                ))?;
            }

            let state_id = self.add_parse_state(&vec![terminal], None, &item_set);
            self.non_terminal_extra_states.push((terminal, state_id));
        }

        while let Some(entry) = self.parse_state_queue.pop_front() {
            // The dedup-map key is each state's kernel (the GOTO result, pre closure).
            // Two states are identical iff their kernels match.
            let kernel = self
                .state_ids_by_item_set
                .get_index(entry.state_id as usize)
                // Invariant: `state_id` is the map's insertion index
                .unwrap()
                .0;
            let item_set = self.item_set_builder.transitive_closure(kernel);

            self.add_actions(
                self.preceding_symbols_by_id[entry.state_id as usize].clone(),
                entry.preceding_auxiliary_context,
                entry.state_id,
                &item_set,
            )?;
        }

        if !self.actual_conflicts.is_empty() {
            let mut conflicts = self
                .actual_conflicts
                .iter()
                .map(|conf| conf.iter().map(|&s| self.symbol_name(s)).collect())
                .collect::<Vec<_>>();
            conflicts.sort_unstable();
            diagnostics.push(Diagnostic::UnnecessaryConflicts(conflicts));
        }

        Ok((
            self.parse_table,
            ParseStateInfo {
                #[cfg(feature = "load")]
                surviving_productions: self
                    .item_set_builder
                    .equivalent_productions(&self.surviving_reduction_keys),
                preceding_symbols_by_id: self.preceding_symbols_by_id,
                item_sets_by_ids: self.state_ids_by_item_set,
                lookaheads: self.item_set_builder.lookaheads,
            },
        ))
    }

    fn add_parse_state(
        &mut self,
        preceding_symbols: &SymbolSequence,
        preceding_auxiliary_context: Option<AuxiliaryContextId>,
        item_set: &ParseItemSet<'a>,
    ) -> ParseStateId {
        // Hash the item set once, for both the lookup and a possible insert.
        let hash = self.state_ids_by_item_set.hasher().hash_one(item_set);
        match self
            .state_ids_by_item_set
            .raw_entry_mut_v1()
            .from_key_hashed_nocheck(hash, item_set)
        {
            // If an equivalent item set has already been processed, then return
            // the existing parse state index.
            RawEntryMut::Occupied(o) => *o.get(),

            // Otherwise, insert a new parse state and add it to the queue of
            // parse states to populate.
            RawEntryMut::Vacant(v) => {
                let core = item_set.core();
                let core_count = self.core_ids_by_core.len() as u32;
                let core_id = *self.core_ids_by_core.entry(core).or_insert(core_count);

                let state_id = self.parse_table.states.len() as u32;
                self.preceding_symbols_by_id.push(preceding_symbols.clone());

                self.parse_table.states.push(ParseState {
                    id: state_id,
                    lex_state_id: 0,
                    lex_state_id_after_extra: 0,
                    external_lex_state_id: 0,
                    external_lex_state_id_after_extra: 0,
                    terminal_entries: TerminalEntries::default(),
                    nonterminal_entries: NonterminalEntries::default(),
                    reserved_words: TokenSet::default(),
                    core_id,
                    has_eof_gated_reduce: false,
                });
                self.parse_state_queue.push_back(ParseStateQueueEntry {
                    state_id,
                    preceding_auxiliary_context,
                });
                v.insert_hashed_nocheck(hash, item_set.clone(), state_id);
                state_id
            }
        }
    }

    fn add_actions(
        &mut self,
        mut preceding_symbols: SymbolSequence,
        preceding_auxiliary_context: Option<AuxiliaryContextId>,
        state_id: ParseStateId,
        item_set: &ParseItemSet<'a>,
    ) -> BuildTableResult<()> {
        let mut lookaheads_with_conflicts = TokenSet::new();
        let mut auxiliary_uses = Vec::new();

        // Each item in the item set contributes to either or a Shift action or a Reduce
        // action in this state.
        for ParseItemSetEntry {
            item,
            lookaheads,
            following_reserved_word_set: reserved_lookaheads,
        } in &item_set.entries
        {
            // If the item is unfinished, then this state has a transition for the item's
            // next symbol. Advance the item to its next step and insert the resulting
            // item into the successor item set.
            if let Some(next_symbol) = item.symbol(self.syntax_grammar) {
                let mut successor = item.successor();
                if let Some(non_terminal_index) = next_symbol.non_terminal_index() {
                    let index = non_terminal_index;
                    let variable = &self.syntax_grammar.variables[index];

                    // Keep track of where auxiliary non-terminals (repeat symbols) are
                    // used within visible symbols. This information may be needed later
                    // for conflict resolution.
                    if variable.is_auxiliary() {
                        let parent = item.variable_index as usize;
                        auxiliary_uses.push((non_terminal_index, parent, item.step_index));
                    }

                    // For most parse items, the symbols associated with the preceding children
                    // don't matter: they have no effect on the REDUCE action that would be
                    // performed at the end of the item. But the symbols *do* matter for
                    // children that are hidden and have fields, because those fields are
                    // "inherited" by the parent node.
                    //
                    // If this item has consumed a hidden child with fields, then the symbols
                    // of its preceding children need to be taken into account when comparing
                    // it with other items.
                    if variable.is_hidden() && !self.variable_info[index].fields.is_empty() {
                        successor.has_preceding_inherited_fields = true;
                    }
                }
                let successor_set = self.successor_sets.item_set(next_symbol);
                let successor_entry = successor_set.insert(successor);
                successor_entry.lookaheads = self
                    .item_set_builder
                    .lookaheads
                    .union(successor_entry.lookaheads, *lookaheads);
                successor_entry.following_reserved_word_set = successor_entry
                    .following_reserved_word_set
                    .max(*reserved_lookaheads);
            }
            // If the item is finished, then add a Reduce action to this state based
            // on this item.
            else {
                let symbol = Symbol::non_terminal(item.variable_index as usize);
                let action = if item.is_augmented() {
                    ParseAction::Accept
                } else {
                    // These values are narrowed to u16 to reduce the size of
                    // ParseAction. No real-world grammar approaches these limits.
                    debug_assert!(
                        u16::try_from(item.step_index).is_ok(),
                        "production step count exceeds u16::MAX"
                    );
                    let production_id = self.get_production_id(item);
                    debug_assert!(
                        u16::try_from(production_id).is_ok(),
                        "production info id exceeds u16::MAX"
                    );
                    ParseAction::Reduce {
                        symbol,
                        child_count: item.step_index as u16,
                        dynamic_precedence: item.production(self.syntax_grammar).dynamic_precedence,
                        production_id: production_id as u16,
                        is_extra: item.is_extra_root,
                    }
                };

                let precedence = item.precedence(self.syntax_grammar);
                let associativity = item.associativity(self.syntax_grammar);
                if item.production(self.syntax_grammar).requires_eof_lookahead {
                    self.parse_table.states[state_id as usize].has_eof_gated_reduce = true;
                }
                for lookahead in self.item_set_builder.lookaheads.get(*lookaheads).iter() {
                    if item.production(self.syntax_grammar).requires_eof_lookahead
                        && lookahead != Symbol::end()
                    {
                        continue;
                    }
                    let table_entry = self
                        .terminal_entries
                        .get_or_insert_with(lookahead, ParseTableEntry::new);
                    let reduction_info = self.reduction_infos.get_mut(lookahead);

                    if table_entry.actions.is_empty() {
                        reduction_info.clear();
                    }
                    if !table_entry.actions.contains(&action) {
                        table_entry.actions.push(action);
                    }
                    reduction_info.reductions.push(Reduction {
                        action,
                        precedence,
                        symbol,
                        associativity,
                        production_index: item.prod_id,
                    });
                }
            }
        }

        let extra_end = Symbol::end_of_nonterminal_extra();
        let end = Symbol::end();
        if self.terminal_entries.contains(extra_end) && self.terminal_entries.contains(end) {
            // The unconditional return also competes at physical EOF. Resolve both sets
            // there, keeping the ordinary return for positions before EOF.
            let fallback = self.reduction_infos.get(extra_end).reductions.clone();
            self.reduction_infos
                .get_mut(end)
                .reductions
                .extend(fallback);
        }

        for (lookahead, entry) in self.terminal_entries.iter_mut() {
            let info = self.reduction_infos.get_mut(lookahead);
            if info.reductions.len() <= 1 {
                continue;
            }
            let dominated = info
                .reductions
                .iter()
                .map(|reduction| {
                    info.reductions.iter().any(|other| {
                        Self::compare_precedence(
                            self.syntax_grammar,
                            other.precedence,
                            &[other.symbol],
                            reduction.precedence,
                            &[reduction.symbol],
                            PrecedenceContext::ReduceReduce,
                        ) == Ordering::Greater
                    })
                })
                .collect::<Vec<_>>();
            if dominated.iter().all(|dominated| *dominated) {
                lookaheads_with_conflicts.insert(lookahead);
                continue;
            }
            let mut index = 0;
            info.reductions.retain(|_| {
                let keep = !dominated[index];
                index += 1;
                keep
            });
            entry.actions.clear();
            for reduction in &info.reductions {
                if !entry.actions.contains(&reduction.action) {
                    entry.actions.push(reduction.action);
                }
            }
            if entry.actions.len() > 1 {
                lookaheads_with_conflicts.insert(lookahead);
            }
        }

        let auxiliary_context = self.auxiliary_contexts.push(
            preceding_auxiliary_context,
            preceding_symbols.len(),
            auxiliary_uses,
        );

        // Having computed the successor item sets for each symbol, add a new
        // parse state for each of these item sets, and add a corresponding Shift
        // action to this state.
        let successors = self.successor_sets.take_all();
        // Non-terminals come last in symbol order.
        let (terminal_successors, non_terminal_successors) = successors.split_at(
            successors.partition_point(|(symbol, _)| symbol.non_terminal_index().is_none()),
        );
        for &(symbol, ref next_item_set) in terminal_successors {
            preceding_symbols.push(symbol);
            let next_state_id =
                self.add_parse_state(&preceding_symbols, auxiliary_context, next_item_set);
            preceding_symbols.pop();

            let entry = self
                .terminal_entries
                .get_or_insert_with(symbol, ParseTableEntry::new);
            if !entry.actions.is_empty() {
                lookaheads_with_conflicts.insert(symbol);
            }

            entry.actions.push(ParseAction::Shift {
                state: next_state_id,
                starts_extra: false,
            });
        }

        let gotos = non_terminal_successors
            .iter()
            .map(|(symbol, next_item_set)| {
                preceding_symbols.push(*symbol);
                let next_state_id =
                    self.add_parse_state(&preceding_symbols, auxiliary_context, next_item_set);
                preceding_symbols.pop();
                (*symbol, GotoAction::Goto(next_state_id))
            })
            .collect::<Vec<_>>();
        self.parse_table.states[state_id as usize]
            .nonterminal_entries
            .extend(gotos);
        self.successor_sets.recycle(successors);

        // For any symbol with multiple actions, perform conflict resolution.
        // This will either
        // * choose one action over the others using precedence or associativity
        // * keep multiple actions if this conflict has been whitelisted in the grammar
        // * fail, terminating the parser generation process
        if !lookaheads_with_conflicts.is_empty() {
            // Only finished items and items past their first step can take part in a
            // conflict. Most of a closure is neither, so find those items once per state.
            let candidates = item_set
                .entries
                .iter()
                .filter(|entry| entry.item.step_index > 0 || entry.item.is_done())
                .collect::<Vec<_>>();
            for symbol in lookaheads_with_conflicts.iter() {
                self.handle_conflict(&candidates, &preceding_symbols, auxiliary_context, symbol)?;
            }
        }

        #[cfg(feature = "load")]
        for (lookahead, entry) in self.terminal_entries.iter_mut() {
            for reduction in &self.reduction_infos.get(lookahead).reductions {
                if entry.actions.contains(&reduction.action) {
                    let keys = self
                        .item_set_builder
                        .key_map
                        .keys_for(reduction.production_index);
                    self.surviving_reduction_keys
                        .insert((reduction.symbol.index, keys.last().unwrap().cmp));
                }
            }
        }

        let allows_extras = self.terminal_entries.symbols.iter().any(|symbol| {
            !symbol.is_terminal()
                || !self.lexical_grammar.variables[symbol.index as usize].is_immediate
        });

        // Add actions for the grammar's `extra` symbols.
        let state = &mut self.parse_table.states[state_id as usize];
        // Same check as `ParseState::is_end_of_non_terminal_extra` for entries not in the table yet
        let is_end_of_non_terminal_extra = self
            .terminal_entries
            .contains(Symbol::end_of_nonterminal_extra());

        // If this state represents the end of a non-terminal extra rule, then make sure that
        // it doesn't have other successor states. Non-terminal extra rules must have
        // unambiguous endings.
        if is_end_of_non_terminal_extra {
            if self.terminal_entries.len() > 1 + usize::from(self.terminal_entries.contains(end)) {
                let parent_symbols = item_set
                    .entries
                    .iter()
                    .filter_map(|ParseItemSetEntry { item, .. }| {
                        if !item.is_augmented() && item.step_index > 0 {
                            Some(item.variable_index)
                        } else {
                            None
                        }
                    })
                    .collect::<FxHashSet<_>>();
                let parent_symbol_names = parent_symbols
                    .iter()
                    .map(|&variable_index| {
                        self.str_pool
                            .resolve(self.syntax_grammar.variables[variable_index as usize].name)
                            .to_string()
                    })
                    .collect::<Vec<_>>();

                Err(AmbiguousExtraError {
                    parent_symbols: parent_symbol_names,
                })?;
            }
        }
        // Add actions for the start tokens of each non-terminal extra rule.
        else if allows_extras {
            let reduction = if state.has_eof_gated_reduce {
                None
            } else {
                self.terminal_entries.unconditional_reduction()
            };
            for (terminal, state_id) in &self.non_terminal_extra_states {
                let starts_required_extra = item_set.entries.iter().any(|entry| {
                    let item = &entry.item;
                    item.step_index == 0
                        && self
                            .syntax_grammar
                            .extra_symbols
                            .contains(&Symbol::non_terminal(item.variable_index as usize))
                        && item.production(self.syntax_grammar).first_symbol() == Some(*terminal)
                });
                if self.terminal_entries.contains(*terminal) && !starts_required_extra {
                    continue;
                }
                let entry = self
                    .terminal_entries
                    .get_or_insert_with(*terminal, ParseTableEntry::new);
                let action = reduction.unwrap_or(ParseAction::Shift {
                    state: *state_id,
                    starts_extra: true,
                });
                if !entry.actions.contains(&action) {
                    entry.actions.push(action);
                    entry.actions.rotate_right(1);
                }
            }

            for extra_token in &self.syntax_grammar.extra_symbols {
                match extra_token.kind {
                    SymbolType::NonTerminal => {
                        if !state.nonterminal_entries.contains_key(extra_token) {
                            state
                                .nonterminal_entries
                                .insert(*extra_token, GotoAction::ShiftExtra);
                        }
                    }
                    SymbolType::Terminal | SymbolType::External => {
                        self.terminal_entries.get_or_insert_with(*extra_token, || {
                            ParseTableEntry {
                                reusable: true,
                                actions: ActionList::One(ParseAction::ShiftExtra),
                            }
                        });
                    }
                    SymbolType::End | SymbolType::EndOfNonTerminalExtra => unreachable!(),
                }
            }
        }

        if let Some(keyword_capture_token) = self.syntax_grammar.word_token {
            let reserved_word_set_id = item_set
                .entries
                .iter()
                .filter_map(|entry| {
                    if let Some(next_step) = entry.item.step(self.syntax_grammar) {
                        if next_step.symbol() == keyword_capture_token {
                            Some(ReservedWordSetId(u32::from(next_step.reserved)))
                        } else {
                            None
                        }
                    } else if self
                        .item_set_builder
                        .lookaheads
                        .get(entry.lookaheads)
                        .contains(keyword_capture_token)
                    {
                        Some(entry.following_reserved_word_set)
                    } else {
                        None
                    }
                })
                .max();
            if let Some(reserved_word_set_id) = reserved_word_set_id {
                state.reserved_words =
                    self.syntax_grammar.reserved_word_sets[reserved_word_set_id.0 as usize].clone();
            }
        }

        // Every state stays in the table until minimization, so store its terminal entries as
        // interned action lists, with no spare capacity, and give back the capacity its
        // non-terminal map grew into.
        state
            .terminal_entries
            .reserve_exact(self.terminal_entries.len());
        state
            .terminal_entries
            .extend(self.terminal_entries.drain().map(|(symbol, entry)| {
                let index = self
                    .parse_table
                    .action_lists
                    .intern(&mut self.action_list_ids, entry.actions);
                (symbol, ActionListId::new(index, entry.reusable))
            }));
        state.nonterminal_entries.shrink_to_fit();

        Ok(())
    }

    fn handle_conflict(
        &mut self,
        candidates: &[&ParseItemSetEntry],
        preceding_symbols: &SymbolSequence,
        auxiliary_context: Option<AuxiliaryContextId>,
        conflicting_lookahead: Symbol,
    ) -> BuildTableResult<()> {
        let entry = self
            .terminal_entries
            .get_mut(conflicting_lookahead)
            .unwrap();
        let reduction_info = self.reduction_infos.get(conflicting_lookahead);

        // Determine which items in the set conflict with each other, and the
        // precedences associated with SHIFT vs REDUCE actions.
        let mut considered_associativity = false;
        let mut can_repeat_rest = false;
        let mut shift_precedence = Vec::<(Precedence, Symbol)>::new();
        let mut conflicting_items = BTreeSet::new();
        for ParseItemSetEntry {
            item, lookaheads, ..
        } in candidates
        {
            if let Some(step) = item.step(self.syntax_grammar) {
                if item.step_index > 0
                    && self
                        .item_set_builder
                        .first_set(step.symbol())
                        .contains(conflicting_lookahead)
                {
                    if item.variable_index != u32::MAX {
                        conflicting_items.insert(item);
                    }

                    let p = (
                        item.precedence(self.syntax_grammar),
                        Symbol::non_terminal(item.variable_index as usize),
                    );
                    if let Err(i) = shift_precedence.binary_search(&p) {
                        shift_precedence.insert(i, p);
                    }
                }
            } else if item.variable_index != u32::MAX && {
                let follows = self.item_set_builder.lookaheads.get(*lookaheads);
                follows.contains(conflicting_lookahead)
                    || (conflicting_lookahead.is_eof()
                        && follows.contains(Symbol::end_of_nonterminal_extra()))
            } {
                conflicting_items.insert(item);
            }
        }

        if matches!(entry.actions.last(), Some(ParseAction::Shift { .. })) {
            // If all of the items in the conflict belong to one auxiliary rule, the conflict is
            // about where one repetition ends.
            let conflicting_variable_index =
                conflicting_items.iter().next().unwrap().variable_index;
            let repeat = Symbol::non_terminal(conflicting_variable_index as usize);
            let is_in_repeat = self.syntax_grammar.variables[conflicting_variable_index as usize]
                .is_auxiliary()
                && conflicting_items
                    .iter()
                    .all(|item| item.variable_index == conflicting_variable_index);

            // The binary rule `repeat -> repeat repeat` is ambiguous on purpose; resolve it to
            // reduce.
            if is_in_repeat
                && conflicting_items.iter().all(|item| {
                    is_concatenation(item.production(self.syntax_grammar).steps, repeat)
                })
            {
                entry.actions.pop();
                return Ok(());
            }

            let mut has_left_assoc = false;
            let mut has_right_assoc = false;
            let mut has_non_assoc = false;
            for reduction in &reduction_info.reductions {
                match reduction.associativity {
                    Some(Associativity::Left) => has_left_assoc = true,
                    Some(Associativity::Right) => has_right_assoc = true,
                    None => has_non_assoc = true,
                }
            }

            // If the SHIFT action has higher precedence, remove all the REDUCE actions.
            let mut shift_is_less = false;
            let mut shift_is_equal = false;
            let mut shift_is_more = false;
            for p in shift_precedence {
                for reduction in &reduction_info.reductions {
                    match Self::compare_precedence(
                        self.syntax_grammar,
                        p.0,
                        &[p.1],
                        reduction.precedence,
                        &[reduction.symbol],
                        PrecedenceContext::ShiftReduce,
                    ) {
                        Ordering::Greater => shift_is_more = true,
                        Ordering::Less => shift_is_less = true,
                        Ordering::Equal => shift_is_equal = true,
                    }
                }
            }

            if shift_is_more && !shift_is_less {
                entry.actions.keep_last();
            }
            // If the REDUCE actions have higher precedence, remove the SHIFT action.
            else if shift_is_less && !shift_is_more {
                // Exception: if one SHIFT interpretation ties the REDUCE actions in
                // precedence while another has lower precedence, and the REDUCE
                // actions are purely right associative, honor that right
                // associativity by shifting rather than reducing. The
                // lower-precedence interpretation coexists with the tying one, so on
                // its own it must not force a REDUCE that would flip the tie to left
                // associative.
                if shift_is_equal
                    && matches!(
                        (has_left_assoc, has_non_assoc, has_right_assoc,),
                        (false, false, true)
                    )
                {
                    entry.actions.keep_last();
                } else {
                    entry.actions.pop();
                    conflicting_items.retain(|item| item.is_done());
                }
            }
            // If the SHIFT and REDUCE actions have the same precedence, consider
            // the REDUCE actions' associativity.
            else if !shift_is_less && !shift_is_more {
                considered_associativity = true;

                // If all Reduce actions are left associative, remove the SHIFT action.
                // If all Reduce actions are right associative, remove the REDUCE actions.
                match (has_left_assoc, has_non_assoc, has_right_assoc) {
                    (true, false, false) => {
                        entry.actions.pop();
                        conflicting_items.retain(|item| item.is_done());
                    }
                    (false, false, true) => {
                        entry.actions.keep_last();
                    }
                    _ => {
                        // A repeated choice can contain itself, so only alternatives that start at
                        // the same token are known to belong to the same repetition.
                        let step_index = conflicting_items.iter().next().unwrap().step_index;
                        can_repeat_rest = is_in_repeat
                            && entry.actions.len() == 2
                            && conflicting_items.iter().all(|item| {
                                item.step_index == step_index
                                    && item.production(self.syntax_grammar).dynamic_precedence == 0
                                    && (item.is_done()
                                        || self.is_rest_repeatable(item, conflicting_lookahead))
                            })
                            && !self.can_follow_repetition(repeat, conflicting_lookahead);
                    }
                }
            }
        }

        // If all of the actions but one have been eliminated, then there's no problem.
        let entry = self
            .terminal_entries
            .get_mut(conflicting_lookahead)
            .unwrap();
        if entry.actions.len() == 1 {
            return Ok(());
        }

        let legacy_conflict = self.conflict_symbols(
            &conflicting_items,
            auxiliary_context,
            preceding_symbols.len(),
        );
        conflicting_items.retain(|item| {
            !item.is_done()
                || reduction_info.reductions.iter().any(|reduction| {
                    reduction.symbol.index == item.variable_index
                        && reduction.production_index == item.prod_id
                })
        });
        let actual_conflict = self.conflict_symbols(
            &conflicting_items,
            auxiliary_context,
            preceding_symbols.len(),
        );

        for conflict in [&actual_conflict, &legacy_conflict] {
            if self.syntax_grammar.expected_conflicts.contains(conflict) {
                self.actual_conflicts.remove(conflict);
                return Ok(());
            }
        }

        // The rest of the longer alternative is an alternative of its own, so reducing keeps the
        // input valid, as for the `;` in `repeat(choice(seq(method, optional(';')), ';'))`.
        if can_repeat_rest {
            self.terminal_entries
                .get_mut(conflicting_lookahead)
                .unwrap()
                .actions
                .pop();
            return Ok(());
        }

        let mut conflict_error = ConflictError {
            repetition_rules: self.repetition_owners(
                preceding_symbols,
                &conflicting_items,
                auxiliary_context,
            ),
            ..ConflictError::default()
        };
        for &symbol in preceding_symbols {
            conflict_error
                .symbol_sequence
                .push(self.symbol_name(symbol));
        }
        conflict_error.conflicting_lookahead = self.symbol_name(conflicting_lookahead);

        let interpretations = conflicting_items
            .iter()
            .map(|item| {
                let preceding_symbols = preceding_symbols
                    .iter()
                    .take(preceding_symbols.len() - item.step_index as usize)
                    .map(|&symbol| self.symbol_name(symbol))
                    .collect::<Vec<_>>();

                let variable_name = self
                    .str_pool
                    .resolve(self.syntax_grammar.variables[item.variable_index as usize].name)
                    .to_string();

                let production_step_symbols = item
                    .production(self.syntax_grammar)
                    .steps
                    .iter()
                    .map(|step| self.symbol_name(step.symbol()))
                    .collect::<Vec<_>>();

                let precedence = match item.precedence(self.syntax_grammar) {
                    Precedence::None => None,
                    _ => Some(prec_display(
                        item.precedence(self.syntax_grammar),
                        self.str_pool,
                    )),
                };

                let associativity = item
                    .associativity(self.syntax_grammar)
                    .map(|assoc| format!("{assoc:?}"));

                Interpretation {
                    preceding_symbols,
                    variable_name,
                    production_step_symbols,
                    step_index: item.step_index,
                    done: item.is_done(),
                    conflicting_lookahead: self.symbol_name(conflicting_lookahead),
                    precedence,
                    associativity,
                    requires_eof_lookahead: item
                        .production(self.syntax_grammar)
                        .requires_eof_lookahead,
                }
            })
            .collect::<Vec<_>>();
        conflict_error.possible_interpretations = interpretations;

        let variable_index = conflicting_items.iter().next().unwrap().variable_index;
        let is_in_repeat = self.syntax_grammar.variables[variable_index as usize].is_auxiliary()
            && conflicting_items
                .iter()
                .all(|item| item.variable_index == variable_index);

        let mut shift_items = Vec::new();
        let mut reduce_items = Vec::new();
        for item in conflicting_items {
            if item.is_done() {
                reduce_items.push(item);
            } else {
                shift_items.push(item);
            }
        }
        shift_items.sort_unstable();
        reduce_items.sort_unstable();

        let get_rule_names = |items: &[&ParseItem]| -> Vec<String> {
            let mut last_rule_id = None;
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                if last_rule_id == Some(item.variable_index) {
                    continue;
                }
                last_rule_id = Some(item.variable_index);
                result.push(self.symbol_name(Symbol::non_terminal(item.variable_index as usize)));
            }

            result
        };

        // The generated rule of a repetition has no declaration to edit, so do not name it.
        if is_in_repeat {
            conflict_error
                .possible_resolutions
                .push(Resolution::RepeatedAlternative {
                    associativity: false,
                });
            if considered_associativity {
                conflict_error
                    .possible_resolutions
                    .push(Resolution::RepeatedAlternative {
                        associativity: true,
                    });
            }
        } else if actual_conflict.len() > 1 {
            if !shift_items.is_empty() {
                let names = get_rule_names(&shift_items);
                conflict_error
                    .possible_resolutions
                    .push(Resolution::Precedence { symbols: names });
            }

            for item in &reduce_items {
                let name = self.symbol_name(Symbol::non_terminal(item.variable_index as usize));
                conflict_error
                    .possible_resolutions
                    .push(Resolution::Precedence {
                        symbols: vec![name],
                    });
            }
        }

        if considered_associativity && !is_in_repeat {
            let names = get_rule_names(&reduce_items);
            conflict_error
                .possible_resolutions
                .push(Resolution::Associativity { symbols: names });
        }

        conflict_error
            .possible_resolutions
            .push(Resolution::AddConflict {
                symbols: actual_conflict
                    .iter()
                    .map(|&s| self.symbol_name(s))
                    .collect(),
            });

        self.actual_conflicts.insert(actual_conflict);

        Err(conflict_error)?
    }

    fn repetition_owners(
        &self,
        preceding_symbols: &[Symbol],
        items: &BTreeSet<&ParseItem>,
        auxiliary_context: Option<AuxiliaryContextId>,
    ) -> Vec<(String, Vec<String>)> {
        let contextual_symbols = items
            .iter()
            .map(|item| Symbol::non_terminal(item.variable_index as usize))
            .collect::<BTreeSet<_>>();
        preceding_symbols
            .iter()
            .copied()
            .chain(contextual_symbols.iter().copied())
            .chain(items.iter().flat_map(|item| {
                item.production(self.syntax_grammar)
                    .steps
                    .iter()
                    .map(|step| step.symbol())
            }))
            .filter(|symbol| {
                symbol.kind == SymbolType::NonTerminal
                    && self.syntax_grammar.variables[symbol.index as usize].is_auxiliary()
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|symbol| {
                let mut parents = self.repetition_parents(
                    symbol,
                    items,
                    auxiliary_context,
                    preceding_symbols.len(),
                    false,
                );
                let positions = preceding_symbols
                    .iter()
                    .enumerate()
                    .filter_map(|(position, preceding)| (*preceding == symbol).then_some(position))
                    .chain(items.iter().filter_map(|item| {
                        (item.variable_index == symbol.index)
                            .then_some(preceding_symbols.len() - item.step_index as usize)
                    }))
                    .collect::<BTreeSet<_>>();
                for position in positions {
                    parents.extend(
                        self.repetition_parents(
                            symbol,
                            &BTreeSet::new(),
                            self.auxiliary_contexts
                                .at_position(auxiliary_context, position),
                            preceding_symbols.len(),
                            true,
                        ),
                    );
                }
                (
                    self.symbol_name(symbol),
                    parents
                        .into_iter()
                        .map(|parent| self.symbol_name(parent))
                        .collect(),
                )
            })
            .collect()
    }

    fn repetition_parents(
        &self,
        symbol: Symbol,
        items: &BTreeSet<&ParseItem>,
        auxiliary_context: Option<AuxiliaryContextId>,
        path_length: usize,
        has_contextual_occurrence: bool,
    ) -> BTreeSet<Symbol> {
        let roots = self
            .containing_rules(symbol, items, auxiliary_context, path_length)
            .chain(has_contextual_occurrence.then_some((symbol, auxiliary_context)));
        self.resolve_repetition_owners(roots)
    }

    fn containing_rules<'b>(
        &'b self,
        symbol: Symbol,
        items: &'b BTreeSet<&ParseItem>,
        auxiliary_context: Option<AuxiliaryContextId>,
        path_length: usize,
    ) -> impl Iterator<Item = (Symbol, Option<AuxiliaryContextId>)> + 'b {
        items.iter().filter_map(move |item| {
            let parent = Symbol::non_terminal(item.variable_index as usize);
            (parent != symbol
                && item
                    .production(self.syntax_grammar)
                    .steps
                    .iter()
                    .any(|step| step.symbol() == symbol))
            .then(|| {
                (
                    parent,
                    self.auxiliary_contexts
                        .at_position(auxiliary_context, path_length - item.step_index as usize),
                )
            })
        })
    }

    fn conflict_symbols(
        &self,
        items: &BTreeSet<&ParseItem>,
        auxiliary_context: Option<AuxiliaryContextId>,
        path_length: usize,
    ) -> Vec<Symbol> {
        let mut symbols = Vec::new();
        let mut repetitions = Vec::new();
        for item in items {
            let symbol = Symbol::non_terminal(item.variable_index as usize);
            if self.syntax_grammar.variables[symbol.index as usize].is_auxiliary() {
                repetitions.push((
                    symbol,
                    self.auxiliary_contexts
                        .at_position(auxiliary_context, path_length - item.step_index as usize),
                ));
            } else {
                symbols.push(symbol);
            }
        }
        symbols.extend(self.resolve_repetition_owners(repetitions));
        for symbol in &mut symbols {
            *symbol = self.syntax_grammar.conflict_owner(*symbol);
        }
        symbols.sort_unstable();
        symbols.dedup();
        symbols
    }

    fn resolve_repetition_owners(
        &self,
        roots: impl IntoIterator<Item = (Symbol, Option<AuxiliaryContextId>)>,
    ) -> BTreeSet<Symbol> {
        let mut pending = roots
            .into_iter()
            .map(|(symbol, context)| (symbol, context, Vec::new()))
            .collect::<Vec<_>>();
        let mut visited = BTreeSet::new();
        let mut parents = BTreeSet::new();
        while let Some((symbol, context, mut ancestors)) = pending.pop() {
            let position = (symbol, context.map(AuxiliaryContextId::index));
            if let Some(start) = ancestors.iter().position(|ancestor| *ancestor == position) {
                pending.extend(ancestors[start..].iter().filter_map(|&(member, index)| {
                    index.map(|index| {
                        (
                            member,
                            self.auxiliary_contexts.contexts[index].predecessor,
                            Vec::new(),
                        )
                    })
                }));
                continue;
            }
            if !visited.insert(position) {
                continue;
            }
            if !self.syntax_grammar.variables[symbol.index as usize].is_auxiliary() {
                parents.insert(symbol);
                continue;
            }
            ancestors.push(position);
            if let Some((id, enclosing)) =
                self.auxiliary_contexts
                    .find_parents(context, symbol.index as usize, |parents| {
                        parents.iter().any(|parent| parent.symbol != symbol)
                    })
            {
                pending.extend(
                    enclosing
                        .iter()
                        .filter(|parent| parent.symbol != symbol)
                        .map(|parent| {
                            let origin = self.auxiliary_contexts.at_position(
                                Some(id),
                                self.auxiliary_contexts.contexts[id.index()].path_length
                                    - parent.step_index as usize,
                            );
                            (parent.symbol, origin, ancestors.clone())
                        }),
                );
            }
        }
        parents
    }

    /// Whether the rest of an unfinished alternative of a repeated choice is an alternative of its
    /// own, and the only one that can start with the lookahead.
    fn is_rest_repeatable(&self, item: &ParseItem, lookahead: Symbol) -> bool {
        let content = |step: &ProductionStep| {
            (
                step.symbol(),
                step.precedence(),
                step.associativity(),
                step.reserved,
            )
        };
        let longer = item.production(self.syntax_grammar);
        let rest = &longer.steps[item.step_index as usize..];
        let repeat = Symbol::non_terminal(item.variable_index as usize);
        let mut alternatives = self
            .syntax_grammar
            .variable_prod_ids(item.variable_index as usize)
            .map(|id| self.syntax_grammar.production(id))
            .filter(|alternative| {
                !is_concatenation(alternative.steps, repeat)
                    && alternative.steps.first().is_some_and(|step| {
                        self.item_set_builder
                            .first_set(step.symbol())
                            .contains(lookahead)
                    })
            })
            .peekable();
        alternatives.peek().is_some()
            && alternatives.all(|alternative| {
                alternative.dynamic_precedence == 0
                    && (longer.requires_eof_lookahead || !alternative.requires_eof_lookahead)
                    && rest
                        .iter()
                        .map(content)
                        .eq(alternative.steps.iter().map(content))
            })
    }

    fn can_follow_repetition(&self, repeat: Symbol, lookahead: Symbol) -> bool {
        let mut seen = FxHashSet::default();
        let mut pending = vec![repeat];
        while let Some(symbol) = pending.pop() {
            if !seen.insert(symbol) {
                continue;
            }
            for index in 0..self.syntax_grammar.variables.len() {
                let variable = Symbol::non_terminal(index);
                for id in self.syntax_grammar.variable_prod_ids(index) {
                    let steps = self.syntax_grammar.production(id).steps;
                    if variable == repeat && is_concatenation(steps, repeat) {
                        continue;
                    }
                    for (position, _) in steps
                        .iter()
                        .enumerate()
                        .filter(|(_, step)| step.symbol() == symbol)
                    {
                        match steps.get(position + 1).map(|next| next.symbol()) {
                            // The next element of an outer list can start with the lookahead.
                            None if variable == repeat => return true,
                            None => pending.push(variable),
                            Some(next) => {
                                if self.item_set_builder.first_set(next).contains(lookahead) {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    }

    fn compare_precedence(
        grammar: &SyntaxGrammar,
        left: Precedence,
        left_symbols: &[Symbol],
        right: Precedence,
        right_symbols: &[Symbol],
        context: PrecedenceContext,
    ) -> Ordering {
        let precedence_entry_matches =
            |entry: &PrecedenceEntry, precedence: Precedence, symbols: &[Symbol]| -> bool {
                match entry {
                    PrecedenceEntry::Name(n) => precedence == Precedence::Name(*n),
                    PrecedenceEntry::Symbol(n) => symbols.iter().any(|&s| {
                        grammar.variables[grammar.conflict_owner(s).index as usize].name == *n
                    }),
                }
            };

        match (left, right) {
            (Precedence::Integer(l), Precedence::Integer(r)) if l != 0 || r != 0 => l.cmp(&r),
            (Precedence::Integer(l), Precedence::None) if l != 0 => l.cmp(&0),
            (Precedence::None, Precedence::Integer(r)) if r != 0 => 0.cmp(&r),

            _ => grammar
                .precedence_orderings
                .iter()
                .find_map(|list| {
                    let (mut left_index, mut right_index, mut shared_index) = (None, None, None);
                    for (index, entry) in list.iter().enumerate() {
                        let matches_left = precedence_entry_matches(entry, left, left_symbols);
                        let matches_right = precedence_entry_matches(entry, right, right_symbols);
                        match (matches_left, matches_right) {
                            (true, true) if matches!(context, PrecedenceContext::ReduceReduce) => {
                                shared_index.get_or_insert(index);
                            }
                            (true, _) => {
                                left_index.get_or_insert(index);
                            }
                            (false, true) => {
                                right_index.get_or_insert(index);
                            }
                            _ => {}
                        }
                    }
                    left_index
                        .or(shared_index)
                        .zip(right_index.or(shared_index))
                        .map(|(left, right)| right.cmp(&left))
                        .filter(|ordering| *ordering != Ordering::Equal)
                })
                .unwrap_or(Ordering::Equal),
        }
    }

    fn get_production_id(&mut self, item: &ParseItem) -> ProductionInfoId {
        debug_assert_ne!(item.prod_id, START_PRODUCTION_ID);
        if let Some(id) = self.production_info_ids_by_prod_id[item.prod_id as usize] {
            return id;
        }
        let mut production_info = ProductionInfo {
            alias_sequence: Vec::new(),
            field_map: BTreeMap::new(),
        };

        for (i, step) in item
            .production(self.syntax_grammar)
            .steps
            .iter()
            .enumerate()
        {
            production_info.alias_sequence.push(step.alias());
            if let Some(field_name) = step.field() {
                production_info
                    .field_map
                    .entry(field_name)
                    .or_default()
                    .push(FieldLocation {
                        index: i as u32,
                        inherited: false,
                    });
            }

            if step.symbol().kind == SymbolType::NonTerminal
                && !self.syntax_grammar.variables[step.symbol().index as usize]
                    .kind
                    .is_visible()
            {
                let info = &self.variable_info[step.symbol().index as usize];
                for &field_name in info.fields.keys() {
                    production_info
                        .field_map
                        .entry(field_name)
                        .or_default()
                        .push(FieldLocation {
                            index: i as u32,
                            inherited: true,
                        });
                }
            }
        }

        while production_info.alias_sequence.last() == Some(&None) {
            production_info.alias_sequence.pop();
        }

        if item.production(self.syntax_grammar).steps.len()
            > self.parse_table.max_aliased_production_length
        {
            self.parse_table.max_aliased_production_length =
                item.production(self.syntax_grammar).steps.len();
        }

        let production_infos = &mut self.parse_table.production_infos;
        let id = match self.production_info_ids.entry(
            FxBuildHasher.hash_one(&production_info),
            |&id| production_infos[id as usize] == production_info,
            |&id| FxBuildHasher.hash_one(&production_infos[id as usize]),
        ) {
            hash_table::Entry::Occupied(entry) => *entry.get(),
            hash_table::Entry::Vacant(entry) => {
                let id = production_infos.len() as ProductionInfoId;
                entry.insert(id);
                production_infos.push(production_info);
                id
            }
        };
        self.production_info_ids_by_prod_id[item.prod_id as usize] = Some(id);
        id
    }

    fn symbol_name(&self, symbol: Symbol) -> String {
        match symbol.kind {
            SymbolType::End | SymbolType::EndOfNonTerminalExtra => "EOF".to_string(),
            SymbolType::External => self
                .str_pool
                .resolve(self.syntax_grammar.external_tokens[symbol.index as usize].name)
                .to_string(),
            SymbolType::NonTerminal => self
                .str_pool
                .resolve(self.syntax_grammar.variables[symbol.index as usize].name)
                .to_string(),
            SymbolType::Terminal => {
                let variable = &self.lexical_grammar.variables[symbol.index as usize];
                if variable.kind == VariableType::Named {
                    self.str_pool.resolve(variable.name).to_string()
                } else {
                    format!("'{}'", self.str_pool.resolve(variable.name))
                }
            }
        }
    }
}

pub fn build_parse_table<'a>(
    syntax_grammar: &'a SyntaxGrammar,
    lexical_grammar: &'a LexicalGrammar,
    item_set_builder: ParseItemSetBuilder<'a>,
    variable_info: &'a [VariableInfo],
    str_pool: &'a StrPool,
    diagnostics: &mut Vec<Diagnostic>,
) -> BuildTableResult<(ParseTable, ParseStateInfo<'a>)> {
    ParseTableBuilder::new(
        syntax_grammar,
        lexical_grammar,
        item_set_builder,
        variable_info,
        str_pool,
    )
    .build(diagnostics)
}

/// Whether these are the steps of the production `repeat -> repeat repeat` that the generator adds
/// to a repetition. An alternative of a hidden rule can have the same symbols, but not plain steps.
fn is_concatenation(steps: &[ProductionStep], repeat: Symbol) -> bool {
    steps == [ProductionStep::pack(repeat, Precedence::None, None, None, None, 0); 2]
}

use std::hash::{BuildHasher as _, Hash};

use hashbrown::{HashTable, hash_table};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use super::item::{
    ItemKeyMap, ParseItem, ParseItemDisplay, ParseItemSet, ParseItemSetEntry, TokenSetDisplay,
};
use crate::{
    bitvec::{BitVec, SetBitsIter},
    build_tables::item::{LookaheadSetId, LookaheadSetPool},
    grammars::{
        InlinedProductionMap, LexicalGrammar, ProductionStep, ReservedWordSetId, SyntaxGrammar,
    },
    rules::{Symbol, SymbolType, TokenSet},
    strpool::StrPool,
};

#[derive(Clone, Copy, Debug)]
struct TransitiveClosureAddition<'a> {
    item: ParseItem<'a>,
    info: AdditionInfo,
    rank: FirstStepRank,
}

/// [`FollowSetInfo`] with an interned lookahead set and word-token membership precomputed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct AdditionInfo {
    lookaheads: LookaheadSetId,
    reserved_lookaheads: ReservedWordSetId,
    propagation: Propagation,
    contains_word: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Propagation {
    #[default]
    None,
    End,
    All,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum EofNullable {
    #[default]
    Never,
    // Inlining removes EOF-gated alternatives followed by another step.
    LastStep,
    Anywhere,
}

/// the mutable accumulator for a non-terminal's follow set. `lookaheads` is a
/// working `TokenSet` that can be unioned incrementally during traversal, to be
/// interned into [`AdditionInfo`] once complete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FollowSetInfo {
    lookaheads: TokenSet,
    reserved_lookaheads: ReservedWordSetId,
    propagation: Propagation,
}

impl FollowSetInfo {
    fn merge(
        &mut self,
        tokens: &TokenSet,
        reserved: ReservedWordSetId,
        propagation: Propagation,
    ) -> bool {
        let new_tokens = self.lookaheads.insert_all(tokens);
        let changed =
            new_tokens || reserved > self.reserved_lookaheads || propagation > self.propagation;
        self.reserved_lookaheads = self.reserved_lookaheads.max(reserved);
        self.propagation = self.propagation.max(propagation);
        changed
    }
}

pub struct ParseItemSetBuilder<'a> {
    syntax_grammar: &'a SyntaxGrammar,
    first_sets: FxHashMap<Symbol, TokenSet>,
    /// Each FIRST set interned, for closure propagation by id
    first_set_ids: FxHashMap<Symbol, LookaheadSetId>,
    reserved_first_sets: FxHashMap<Symbol, ReservedWordSetId>,
    last_sets: FxHashMap<Symbol, TokenSet>,
    eof_nullable: Vec<EofNullable>,
    inlines: &'a InlinedProductionMap,
    pub key_map: &'a ItemKeyMap,
    pub lookaheads: LookaheadSetPool,
    transitive_closure_additions: Vec<Vec<TransitiveClosureAddition<'a>>>,
    closure_scratch: ClosureEntries<'a>,
    closure_follow_contexts: Vec<Option<(LookaheadSetId, ReservedWordSetId)>>,
}

fn push_unique<T: Eq + Hash>(vector: &mut Vec<T>, indices: &mut HashTable<u32>, value: T) {
    let hash = FxBuildHasher.hash_one(&value);
    if let hash_table::Entry::Vacant(entry) = indices.entry(
        hash,
        |&index| vector[index as usize] == value,
        |&index| FxBuildHasher.hash_one(&vector[index as usize]),
    ) {
        entry.insert(vector.len() as u32);
        vector.push(value);
    }
}

/// An item's position among all the items that a closure can hold at their first step
/// (`step_index` 0), in item order. See [`FirstStepRanks`].
#[derive(Clone, Copy, Debug)]
struct FirstStepRank(u32);

impl FirstStepRank {
    const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Everything that `ParseItem`'s `Eq` and `Ord` compare between items at their first step,
/// which have nothing before their dot. The fields are declared in the order that `Ord`
/// compares them, so the derived `Ord` orders keys the way it orders their items.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct FirstStepKey {
    variable_index: u32,
    cmp: u32,
}

impl FirstStepKey {
    fn new(item: &ParseItem) -> Self {
        assert!(item.step_index == 0 && !item.has_preceding_inherited_fields);
        Self {
            variable_index: item.variable_index,
            cmp: item.keys[0].cmp,
        }
    }
}

#[derive(Default)]
struct FirstStepRanks(FxHashMap<FirstStepKey, FirstStepRank>);

impl FirstStepRanks {
    fn new<'a>(items: impl Iterator<Item = ParseItem<'a>>) -> Self {
        let mut keys = items
            .map(|item| FirstStepKey::new(&item))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        Self(
            keys.into_iter()
                .enumerate()
                .map(|(rank, key)| (key, FirstStepRank(rank as u32)))
                .collect(),
        )
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn rank(&self, item: &ParseItem) -> FirstStepRank {
        // INVARIANT: every item at its first step has a rank
        *self.0.get(&FirstStepKey::new(item)).unwrap()
    }
}

/// The entries of a closure while [`ParseItemSetBuilder::transitive_closure`] builds it:
/// found by item as they're added, and taken out in item order once it's complete.
///
/// Items are ordered by `step_index` first, so the items at their first step come before
/// all the others. Most of a closure's items are at their first step, and each of those has
/// a [`FirstStepRank`] and a slot for its entry. The rest are kernel items past their first
/// step, which are found by hash and sorted.
#[derive(Default)]
struct ClosureEntries<'a> {
    ranks: FirstStepRanks,
    first_step: Vec<Option<ParseItemSetEntry<'a>>>,
    occupied: BitVec,
    first_step_len: usize,
    later: Vec<ParseItemSetEntry<'a>>,
    later_indices: HashTable<u32>,
}

impl<'a> ClosureEntries<'a> {
    fn new(ranks: FirstStepRanks) -> Self {
        let mut occupied = BitVec::new();
        occupied.resize(ranks.len(), false);
        Self {
            first_step: vec![None; ranks.len()],
            ranks,
            occupied,
            first_step_len: 0,
            later: Vec::new(),
            later_indices: HashTable::new(),
        }
    }

    #[inline]
    fn addition_entry(
        &mut self,
        addition: &TransitiveClosureAddition<'a>,
    ) -> &mut ParseItemSetEntry<'a> {
        self.first_step_entry(addition.rank, addition.item)
    }

    fn kernel_entry(&mut self, item: ParseItem<'a>) -> &mut ParseItemSetEntry<'a> {
        // A kernel's items are past their first step, except for the start item.
        if item.step_index == 0 {
            let rank = self.ranks.rank(&item);
            self.first_step_entry(rank, item)
        } else {
            self.later_entry(item)
        }
    }

    #[inline]
    fn first_step_entry(
        &mut self,
        rank: FirstStepRank,
        item: ParseItem<'a>,
    ) -> &mut ParseItemSetEntry<'a> {
        let slot = &mut self.first_step[rank.index()];
        if slot.is_none() {
            self.occupied.set(rank.index(), true);
            self.first_step_len += 1;
        }
        slot.get_or_insert_with(|| Self::new_entry(item))
    }

    fn later_entry(&mut self, item: ParseItem<'a>) -> &mut ParseItemSetEntry<'a> {
        let later = &mut self.later;
        let index = match self.later_indices.entry(
            FxBuildHasher.hash_one(item),
            |&index| later[index as usize].item == item,
            |&index| FxBuildHasher.hash_one(later[index as usize].item),
        ) {
            hash_table::Entry::Occupied(entry) => *entry.get(),
            hash_table::Entry::Vacant(entry) => {
                let index = later.len() as u32;
                entry.insert(index);
                later.push(Self::new_entry(item));
                index
            }
        };
        &mut later[index as usize]
    }

    fn new_entry(item: ParseItem<'a>) -> ParseItemSetEntry<'a> {
        ParseItemSetEntry {
            item,
            lookaheads: LookaheadSetPool::EMPTY,
            following_reserved_word_set: ReservedWordSetId::default(),
        }
    }

    fn take_item_set(&mut self) -> ParseItemSet<'a> {
        let mut entries = Vec::with_capacity(self.first_step_len + self.later.len());
        let first_step = &mut self.first_step;
        entries.extend(SetBitsIter::new(self.occupied.as_slice()).map(|rank| {
            // INVARIANT: occupied ranks have entries
            first_step[rank].take().unwrap()
        }));
        self.occupied.unset_all();
        self.first_step_len = 0;
        // Past their first step, these all come after the entries above.
        self.later.sort_unstable_by(|a, b| a.item.cmp(&b.item));
        entries.append(&mut self.later);
        self.later_indices.clear();
        ParseItemSet { entries }
    }
}

impl<'a> ParseItemSetBuilder<'a> {
    #[must_use]
    pub fn new(
        syntax_grammar: &'a SyntaxGrammar,
        lexical_grammar: &'a LexicalGrammar,
        inlines: &'a InlinedProductionMap,
        key_map: &'a ItemKeyMap,
    ) -> Self {
        let mut result = Self {
            syntax_grammar,
            first_sets: FxHashMap::default(),
            first_set_ids: FxHashMap::default(),
            reserved_first_sets: FxHashMap::default(),
            last_sets: FxHashMap::default(),
            eof_nullable: eof_nullable_variables(syntax_grammar),
            inlines,
            key_map,
            lookaheads: LookaheadSetPool::new(),
            transitive_closure_additions: Vec::new(),
            closure_scratch: ClosureEntries::default(),
            closure_follow_contexts: vec![None; syntax_grammar.variables.len()],
        };

        // For each grammar symbol, populate the FIRST and LAST sets: the set of
        // terminals that appear at the beginning and end that symbol's productions,
        // respectively.
        // For a terminal symbol, the FIRST and LAST sets just consist of the
        // terminal itself.
        let n_terminals = lexical_grammar.variables.len();
        let n_externals = syntax_grammar.external_tokens.len();

        for i in 0..n_terminals {
            let symbol = Symbol::terminal(i);
            let mut set = TokenSet::with_capacity(n_terminals, n_externals);
            set.insert(symbol);
            result.first_sets.insert(symbol, set.clone());
            result.last_sets.insert(symbol, set);
            result
                .reserved_first_sets
                .insert(symbol, ReservedWordSetId::default());
        }

        for i in 0..n_externals {
            let symbol = Symbol::external(i);
            let mut set = TokenSet::with_capacity(n_terminals, n_externals);
            set.insert(symbol);
            result.first_sets.insert(symbol, set.clone());
            result.last_sets.insert(symbol, set);
            result
                .reserved_first_sets
                .insert(symbol, ReservedWordSetId::default());
        }

        // The FIRST set of a non-terminal `i` is the union of the FIRST sets
        // of all the symbols that appear at the beginnings of i's productions. Some
        // of these symbols may themselves be non-terminals, so this is a recursive
        // definition.
        //
        // Rather than computing these sets using recursion, we use an explicit stack
        // called `symbols_to_process`.
        let mut symbols_to_process = Vec::new();
        let mut processed_non_terminals = FxHashSet::default();
        for i in 0..syntax_grammar.variables.len() {
            let symbol = Symbol::non_terminal(i);
            let first_set = result.first_sets.entry(symbol).or_default();
            let reserved_first_set = result.reserved_first_sets.entry(symbol).or_default();

            processed_non_terminals.clear();
            symbols_to_process.clear();
            symbols_to_process.push(symbol);
            while let Some(sym) = symbols_to_process.pop() {
                for prod_id in syntax_grammar
                    .variable_prod_ids(sym.index as usize)
                    .flat_map(|id| inlines.initial_prod_ids(id))
                {
                    if let Some(step) = syntax_grammar.production(prod_id).steps.first() {
                        let symbol = step.symbol();
                        if symbol.is_terminal() || symbol.is_external() {
                            first_set.insert(symbol);
                        } else if processed_non_terminals.insert(symbol) {
                            symbols_to_process.push(symbol);
                        }
                        // Only the steps of the word itself decide what it reserves there.
                        if syntax_grammar.word_token == Some(symbol) {
                            *reserved_first_set = (*reserved_first_set)
                                .max(ReservedWordSetId(u32::from(step.reserved)));
                        }
                    }
                }
            }

            // The LAST set is defined in a similar way to the FIRST set.
            let last_set = result.last_sets.entry(symbol).or_default();
            processed_non_terminals.clear();
            symbols_to_process.clear();
            symbols_to_process.push(symbol);
            while let Some(sym) = symbols_to_process.pop() {
                for prod_id in syntax_grammar.variable_prod_ids(sym.index as usize) {
                    if let Some(step) = syntax_grammar.production(prod_id).steps.last() {
                        let symbol = step.symbol();
                        if symbol.is_terminal() || symbol.is_external() {
                            last_set.insert(symbol);
                        } else if processed_non_terminals.insert(symbol) {
                            symbols_to_process.push(symbol);
                        }
                    }
                }
            }
        }

        // Intern each FIRST set so closure propagation can union by id.
        for (symbol, set) in &result.first_sets {
            result
                .first_set_ids
                .insert(*symbol, result.lookaheads.intern_ref(set));
        }

        // To compute an item set's transitive closure, we find each item in the set
        // whose next symbol is a non-terminal, and we add new items to the set for
        // each of that symbol's productions. These productions might themselves begin
        // with non-terminals, so the process continues recursively. In this process,
        // the total set of entries that get added depends only on two things:
        //
        //   * the non-terminal symbol that occurs next in each item
        //
        //   * the set of terminals that can follow that non-terminal symbol in the item
        //
        // So we can avoid a lot of duplicated recursive work by precomputing, for each
        // non-terminal symbol `i`, a final list of *additions* that must be made to an
        // item set when symbol `i` occurs as the next symbol in one if its core items.
        // The structure of a precomputed *addition* is as follows:
        //
        //   * `item` - the new item that must be added as part of the expansion of the symbol `i`.
        //
        //   * `lookaheads` - the set of possible lookahead tokens that can always come after `item`
        //     in an expansion of symbol `i`.
        //
        //   * `reserved_lookaheads` - the set of reserved lookahead tokens that can always come
        //     after `item` in the expansion of symbol `i`.
        //
        //   * `propagation` - which lookaheads of `i` can occur after the item when
        //     the rest of the expansion is empty or can match only at end of input.
        //
        // Rather than computing these additions recursively, we use an explicit stack.
        let empty_lookaheads = TokenSet::new();
        let mut stack = Vec::new();
        let mut follow_set_info_by_non_terminal = FxHashMap::<usize, FollowSetInfo>::default();
        let mut additions = vec![Vec::new(); syntax_grammar.variables.len()];
        let mut addition_indices = HashTable::new();
        for (i, additions_for_non_terminal) in additions.iter_mut().enumerate() {
            // First, build up a map whose keys are all of the non-terminals that can
            // appear at the beginning of non-terminal `i`, and whose values store
            // information about the tokens that can follow those non-terminals.
            stack.clear();
            stack.push((
                i,
                &empty_lookaheads,
                ReservedWordSetId::default(),
                Propagation::All,
            ));
            follow_set_info_by_non_terminal.clear();
            while let Some((sym_ix, lookaheads, reserved_word_set_id, propagation)) = stack.pop() {
                let info = follow_set_info_by_non_terminal.entry(sym_ix).or_default();
                if !info.merge(lookaheads, reserved_word_set_id, propagation) {
                    continue;
                }

                for prod_id in syntax_grammar
                    .variable_prod_ids(sym_ix)
                    .flat_map(|id| inlines.initial_prod_ids(id))
                {
                    let production = syntax_grammar.production(prod_id);
                    if let Some(symbol) = production.first_symbol()
                        && symbol.is_non_terminal()
                    {
                        let index = symbol.index as usize;
                        let rest = &production.steps[1..];
                        if let Some(next_step) = rest.first() {
                            stack.push((
                                index,
                                &result.first_sets[&next_step.symbol()],
                                result.reserved_first_set_for_step(*next_step),
                                Propagation::None,
                            ));
                        }
                        if rest.is_empty() && !production.requires_eof_lookahead {
                            stack.push((index, lookaheads, reserved_word_set_id, propagation));
                        } else if nullable_suffix(&result.eof_nullable, rest) {
                            stack.push((
                                index,
                                &empty_lookaheads,
                                ReservedWordSetId::default(),
                                propagation.min(Propagation::End),
                            ));
                        }
                    }
                }
            }

            // Store all of those non-terminals' productions, along with their associated
            // lookahead info, as *additions* associated with non-terminal `i`.
            addition_indices.clear();
            for (&variable_index, follow_set_info) in &follow_set_info_by_non_terminal {
                let non_terminal = Symbol::non_terminal(variable_index);
                if syntax_grammar.variables_to_inline.contains(&non_terminal) {
                    continue;
                }
                let info = AdditionInfo {
                    lookaheads: result.lookaheads.intern_ref(&follow_set_info.lookaheads),
                    reserved_lookaheads: follow_set_info.reserved_lookaheads,
                    propagation: follow_set_info.propagation,
                    contains_word: syntax_grammar
                        .word_token
                        .is_some_and(|w| follow_set_info.lookaheads.contains(w)),
                };
                let eof_info = AdditionInfo {
                    lookaheads: LookaheadSetPool::EMPTY,
                    reserved_lookaheads: ReservedWordSetId::default(),
                    propagation: info.propagation.min(Propagation::End),
                    contains_word: false,
                };
                for prod_id in syntax_grammar
                    .variable_prod_ids(variable_index)
                    .flat_map(|id| inlines.initial_prod_ids(id))
                {
                    let item = ParseItem {
                        variable_index: variable_index as u32,
                        prod_id,
                        keys: key_map.keys_for(prod_id),
                        step_index: 0,
                        has_preceding_inherited_fields: false,
                        is_extra_root: false,
                    };

                    let item_info = if syntax_grammar.production(prod_id).requires_eof_lookahead {
                        eof_info
                    } else {
                        info
                    };
                    push_unique(
                        additions_for_non_terminal,
                        &mut addition_indices,
                        (item, item_info),
                    );
                }
            }
        }

        // Besides these additions, the only item a closure holds at its first step is the start
        // item, in the start state's kernel.
        let ranks = FirstStepRanks::new(
            additions
                .iter()
                .flatten()
                .map(|&(item, _)| item)
                .chain(std::iter::once(ParseItem::start(key_map))),
        );
        result.transitive_closure_additions = additions
            .into_iter()
            .map(|additions_for_non_terminal| {
                additions_for_non_terminal
                    .into_iter()
                    .map(|(item, info)| TransitiveClosureAddition {
                        item,
                        info,
                        rank: ranks.rank(&item),
                    })
                    .collect()
            })
            .collect();
        result.closure_scratch = ClosureEntries::new(ranks);

        result
    }

    #[must_use]
    pub fn transitive_closure(&mut self, item_set: &ParseItemSet<'a>) -> ParseItemSet<'a> {
        let inlines = self.inlines;
        let key_map = self.key_map;
        let kernel_entries = item_set.entries.iter().flat_map(|entry| {
            let ids = inlines.inlined_prod_ids(entry.item.prod_id, entry.item.step_index);
            ids.unwrap_or_default()
                .iter()
                .map(move |&id| ParseItemSetEntry {
                    item: entry.item.substitute_production(id, key_map.keys_for(id)),
                    lookaheads: entry.lookaheads,
                    following_reserved_word_set: entry.following_reserved_word_set,
                })
                .chain(ids.is_none().then(|| entry.clone()))
        });
        for mut entry in kernel_entries.clone() {
            self.restrict_eof_lookahead(&mut entry);
            self.accumulate_follow_context(&entry);
        }
        for mut entry in kernel_entries {
            self.restrict_eof_lookahead(&mut entry);
            self.add_item(&entry);
        }

        self.closure_scratch.take_item_set()
    }

    #[must_use]
    pub fn first_set(&self, symbol: Symbol) -> &TokenSet {
        &self.first_sets[&symbol]
    }

    #[must_use]
    pub fn reserved_first_set(&self, symbol: Symbol) -> Option<&TokenSet> {
        let id = *self.reserved_first_sets.get(&symbol)?;
        Some(&self.syntax_grammar.reserved_word_sets[id.0 as usize])
    }

    #[must_use]
    pub fn last_set(&self, symbol: Symbol) -> &TokenSet {
        &self.last_sets[&symbol]
    }

    #[cfg(feature = "load")]
    pub fn equivalent_productions(&self, reduction_keys: &FxHashSet<(u32, u32)>) -> FxHashSet<u32> {
        let mut result = FxHashSet::default();
        for variable in 0..self.syntax_grammar.variables.len() {
            let mut pending = self
                .syntax_grammar
                .variable_prod_ids(variable)
                .collect::<Vec<_>>();
            let mut seen = FxHashSet::default();
            while let Some(id) = pending.pop() {
                if !seen.insert(id) {
                    continue;
                }
                let keys = self.key_map.keys_for(id);
                if reduction_keys.contains(&(variable as u32, keys.last().unwrap().cmp)) {
                    result.insert(id);
                }
                pending.extend(
                    (0..self.syntax_grammar.production(id).steps.len())
                        .filter_map(|step| self.inlines.inlined_prod_ids(id, step as u32))
                        .flatten()
                        .copied(),
                );
            }
        }
        result
    }

    fn restrict_eof_lookahead(&mut self, entry: &mut ParseItemSetEntry) {
        if entry
            .item
            .production(self.syntax_grammar)
            .requires_eof_lookahead
        {
            let follow = self.lookaheads.get(entry.lookaheads);
            entry.lookaheads = if can_end_input(follow) {
                self.lookaheads.singleton(Symbol::end())
            } else {
                LookaheadSetPool::EMPTY
            };
            entry.following_reserved_word_set = ReservedWordSetId::default();
        }
    }

    fn accumulate_follow_context(&mut self, entry: &ParseItemSetEntry<'a>) {
        if let Some(index) = entry
            .item
            .symbol(self.syntax_grammar)
            .and_then(Symbol::non_terminal_index)
        {
            let rest = &entry.item.production(self.syntax_grammar).steps
                [entry.item.step_index as usize + 1..];
            let (following_tokens, following_reserved_tokens) =
                if let Some(next_step) = rest.first() {
                    let mut tokens = self.first_set_ids[&next_step.symbol()];
                    if nullable_suffix(&self.eof_nullable, rest)
                        && can_end_input(self.lookaheads.get(entry.lookaheads))
                    {
                        tokens = self.lookaheads.insert(tokens, Symbol::end());
                    }
                    (tokens, self.reserved_first_set_for_step(*next_step))
                } else {
                    (entry.lookaheads, entry.following_reserved_word_set)
                };
            let following_reserved_tokens = if self
                .syntax_grammar
                .word_token
                .is_some_and(|word| self.lookaheads.get(following_tokens).contains(word))
            {
                following_reserved_tokens
            } else {
                ReservedWordSetId::default()
            };
            let context = self.closure_follow_contexts[index]
                .get_or_insert_with(|| (LookaheadSetPool::EMPTY, ReservedWordSetId::default()));
            context.0 = self.lookaheads.union(context.0, following_tokens);
            context.1 = context.1.max(following_reserved_tokens);
        }
    }

    fn reserved_first_set_for_step(&self, step: ProductionStep) -> ReservedWordSetId {
        let symbol = step.symbol();
        if !self
            .syntax_grammar
            .word_token
            .is_some_and(|word| self.first_set(symbol).contains(word))
        {
            return ReservedWordSetId::default();
        }
        // A shift of the word inside a nonterminal uses the reservation of the word's own step,
        // so the enclosing step's reservation must not leak into the lookahead of a reduction.
        if symbol.is_non_terminal() {
            self.reserved_first_sets[&symbol]
        } else {
            ReservedWordSetId(u32::from(step.reserved))
        }
    }

    fn add_item(&mut self, entry: &ParseItemSetEntry<'a>) {
        if let Some(index) = entry
            .item
            .symbol(self.syntax_grammar)
            .and_then(Symbol::non_terminal_index)
            && let Some((following_tokens, following_reserved_tokens)) =
                self.closure_follow_contexts[index].take()
        {
            // Expand once after combining every kernel's follow context for this symbol.
            for addition in &self.transitive_closure_additions[index] {
                let e = self.closure_scratch.addition_entry(addition);
                e.lookaheads = self
                    .lookaheads
                    .union(e.lookaheads, addition.info.lookaheads);
                if addition.info.contains_word {
                    e.following_reserved_word_set = e
                        .following_reserved_word_set
                        .max(addition.info.reserved_lookaheads);
                }
                if addition.info.propagation == Propagation::All {
                    e.lookaheads = self.lookaheads.union(e.lookaheads, following_tokens);
                    e.following_reserved_word_set =
                        e.following_reserved_word_set.max(following_reserved_tokens);
                } else if addition.info.propagation == Propagation::End
                    && can_end_input(self.lookaheads.get(following_tokens))
                {
                    e.lookaheads = self.lookaheads.insert(e.lookaheads, Symbol::end());
                }
            }
        }

        let e = self.closure_scratch.kernel_entry(entry.item);
        e.lookaheads = self.lookaheads.union(e.lookaheads, entry.lookaheads);
        e.following_reserved_word_set = e
            .following_reserved_word_set
            .max(entry.following_reserved_word_set);
    }
}

fn can_end_input(lookaheads: &TokenSet) -> bool {
    // An extra returns to its enclosing rule at any lookahead, including physical EOF.
    lookaheads.contains(Symbol::end()) || lookaheads.contains(Symbol::end_of_nonterminal_extra())
}

fn eof_nullable_variables(grammar: &SyntaxGrammar) -> Vec<EofNullable> {
    let mut result = vec![EofNullable::Never; grammar.variables.len()];
    loop {
        let mut changed = false;
        for index in 0..result.len() {
            let nullable = grammar
                .variable_prod_ids(index)
                .map(|id| production_nullable(grammar, index, id, &result))
                .max()
                .unwrap_or_default();
            if result[index] < nullable {
                result[index] = nullable;
                changed = true;
            }
        }
        if !changed {
            return result;
        }
    }
}

fn production_nullable(
    grammar: &SyntaxGrammar,
    index: usize,
    id: u32,
    variables: &[EofNullable],
) -> EofNullable {
    let production = grammar.production(id);
    if !nullable_suffix(variables, production.steps) {
        return EofNullable::Never;
    }
    if grammar
        .variables_to_inline
        .contains(&Symbol::non_terminal(index))
        && (production.requires_eof_lookahead
            || production
                .steps
                .last()
                .is_some_and(|last| step_nullable(variables, *last) == EofNullable::LastStep))
    {
        EofNullable::LastStep
    } else {
        EofNullable::Anywhere
    }
}

fn nullable_suffix(variables: &[EofNullable], steps: &[ProductionStep]) -> bool {
    steps.split_last().is_none_or(|(last, rest)| {
        step_nullable(variables, *last) != EofNullable::Never
            && rest
                .iter()
                .all(|step| step_nullable(variables, *step) == EofNullable::Anywhere)
    })
}

fn step_nullable(variables: &[EofNullable], step: ProductionStep) -> EofNullable {
    step.symbol()
        .non_terminal_index()
        .map_or(EofNullable::Never, |index| variables[index])
}

#[expect(dead_code, reason = "Debugging aid")]
struct ParseItemSetBuilderDisplay<'a>(
    pub &'a ParseItemSetBuilder<'a>,
    pub &'a LexicalGrammar,
    pub &'a StrPool,
);

impl std::fmt::Debug for ParseItemSetBuilderDisplay<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f, "ParseItemSetBuilder {{")?;

        writeln!(f, "  first_sets: {{")?;
        for (symbol, first_set) in &self.0.first_sets {
            let symbol_index = symbol.index as usize;
            let name = match symbol.kind {
                SymbolType::NonTerminal => self
                    .2
                    .resolve(self.0.syntax_grammar.variables[symbol_index].name),
                SymbolType::External => self
                    .2
                    .resolve(self.0.syntax_grammar.external_tokens[symbol_index].name),
                SymbolType::Terminal => self.2.resolve(self.1.variables[symbol_index].name),
                SymbolType::End => "<EOF>",
                SymbolType::EndOfNonTerminalExtra => "<END_OF_NONTERMINAL_EXTRA>",
            };
            writeln!(
                f,
                "    first({name:?}): {}",
                TokenSetDisplay(first_set, self.0.syntax_grammar, self.1, self.2)
            )?;
        }
        writeln!(f, "  }}")?;

        writeln!(f, "  last_sets: {{")?;
        for (symbol, last_set) in &self.0.last_sets {
            let symbol_index = symbol.index as usize;
            let name = match symbol.kind {
                SymbolType::NonTerminal => self
                    .2
                    .resolve(self.0.syntax_grammar.variables[symbol_index].name),
                SymbolType::External => self
                    .2
                    .resolve(self.0.syntax_grammar.external_tokens[symbol_index].name),
                SymbolType::Terminal => self.2.resolve(self.1.variables[symbol_index].name),
                SymbolType::End => "<EOF>",
                SymbolType::EndOfNonTerminalExtra => "<END_OF_NONTERMINAL_EXTRA>",
            };
            writeln!(
                f,
                "    last({name:?}): {}",
                TokenSetDisplay(last_set, self.0.syntax_grammar, self.1, self.2)
            )?;
        }
        writeln!(f, "  }}")?;

        writeln!(f, "  additions: {{")?;
        for (i, variable) in self.0.syntax_grammar.variables.iter().enumerate() {
            writeln!(f, "    {}: {{", self.2.resolve(variable.name))?;
            for addition in &self.0.transitive_closure_additions[i] {
                writeln!(
                    f,
                    "      {}",
                    ParseItemDisplay(&addition.item, self.0.syntax_grammar, self.1, self.2)
                )?;
            }
            writeln!(f, "    }},")?;
        }
        write!(f, "  }},")?;

        write!(f, "}}")?;
        Ok(())
    }
}

use std::collections::BTreeMap;

use super::{
    nfa::CharacterSet,
    rules::Alias,
    rules::{Symbol, TokenSet},
    strpool::StrId,
};

pub type ProductionInfoId = u32;
pub type ParseStateId = u32;
pub type LexStateId = u32;

use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParseAction {
    Accept,
    Shift {
        state: ParseStateId,
        starts_extra: bool,
    },
    ShiftExtra,
    Recover,
    Reduce {
        symbol: Symbol,
        child_count: u16,
        dynamic_precedence: i32,
        production_id: u16,
        is_extra: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GotoAction {
    Goto(ParseStateId),
    ShiftExtra,
}

/// Action list for one parse table entry. Holds entries with <= 1 action inline.
#[derive(Clone, Debug, Default, Eq)]
pub enum ActionList {
    #[default]
    Empty,
    One(ParseAction),
    Many(Vec<ParseAction>),
}

impl ActionList {
    pub fn push(&mut self, action: ParseAction) {
        match self {
            Self::Empty => *self = Self::One(action),
            Self::One(first) => *self = Self::Many(vec![*first, action]),
            Self::Many(actions) => actions.push(action),
        }
    }

    pub fn pop(&mut self) -> Option<ParseAction> {
        match self {
            Self::Empty => None,
            Self::One(action) => {
                let action = *action;
                *self = Self::Empty;
                Some(action)
            }
            Self::Many(actions) => actions.pop(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::Empty;
    }

    pub fn keep_last(&mut self) {
        if let Self::Many(actions) = self
            && let Some(&last) = actions.last()
        {
            *self = Self::One(last);
        }
    }

    pub fn from_slice(actions: &[ParseAction]) -> Self {
        match actions {
            [] => Self::Empty,
            [action] => Self::One(*action),
            actions => Self::Many(actions.to_vec()),
        }
    }
}

impl std::ops::Deref for ActionList {
    type Target = [ParseAction];
    fn deref(&self) -> &[ParseAction] {
        match self {
            Self::Empty => &[],
            Self::One(action) => std::slice::from_ref(action),
            Self::Many(actions) => actions,
        }
    }
}

impl std::ops::DerefMut for ActionList {
    fn deref_mut(&mut self) -> &mut [ParseAction] {
        match self {
            Self::Empty => &mut [],
            Self::One(action) => std::slice::from_mut(action),
            Self::Many(actions) => actions,
        }
    }
}

impl PartialEq for ActionList {
    fn eq(&self, other: &Self) -> bool {
        self[..] == other[..]
    }
}

impl std::hash::Hash for ActionList {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self[..].hash(state);
    }
}

impl<'a> IntoIterator for &'a ActionList {
    type Item = &'a ParseAction;
    type IntoIter = std::slice::Iter<'a, ParseAction>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ActionListId(u32);

impl ActionListId {
    /// [`ActionListPool`] holds one entry per unique action list. In practice, there
    /// are only a few thousand of these, and terminal table cells have at most 16 bits.
    /// These ids never come close to 2^31, so the top bit is free to indicate `reusable`.
    const REUSABLE_BIT: u32 = 1 << 31;

    pub const fn new(index: u32, reusable: bool) -> Self {
        debug_assert!(index < Self::REUSABLE_BIT);
        Self(index | if reusable { Self::REUSABLE_BIT } else { 0 })
    }

    pub const fn index(self) -> usize {
        (self.0 & !Self::REUSABLE_BIT) as usize
    }

    pub const fn reusable(self) -> bool {
        self.0 & Self::REUSABLE_BIT != 0
    }

    pub const fn set_reusable(&mut self, reusable: bool) {
        self.0 = (self.0 & !Self::REUSABLE_BIT) | if reusable { Self::REUSABLE_BIT } else { 0 };
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ActionListRange {
    offset: u32,
    len: u32,
}

/// De-duped storage for the parse table's terminal action lists.
///
/// Every `(state, terminal)` entry has an action list, but across a grammar typically
/// 98-99% of these lists are duplicates. Each entry holds an [`ActionListId`] pointing
/// into  [`Self::ranges`], which points to a representative slice into [`Self::actions`].
///
/// The parse table builder interns each state's lists into this pool as it completes the
/// state (every inline becomes an id). `minimize` then rewrites shift targets at the pool
/// level. `canonicalize` rebuilds the pool before `render` with each list stored exactly
/// once. Pool index 0 is always the empty list.
#[derive(Clone, Debug, Default)]
pub struct ActionListPool {
    actions: Vec<ParseAction>,
    ranges: Vec<ActionListRange>,
    remap_scratch: Vec<bool>,
}

impl ActionListPool {
    pub fn push(&mut self, list: &[ParseAction]) -> u32 {
        let index = self.ranges.len() as u32;
        let offset = self.actions.len() as u32;
        self.actions.extend_from_slice(list);
        self.ranges.push(ActionListRange {
            offset,
            len: list.len() as u32,
        });
        index
    }

    pub fn get(&self, id: ActionListId) -> &[ParseAction] {
        let range = self.ranges[id.index()];
        &self.actions[range.offset as usize..(range.offset + range.len) as usize]
    }

    pub const fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn intern(&mut self, dedup: &mut FxHashMap<ActionList, u32>, list: ActionList) -> u32 {
        if let Some(&index) = dedup.get(&list) {
            index
        } else {
            let index = self.push(&list);
            dedup.insert(list, index);
            index
        }
    }

    pub fn canonicalize(&mut self, states: &mut [ParseState]) {
        let old_actions = std::mem::take(&mut self.actions);
        let old_ranges = std::mem::take(&mut self.ranges);
        let mut ids = FxHashMap::default();
        // render's "no action" default
        self.intern(&mut ids, ActionList::Empty);
        let mut old_to_new = vec![u32::MAX; old_ranges.len()];
        for state in states {
            for id in state.terminal_entries.values_mut() {
                let old_index = id.index();
                let mut new_index = old_to_new[old_index];
                // INVARIANT: [`ParseTableEntry::index`] can never return `u32::MAX`
                if new_index == u32::MAX {
                    let range = old_ranges[old_index];
                    let list = ActionList::from_slice(
                        &old_actions[range.offset as usize..(range.offset + range.len) as usize],
                    );
                    new_index = self.intern(&mut ids, list);
                    old_to_new[old_index] = new_index;
                }
                *id = ActionListId::new(new_index, id.reusable());
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ParseTableEntry {
    pub actions: ActionList,
    pub reusable: bool,
}

/// A parse state's entries, one per symbol, in the order they were added.
#[derive(Clone, Debug)]
pub struct ParseStateEntries<V>(Vec<(Symbol, V)>);

pub type TerminalEntries = ParseStateEntries<ActionListId>;

pub type NonterminalEntries = ParseStateEntries<GotoAction>;

impl<V> Default for ParseStateEntries<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> ParseStateEntries<V> {
    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Symbol, &V)> {
        self.0.iter().map(|(symbol, value)| (symbol, value))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&Symbol, &mut V)> {
        self.0.iter_mut().map(|(symbol, value)| (&*symbol, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &Symbol> {
        self.0.iter().map(|(symbol, _)| symbol)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.0.iter_mut().map(|(_, value)| value)
    }

    #[must_use]
    pub fn get_index(&self, index: usize) -> Option<(&Symbol, &V)> {
        self.0.get(index).map(|(symbol, value)| (symbol, value))
    }

    pub fn get_index_mut(&mut self, index: usize) -> Option<(&Symbol, &mut V)> {
        self.0
            .get_mut(index)
            .map(|(symbol, value)| (&*symbol, value))
    }

    #[must_use]
    pub fn contains_key(&self, symbol: impl std::borrow::Borrow<Symbol>) -> bool {
        let symbol = *symbol.borrow();
        self.0
            .iter()
            .any(|&(entry_symbol, _)| entry_symbol == symbol)
    }

    pub fn remove(&mut self, symbol: Symbol) -> Option<V> {
        let index = self.0.iter().position(|entry| entry.0 == symbol)?;
        Some(self.0.remove(index).1)
    }

    pub fn insert(&mut self, symbol: Symbol, value: V) {
        match self
            .0
            .iter_mut()
            .find(|(entry_symbol, _)| *entry_symbol == symbol)
        {
            Some((_, entry_value)) => *entry_value = value,
            None => self.0.push((symbol, value)),
        }
    }

    pub fn extend(&mut self, entries: impl IntoIterator<Item = (Symbol, V)>) {
        #[cfg(debug_assertions)]
        let mut symbols = self.keys().copied().collect::<rustc_hash::FxHashSet<_>>();
        self.0.extend(entries.into_iter().inspect(|(symbol, _)| {
            #[cfg(debug_assertions)]
            assert!(symbols.insert(*symbol));
            #[cfg(not(debug_assertions))]
            let _ = symbol;
        }));
    }

    pub fn reserve_exact(&mut self, additional: usize) {
        self.0.reserve_exact(additional);
    }

    pub fn shrink_to_fit(&mut self) {
        self.0.shrink_to_fit();
    }
}

impl<V> IntoIterator for ParseStateEntries<V> {
    type Item = (Symbol, V);
    type IntoIter = std::vec::IntoIter<(Symbol, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParseState {
    pub id: ParseStateId,
    pub terminal_entries: TerminalEntries,
    pub nonterminal_entries: NonterminalEntries,
    pub reserved_words: TokenSet,
    pub lex_state_id: LexStateId,
    pub lex_state_id_after_extra: LexStateId,
    pub external_lex_state_id: LexStateId,
    pub external_lex_state_id_after_extra: LexStateId,
    pub core_id: u32,
    pub has_eof_gated_reduce: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FieldLocation {
    pub index: u32,
    pub inherited: bool,
}

#[derive(Debug, Default, PartialEq, Eq, Hash)]
pub struct ProductionInfo {
    pub alias_sequence: Vec<Option<Alias>>,
    pub field_map: BTreeMap<StrId, Vec<FieldLocation>>,
}

#[derive(Debug, Default)]
pub struct ParseTable {
    pub states: Vec<ParseState>,
    pub action_lists: ActionListPool,
    pub symbols: Vec<Symbol>,
    pub production_infos: Vec<ProductionInfo>,
    pub max_aliased_production_length: usize,
    pub external_lex_states: Vec<TokenSet>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AdvanceAction {
    pub start_tags: Vec<(u32, Option<u32>)>,
    pub state: LexStateId,
    pub in_main_token: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct LexState {
    pub fallback_accept: Option<(Symbol, i32, Option<u32>)>,
    pub restore_fallback: bool,
    pub guarded_precedence: Option<i32>,
    pub start_tag: Option<u32>,
    pub accept_action: Option<Symbol>,
    pub eof_action: Option<AdvanceAction>,
    pub advance_actions: Vec<(CharacterSet, AdvanceAction)>,
}

#[derive(Debug, PartialEq, Eq, Default)]
pub struct LexTable {
    pub states: Vec<LexState>,
}

impl ParseTableEntry {
    #[must_use]
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            reusable: true,
            actions: ActionList::Empty,
        }
    }
}

impl ParseState {
    #[must_use]
    pub fn is_end_of_non_terminal_extra(&self) -> bool {
        self.terminal_entries
            .contains_key(Symbol::end_of_nonterminal_extra())
    }

    pub fn split_extra_return_if_needed(&mut self) -> bool {
        let [(first, left), (second, right)] = self.terminal_entries.0.as_slice() else {
            return false;
        };
        let end = Symbol::end();
        let extra = Symbol::end_of_nonterminal_extra();
        if !((*first == end && *second == extra) || (*first == extra && *second == end)) {
            return false;
        }
        if left.index() == right.index() {
            self.terminal_entries.remove(end);
            return false;
        }
        true
    }

    pub fn referenced_states<'a>(
        &'a self,
        pool: &'a ActionListPool,
        include_extra_shifts: bool,
    ) -> impl Iterator<Item = ParseStateId> + 'a {
        self.terminal_entries
            .iter()
            .flat_map(move |(_, id)| {
                pool.get(*id).iter().filter_map(move |action| match action {
                    ParseAction::Shift {
                        state,
                        starts_extra,
                    } if include_extra_shifts || !starts_extra => Some(*state),
                    _ => None,
                })
            })
            .chain(self.nonterminal_entries.iter().filter_map(|(_, action)| {
                if let GotoAction::Goto(state) = action {
                    Some(*state)
                } else {
                    None
                }
            }))
    }

    pub fn update_nonterminal_references<F>(&mut self, mut f: F)
    where
        F: FnMut(ParseStateId, &Self) -> ParseStateId,
    {
        let mut updates = Vec::new();
        for (index, (_, action)) in self.nonterminal_entries.iter().enumerate() {
            if let GotoAction::Goto(other_state) = action {
                let result = f(*other_state, self);
                if result != *other_state {
                    updates.push((index, result));
                }
            }
        }
        for (index, new_state) in updates {
            *self.nonterminal_entries.get_index_mut(index).unwrap().1 = GotoAction::Goto(new_state);
        }
    }
}

impl ParseTable {
    pub fn remap_terminal_references(&mut self, mut f: impl FnMut(ParseStateId) -> ParseStateId) {
        self.action_lists
            .remap_scratch
            .resize(self.action_lists.len(), false);
        self.action_lists.remap_scratch.fill(false);
        for state in &self.states {
            for id in state.terminal_entries.values() {
                self.action_lists.remap_scratch[id.index()] = true;
            }
        }
        for (index, range) in self.action_lists.ranges.iter().copied().enumerate() {
            if !self.action_lists.remap_scratch[index] {
                continue;
            }
            for action in &mut self.action_lists.actions
                [range.offset as usize..(range.offset + range.len) as usize]
            {
                if let ParseAction::Shift { state, .. } = action {
                    *state = f(*state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `remap_terminal_references` must remap only the pool slots some state references.
    // Dead slots (e.g. left by remove_unit_reductions' COW) can hold Shift targets
    // outside the remap's domain, so touching them would panic or corrupt. Here, slot 0
    // is live, slot 1 is dead, and the closure is defined only for state 0. A regressed
    // skip would call `f` on slot 1 and index out of bounds here.
    #[test]
    fn terminal_remap_skips_unreferenced_pool_entries() {
        let mut table = ParseTable::default();
        table
            .action_lists
            .push(&ActionList::One(ParseAction::Shift {
                state: 0,
                starts_extra: false,
            }));
        table
            .action_lists
            .push(&ActionList::One(ParseAction::Shift {
                state: 1,
                starts_extra: false,
            }));
        let mut state = ParseState::default();
        state
            .terminal_entries
            .insert(Symbol::end(), ActionListId::new(0, true));
        table.states.push(state);

        // Slot 1 is unreferenced, so `f` must never see state 1 (else this indexes out of bounds).
        let replacement = [7];
        table.remap_terminal_references(|state| replacement[state as usize]);

        assert!(matches!(
            table.action_lists.get(ActionListId::new(0, false))[0],
            ParseAction::Shift { state: 7, .. }
        ));
        assert!(matches!(
            table.action_lists.get(ActionListId::new(1, false))[0],
            ParseAction::Shift { state: 1, .. }
        ));
    }
}

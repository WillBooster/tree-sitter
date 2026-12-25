use std::{cmp::Reverse, collections::BTreeMap, mem};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    grammars::{InputGrammar, Production, ProductionStep, ProductionStore, VariableType},
    prepare_grammar::extract_tokens::ExtractedGrammarMeta,
    rules::Symbol,
    strpool::StrId,
};

/// A split adds a reduction to every parse of the rule, so it has to remove more than a few states.
const MIN_REMOVED_STEPS: usize = 10;

type Steps = Vec<ProductionStep>;

/// The productions of a rule with the same dynamic precedence.
struct ProductionGroup {
    dynamic_precedence: i32,
    requires_eof_lookahead: bool,
    productions: Vec<Steps>,
}

/// A set of nonempty suffixes of productions, as a tree that shares equal subtrees.
struct Tail {
    edges: Vec<TailEdge>,
    /// The number of steps in the tree without sharing.
    step_count: usize,
    has_pinned_step: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TailEdge {
    step: ProductionStep,
    /// Whether a production can end after the step.
    is_end: bool,
    tail: usize,
}

/// Move the ends that several productions of a rule share into hidden rules.
///
/// A rule such as `seq(optional(a), optional(b), c, d, e)` has a production for each combination of
/// its optional parts. Their parse states after `c` differ only in the number of children to reduce,
/// so every production gets its own copy of the states for `d` and `e`. With a hidden rule for
/// `d e`, those states exist once.
///
/// Returns the rule from which each hidden rule was split.
pub(super) fn share_tails(
    g: &mut InputGrammar,
    meta: &mut ExtractedGrammarMeta,
    store: &mut ProductionStore,
) -> FxHashMap<Symbol, Symbol> {
    let mut owners = FxHashMap::default();
    let mut variables = store
        .var_prods
        .iter()
        .map(|&(start, end)| group_productions(store, start as usize..end as usize))
        .collect::<Vec<_>>();
    let original_count = variables.len();
    let unsplit = unsplit_rules(g, meta);
    let role_fields = role_fields(g);
    let pinned_inlines = pinned_inlines(meta, &variables, &role_fields);
    let is_pinned = |step: &ProductionStep| is_pinned(step, &pinned_inlines, &role_fields);
    let mut index = 0;
    while index < variables.len() {
        let symbol = Symbol::non_terminal(index);
        for group_index in 0..variables[index].len() {
            if index < original_count && unsplit.contains(&symbol) {
                break;
            }
            let group = &variables[index][group_index];
            if group.requires_eof_lookahead || group.productions.len() == 1 {
                continue;
            }
            let mut heads = group.productions.clone();
            while let Some((new_heads, tails)) =
                split_best_tail(&heads, Symbol::non_terminal(variables.len()), &is_pinned)
            {
                heads = new_heads;
                let owner = owners.get(&symbol).copied().unwrap_or(symbol);
                owners.insert(Symbol::non_terminal(variables.len()), owner);
                // The hidden rule has the name of its owner, because error messages show it.
                g.variables.push(g.variables[index]);
                meta.kinds.push(VariableType::Hidden);
                variables.push(vec![ProductionGroup {
                    dynamic_precedence: 0,
                    requires_eof_lookahead: false,
                    productions: tails,
                }]);
            }
            variables[index][group_index].productions = heads;
        }
        index += 1;
    }
    if !owners.is_empty() {
        *store = store_productions(&variables);
    }
    owners
}

fn group_productions(
    store: &ProductionStore,
    production_ids: std::ops::Range<usize>,
) -> Vec<ProductionGroup> {
    let mut groups: Vec<ProductionGroup> = Vec::new();
    for production in &store.productions[production_ids] {
        let steps = store.steps[production.step_range()].to_vec();
        let group = groups.iter_mut().find(|group| {
            group.dynamic_precedence == production.dynamic_precedence
                && group.requires_eof_lookahead == production.requires_eof_lookahead
        });
        if let Some(group) = group {
            group.productions.push(steps);
        } else {
            groups.push(ProductionGroup {
                dynamic_precedence: production.dynamic_precedence,
                requires_eof_lookahead: production.requires_eof_lookahead,
                productions: vec![steps],
            });
        }
    }
    groups
}

/// The rules whose productions other passes or the runtime inspect.
fn unsplit_rules(g: &InputGrammar, meta: &ExtractedGrammarMeta) -> FxHashSet<Symbol> {
    let role_rules = g
        .name_roles
        .as_ref()
        .map(crate::name_roles::NameRoles::referenced_rules)
        .unwrap_or_default();
    meta.inline
        .iter()
        .chain(&meta.supertypes)
        .copied()
        .chain(
            g.variables
                .iter()
                .enumerate()
                .filter(|&(index, variable)| {
                    meta.kinds[index] == VariableType::Auxiliary
                        || role_rules.contains(g.pool.resolve(variable.name))
                })
                .map(|(index, _)| Symbol::non_terminal(index)),
        )
        .collect()
}

/// The fields through which name roles find names and scopes. The runtime follows them only from a node to its
/// direct children, so a tail with such a field would hide the name that a declaration binds.
fn role_fields(g: &mut InputGrammar) -> FxHashSet<StrId> {
    g.name_roles
        .iter()
        .flat_map(crate::name_roles::NameRoles::referenced_fields)
        .map(|field| g.pool.intern(field))
        .collect()
}

/// The inlined rules that give more than steps to the production that uses them: a field of `role_fields`,
/// a dynamic precedence or the need for the end of the input. Inlining runs later and gives these to the
/// production with the step, so that production must still be the original one.
fn pinned_inlines(
    meta: &ExtractedGrammarMeta,
    variables: &[Vec<ProductionGroup>],
    role_fields: &FxHashSet<StrId>,
) -> FxHashSet<Symbol> {
    let mut pinned = FxHashSet::default();
    // An inlined rule can use another one.
    loop {
        let previous_count = pinned.len();
        // A token in `inline` is an error that inlining reports.
        for &symbol in meta.inline.iter().filter(|s| s.is_non_terminal()) {
            let is_affected = variables[symbol.index as usize].iter().any(|group| {
                group.dynamic_precedence != 0
                    || group.requires_eof_lookahead
                    || group
                        .productions
                        .iter()
                        .flatten()
                        .any(|step| is_pinned(step, &pinned, role_fields))
            });
            if is_affected {
                pinned.insert(symbol);
            }
        }
        if pinned.len() == previous_count {
            return pinned;
        }
    }
}

fn is_pinned(
    step: &ProductionStep,
    pinned_inlines: &FxHashSet<Symbol>,
    role_fields: &FxHashSet<StrId>,
) -> bool {
    pinned_inlines.contains(&step.symbol())
        || step
            .field()
            .is_some_and(|field| role_fields.contains(&field))
}

/// Replace the tail that removes the most parse states by `tail_symbol`. Returns the changed
/// productions and those of the tail.
fn split_best_tail(
    productions: &[Steps],
    tail_symbol: Symbol,
    is_pinned: &impl Fn(&ProductionStep) -> bool,
) -> Option<(Vec<Steps>, Vec<Steps>)> {
    let mut tree = TailTree::default();
    let root = tree.insert(productions, is_pinned);
    let ambiguous_tails = tree.ambiguous_tails(root, productions);
    let mut path_counts = vec![0; tree.tails.len()];
    let mut pending = vec![root];
    while let Some(tail) = pending.pop() {
        path_counts[tail] += 1;
        pending.extend(tree.tails[tail].edges.iter().map(|edge| edge.tail));
    }
    let (best, _) = tree
        .tails
        .iter()
        .zip(&path_counts)
        .map(|(tail, &path_count)| {
            // One copy of the tail stays, and each path needs a state after the hidden rule.
            ((path_count - 1) * tail.step_count).saturating_sub(path_count)
        })
        .enumerate()
        .filter(|&(tail, removed)| {
            removed >= MIN_REMOVED_STEPS
                && !tree.tails[tail].has_pinned_step
                && !ambiguous_tails.contains(&tail)
        })
        .max_by_key(|&(tail, removed)| (removed, Reverse(tail)))?;

    let mut heads = Vec::new();
    let mut tails = Vec::new();
    for steps in productions {
        let split = tree.find(root, best, steps);
        let mut head = steps[..split].to_vec();
        if split < steps.len() {
            push_unique(&mut tails, steps[split..].to_vec());
            head.push(ProductionStep {
                sym_index: tail_symbol.index,
                flags: tail_symbol.kind as u8,
                ..ProductionStep::default()
            });
        }
        push_unique(&mut heads, head);
    }
    Some((heads, tails))
}

fn push_unique(productions: &mut Vec<Steps>, steps: Steps) {
    if !productions.contains(&steps) {
        productions.push(steps);
    }
}

/// A set of suffixes before equal sets are found.
struct SuffixNode<'a> {
    edges: Vec<SuffixEdge<'a>>,
}

struct SuffixEdge<'a> {
    step: ProductionStep,
    is_end: bool,
    rests: Vec<&'a [ProductionStep]>,
    child: usize,
}

impl<'a> SuffixNode<'a> {
    fn new(suffixes: Vec<&'a [ProductionStep]>) -> Self {
        let mut by_first_step = BTreeMap::<_, (bool, Vec<_>)>::new();
        for suffix in suffixes {
            if let Some((&first, rest)) = suffix.split_first() {
                let (is_end, rests) = by_first_step.entry(first).or_default();
                if rest.is_empty() {
                    *is_end = true;
                } else {
                    rests.push(rest);
                }
            }
        }
        let edges = by_first_step
            .into_iter()
            .map(|(step, (is_end, rests))| SuffixEdge {
                step,
                is_end,
                rests,
                child: 0,
            })
            .collect();
        Self { edges }
    }
}

#[derive(Default)]
struct TailTree {
    tails: Vec<Tail>,
    ids: FxHashMap<Vec<TailEdge>, usize>,
}

impl TailTree {
    fn insert(
        &mut self,
        productions: &[Steps],
        is_pinned: &impl Fn(&ProductionStep) -> bool,
    ) -> usize {
        let mut nodes = vec![SuffixNode::new(
            productions.iter().map(Vec::as_slice).collect(),
        )];
        let mut pending = vec![0];
        let mut order = Vec::new();
        while let Some(id) = pending.pop() {
            order.push(id);
            for index in 0..nodes[id].edges.len() {
                let child = SuffixNode::new(mem::take(&mut nodes[id].edges[index].rests));
                nodes[id].edges[index].child = nodes.len();
                pending.push(nodes.len());
                nodes.push(child);
            }
        }

        let mut tail_ids = vec![0; nodes.len()];
        for id in order.into_iter().rev() {
            let edges = nodes[id]
                .edges
                .iter()
                .map(|edge| TailEdge {
                    step: edge.step,
                    is_end: edge.is_end,
                    tail: tail_ids[edge.child],
                })
                .collect();
            tail_ids[id] = self.intern(edges, is_pinned);
        }
        tail_ids[0]
    }

    fn intern(
        &mut self,
        edges: Vec<TailEdge>,
        is_pinned: &impl Fn(&ProductionStep) -> bool,
    ) -> usize {
        if let Some(&id) = self.ids.get(&edges) {
            return id;
        }
        let id = self.tails.len();
        self.ids.insert(edges.clone(), id);
        self.tails.push(Tail {
            step_count: edges
                .iter()
                .map(|edge| 1 + self.tails[edge.tail].step_count)
                .sum(),
            has_pinned_step: edges
                .iter()
                .any(|edge| self.tails[edge.tail].has_pinned_step || is_pinned(&edge.step)),
            edges,
        });
        id
    }

    /// The tails that follow the same symbols with different fields or aliases.
    ///
    /// Without a split, the end of the rule is ambiguous together with every other rule that matches
    /// the same text, and `conflicts` names them all. After a hidden rule, only this rule would be left
    /// in the conflict.
    fn ambiguous_tails(&self, root: usize, productions: &[Steps]) -> FxHashSet<usize> {
        let mut prefixes = FxHashMap::<(usize, Vec<Symbol>), &[ProductionStep]>::default();
        let mut result = FxHashSet::default();
        let mut symbol_counts = FxHashMap::<Vec<Symbol>, usize>::default();
        let symbols =
            |steps: &[ProductionStep]| steps.iter().map(|step| step.symbol()).collect::<Vec<_>>();
        for steps in productions {
            *symbol_counts.entry(symbols(steps)).or_default() += 1;
        }
        for steps in productions {
            if symbol_counts[&symbols(steps)] == 1 {
                continue;
            }
            let mut tail = root;
            for (index, step) in steps.iter().enumerate() {
                let prefix = &steps[..index];
                if *prefixes.entry((tail, symbols(prefix))).or_insert(prefix) != prefix {
                    result.insert(tail);
                }
                tail = self.next(tail, step);
            }
        }
        result
    }

    fn next(&self, tail: usize, step: &ProductionStep) -> usize {
        let edges = &self.tails[tail].edges;
        edges.iter().find(|edge| edge.step == *step).unwrap().tail
    }

    /// The position in `steps` where `tail` starts, or the end if it does not occur.
    fn find(&self, root: usize, tail: usize, steps: &[ProductionStep]) -> usize {
        let mut current = root;
        for (index, step) in steps.iter().enumerate() {
            if current == tail {
                return index;
            }
            current = self.next(current, step);
        }
        steps.len()
    }
}

fn store_productions(variables: &[Vec<ProductionGroup>]) -> ProductionStore {
    let mut store = ProductionStore::default();
    for groups in variables {
        let start = store.productions.len() as u32;
        for group in groups {
            for steps in &group.productions {
                store.productions.push(Production {
                    steps_start: store.steps.len() as u32,
                    steps_len: steps.len() as u32,
                    dynamic_precedence: group.dynamic_precedence,
                    requires_eof_lookahead: group.requires_eof_lookahead,
                });
                store.steps.extend_from_slice(steps);
            }
        }
        store
            .var_prods
            .push((start, store.productions.len() as u32));
    }
    store
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_of_very_long_productions() {
        let steps = |first: usize| {
            std::iter::once(first)
                .chain(std::iter::repeat_n(2, 50_000))
                .map(|index| ProductionStep {
                    sym_index: index as u32,
                    ..ProductionStep::default()
                })
                .collect::<Vec<_>>()
        };
        let productions = [steps(0), steps(1)];

        let (heads, tails) =
            split_best_tail(&productions, Symbol::non_terminal(0), &|_| false).unwrap();

        assert_eq!(heads.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2]);
        assert_eq!(tails, [productions[0][1..].to_vec()]);
    }
}

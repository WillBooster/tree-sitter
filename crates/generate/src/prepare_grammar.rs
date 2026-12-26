mod expand_repeats;
mod expand_tokens;
mod extract_default_aliases;
mod extract_tokens;
mod flatten_grammar;
mod intern_symbols;
mod pattern;
mod process_inlines;
mod share_tails;

use std::{
    cmp::Ordering,
    collections::{BTreeSet, hash_map},
    hash::Hash,
    mem,
};

pub use expand_tokens::ExpandTokensError;
pub use extract_tokens::ExtractTokensError;
#[cfg(test)] // TODO: Is this defined in the proper place?
pub use extract_tokens::LexicalToken;
pub use flatten_grammar::FlattenGrammarError;
use indexmap::IndexMap;
pub use intern_symbols::InternSymbolsError;
pub use process_inlines::ProcessInlinesError;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    grammars::{InputGrammar, PrecedenceEntry, ProductionStore, VariableType},
    strpool::StrPool,
};

pub use self::expand_tokens::expand_tokens;
use self::{
    expand_repeats::{ExpandRepeatsError, expand_repeats},
    extract_default_aliases::{extract_default_aliases, remove_default_aliases},
    extract_tokens::extract_tokens,
    flatten_grammar::flatten_grammar,
    intern_symbols::intern_symbols,
    process_inlines::process_inlines,
    share_tails::share_tails,
};
use super::{
    Diagnostic,
    grammars::{InlinedProductionMap, LexicalGrammar, SyntaxGrammar},
    prepare_grammar::flatten_grammar::{FlattenState, assemble_syntax_grammar},
    rules::{AliasMap, Precedence, Rule, Symbol, SymbolType},
    strpool::StrId,
};

pub type PrepareGrammarResult<T> = Result<T, PrepareGrammarError>;

#[derive(Debug, Error, Serialize, Deserialize)]
#[error(transparent)]
pub enum PrepareGrammarError {
    ValidatePrecedences(#[from] ValidatePrecedenceError),
    ValidateIndirectRecursion(#[from] IndirectRecursionError),
    ValidateNonAdvancingRecursion(#[from] NonAdvancingRecursionError),
    ExpandRepeats(#[from] ExpandRepeatsError),
    InternSymbols(#[from] InternSymbolsError),
    ExtractTokens(#[from] ExtractTokensError),
    FlattenGrammar(#[from] FlattenGrammarError),
    ExpandTokens(#[from] ExpandTokensError),
    ProcessInlines(#[from] ProcessInlinesError),
    ValidateExtras(#[from] EmptyStringExtraError),
}

pub type ValidatePrecedenceResult<T> = Result<T, ValidatePrecedenceError>;

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
#[error(transparent)]
pub enum ValidatePrecedenceError {
    Undeclared(#[from] UndeclaredPrecedenceError),
    Ordering(#[from] ConflictingPrecedenceOrderingError),
}

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndirectRecursionError(pub Vec<String>);

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("Rule cycle `{}` can repeat without consuming input", .0.join(" -> "))]
pub struct NonAdvancingRecursionError(pub Vec<String>);

impl std::fmt::Display for IndirectRecursionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Grammar contains an indirectly recursive rule: ")?;
        for (i, symbol) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, " -> ")?;
            }
            write!(f, "{symbol}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("The extra rule `{0}` matches the empty string. Extras must consume input.")]
pub struct EmptyStringExtraError(pub String);

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("Undeclared precedence '{}' in rule '{}'", self.precedence, self.rule)]
pub struct UndeclaredPrecedenceError {
    pub precedence: String,
    pub rule: String,
}

#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("Conflicting orderings for precedences {} and {}", self.precedence_1, self.precedence_2)]
pub struct ConflictingPrecedenceOrderingError {
    pub precedence_1: String,
    pub precedence_2: String,
}

pub struct PreparedGrammar {
    pub syntax_grammar: SyntaxGrammar,
    pub lexical_grammar: LexicalGrammar,
    pub inlines: InlinedProductionMap,
    pub default_aliases: AliasMap,
    pub str_pool: StrPool,
}

/// Whether the productions of a rule share their ends in hidden rules, for fewer parse states.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TailSharing {
    Enabled,
    Disabled,
}

/// Transform an input grammar into separate components that are ready
/// for parse table construction.
pub fn prepare_grammar(
    mut g: InputGrammar,
    tail_sharing: TailSharing,
    diagnostics: &mut Vec<Diagnostic>,
) -> PrepareGrammarResult<PreparedGrammar> {
    validate_precedences(&g)?;
    validate_indirect_recursion(&g)?;

    let interned_meta = intern_symbols(&mut g, diagnostics)?;
    let mut ext_meta = extract_tokens(&mut g, &interned_meta)?;
    let lexical_grammar = expand_tokens(
        &mut g.pool,
        &ext_meta.lexical_variables,
        &ext_meta.separator_roots,
        g.case_insensitive_keywords,
    )?;
    let nullable_tokens = lexical_grammar
        .variables
        .iter()
        .map(|variable| lexical_grammar.nfa.can_match_empty(variable.start_state))
        .collect::<Vec<_>>();
    let repetition_owners = expand_repeats(&mut g, &mut ext_meta, nullable_tokens.clone())?;

    let mut state = FlattenState::default();
    let mut out = ProductionStore::default();
    flatten_grammar(&g, &ext_meta, &mut state, &mut out)?;
    let nullable_variables = nullable_variables(&out, &nullable_tokens);
    validate_non_advancing_recursion(
        &g,
        &out,
        &nullable_tokens,
        &nullable_variables,
        &repetition_owners,
    )?;
    validate_extras(
        &g,
        &ext_meta.extra_symbols,
        &ext_meta.external_only_extra_symbols,
        &lexical_grammar,
        &nullable_tokens,
        &nullable_variables,
    )?;

    // Sharing changes how often an alias occurs, which must not change the choice of the default.
    let default_aliases = extract_default_aliases(&g, &ext_meta, &out);
    let tail_owners = match tail_sharing {
        TailSharing::Enabled => share_tails(&mut g, &mut ext_meta, &mut out),
        TailSharing::Disabled => FxHashMap::default(),
    };
    remove_default_aliases(&default_aliases, &mut out);
    let inlines = process_inlines(&g, &ext_meta, &mut out)?;

    let (mut syntax_grammar, str_pool) = assemble_syntax_grammar(g, ext_meta, out);
    for (tail, owner) in tail_owners {
        let owner = syntax_grammar.conflict_owner(owner);
        syntax_grammar.conflict_owners.insert(tail, owner);
        syntax_grammar.shared_tails.insert(tail);
    }
    Ok(PreparedGrammar {
        syntax_grammar,
        lexical_grammar,
        inlines,
        default_aliases,
        str_pool,
    })
}

/// Check for indirect recursion cycles in the grammar that can cause infinite loops while
/// parsing. An indirect recursion cycle occurs when a non-terminal can derive itself through
/// a chain of single-symbol productions (e.g., A -> B, B -> A).
fn validate_indirect_recursion(grammar: &InputGrammar) -> Result<(), IndirectRecursionError> {
    let mut epsilon_transitions = IndexMap::new();
    let mut stack = Vec::new();
    for variable in &grammar.variables {
        let mut productions = BTreeSet::new();
        stack.clear();
        stack.push(variable.root);
        while let Some(id) = stack.pop() {
            match grammar.pool.node(id) {
                Rule::NamedSymbol(sid) if sid != variable.name => {
                    productions.insert(sid);
                }
                Rule::Choice(range) => stack.extend_from_slice(grammar.pool.child_slice(range)),
                Rule::Metadata { rule, .. } => stack.push(rule),
                _ => {}
            }
        }
        epsilon_transitions.insert(variable.name, productions);
    }

    if let Some(cycle) = find_cycle(&epsilon_transitions) {
        return Err(IndirectRecursionError(
            cycle
                .into_iter()
                .map(|name| grammar.pool.resolve(name).to_string())
                .collect(),
        ));
    }
    Ok(())
}

fn validate_non_advancing_recursion(
    grammar: &InputGrammar,
    productions: &ProductionStore,
    nullable_tokens: &[bool],
    nullable_variables: &[bool],
    repetition_owners: &[StrId],
) -> Result<(), NonAdvancingRecursionError> {
    let mut transitions = IndexMap::new();
    for (i, &(start, end)) in productions.var_prods.iter().enumerate() {
        let mut targets = BTreeSet::new();
        for production in &productions.productions[start as usize..end as usize] {
            let steps = &productions.steps[production.step_range()];
            let consuming = steps
                .iter()
                .filter(|step| {
                    !is_nullable_symbol(step.symbol(), nullable_tokens, nullable_variables)
                })
                .count();
            if consuming > 1 {
                continue;
            }
            for step in steps {
                let symbol = step.symbol();
                if symbol.kind == SymbolType::NonTerminal
                    && consuming == usize::from(!nullable_variables[symbol.index as usize])
                {
                    targets.insert(symbol.index as usize);
                }
            }
        }
        transitions.insert(i, targets);
    }
    if let Some(cycle) = find_cycle(&transitions) {
        let names = cycle
            .into_iter()
            .map(|index| {
                let owner = repetition_owners[index];
                let name = grammar.pool.resolve(owner);
                if owner == grammar.variables[index].name {
                    name.to_string()
                } else {
                    format!("{name} (repetition)")
                }
            })
            .collect();
        return Err(NonAdvancingRecursionError(names));
    }
    Ok(())
}

fn validate_extras(
    grammar: &InputGrammar,
    extras: &[Symbol],
    external_only_extras: &[Symbol],
    lexical_grammar: &LexicalGrammar,
    nullable_tokens: &[bool],
    nullable_variables: &[bool],
) -> Result<(), EmptyStringExtraError> {
    for &symbol in extras {
        if !external_only_extras.contains(&symbol)
            && is_nullable_symbol(symbol, nullable_tokens, nullable_variables)
        {
            let name = match symbol.kind {
                SymbolType::Terminal => {
                    let variable = &lexical_grammar.variables[symbol.index as usize];
                    (variable.kind != VariableType::Auxiliary).then_some(variable.name)
                }
                SymbolType::NonTerminal => Some(grammar.variables[symbol.index as usize].name),
                _ => unreachable!(),
            };
            let name = name.map_or("<ANONYMOUS>", |name| grammar.pool.resolve(name));
            return Err(EmptyStringExtraError(name.to_string()));
        }
    }
    Ok(())
}

fn nullable_variables(productions: &ProductionStore, nullable_tokens: &[bool]) -> Vec<bool> {
    let mut nullable_variables = vec![false; productions.var_prods.len()];
    loop {
        let mut changed = false;
        for (i, &(start, end)) in productions.var_prods.iter().enumerate() {
            if !nullable_variables[i]
                && productions.productions[start as usize..end as usize]
                    .iter()
                    .any(|production| {
                        productions.steps[production.step_range()]
                            .iter()
                            .all(|step| {
                                is_nullable_symbol(
                                    step.symbol(),
                                    nullable_tokens,
                                    &nullable_variables,
                                )
                            })
                    })
            {
                nullable_variables[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    nullable_variables
}

const fn is_nullable_symbol(symbol: Symbol, tokens: &[bool], variables: &[bool]) -> bool {
    match symbol.kind {
        SymbolType::Terminal => tokens[symbol.index as usize],
        SymbolType::NonTerminal => variables[symbol.index as usize],
        _ => false,
    }
}

fn find_cycle<T: Copy + Ord + Hash>(transitions: &IndexMap<T, BTreeSet<T>>) -> Option<Vec<T>> {
    let mut visited = FxHashSet::default();
    let mut active = FxHashMap::default();
    for &start in transitions.keys() {
        if !visited.insert(start) {
            continue;
        }
        let mut stack = vec![(start, transitions.get(&start).map(BTreeSet::iter))];
        active.insert(start, 0);
        while let Some((current, children)) = stack.last_mut() {
            if let Some(&next) = children.as_mut().and_then(Iterator::next) {
                if let Some(&cycle_start) = active.get(&next) {
                    let mut cycle = stack[cycle_start..]
                        .iter()
                        .map(|(symbol, _)| *symbol)
                        .collect::<Vec<_>>();
                    cycle.push(next);
                    return Some(cycle);
                }
                if visited.insert(next) {
                    active.insert(next, stack.len());
                    stack.push((next, transitions.get(&next).map(BTreeSet::iter)));
                }
            } else {
                active.remove(current);
                stack.pop();
            }
        }
    }
    None
}

/// Check that all of the named precedences used in the grammar are declared
/// within the `precedences` lists, and also that there are no conflicting
/// precedence orderings declared in those lists.
fn validate_precedences(grammar: &InputGrammar) -> ValidatePrecedenceResult<()> {
    let display = |e: &PrecedenceEntry| match *e {
        PrecedenceEntry::Name(sid) => format!("'{}'", grammar.pool.resolve(sid)),
        PrecedenceEntry::Symbol(sid) => format!("$.{}", grammar.pool.resolve(sid)),
    };
    let cmp = |a: PrecedenceEntry, b: PrecedenceEntry| match (a, b) {
        (PrecedenceEntry::Name(a), PrecedenceEntry::Name(b))
        | (PrecedenceEntry::Symbol(a), PrecedenceEntry::Symbol(b)) => {
            grammar.pool.resolve(a).cmp(grammar.pool.resolve(b))
        }
        (PrecedenceEntry::Name(_), PrecedenceEntry::Symbol(_)) => Ordering::Less,
        (PrecedenceEntry::Symbol(_), PrecedenceEntry::Name(_)) => Ordering::Greater,
    };

    // For any two precedence names `a` and `b`, if `a` comes before `b`
    // in some list, then it cannot come *after* `b` in any list.
    let mut pairs = FxHashMap::default();
    for list in &grammar.precedence_orderings {
        for (i, mut entry1) in list.iter().copied().enumerate() {
            for mut entry2 in list.iter().copied().skip(i + 1) {
                if entry1 == entry2 {
                    continue;
                }
                let mut ordering = Ordering::Greater;
                if cmp(entry1, entry2).is_gt() {
                    ordering = Ordering::Less;
                    mem::swap(&mut entry1, &mut entry2);
                }
                match pairs.entry((entry1, entry2)) {
                    hash_map::Entry::Vacant(e) => {
                        e.insert(ordering);
                    }
                    hash_map::Entry::Occupied(e) => {
                        if e.get() != &ordering {
                            Err(ConflictingPrecedenceOrderingError {
                                precedence_1: display(&entry1),
                                precedence_2: display(&entry2),
                            })?;
                        }
                    }
                }
            }
        }
    }

    let precedence_names = grammar
        .precedence_orderings
        .iter()
        .flatten()
        .filter_map(|p| match *p {
            PrecedenceEntry::Name(sid) => Some(sid),
            PrecedenceEntry::Symbol(_) => None,
        })
        .collect::<FxHashSet<_>>();

    let mut stack = Vec::new();
    for variable in &grammar.variables {
        stack.clear();
        stack.push(variable.root);
        while let Some(id) = stack.pop() {
            match grammar.pool.node(id) {
                Rule::Repeat(inner) => stack.push(inner),
                Rule::Seq(range) | Rule::Choice(range) => {
                    stack.extend_from_slice(grammar.pool.child_slice(range));
                }
                Rule::Metadata { params, rule } => {
                    if let Precedence::Name(sid) = grammar.pool.params(params).precedence
                        && !precedence_names.contains(&sid)
                    {
                        Err(UndeclaredPrecedenceError {
                            precedence: grammar.pool.resolve(sid).to_string(),
                            rule: grammar.pool.resolve(variable.name).to_string(),
                        })?;
                    }
                    stack.push(rule);
                }
                _ => {}
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        grammars::Variable,
        rules::{RuleId, RulePool},
    };

    #[test]
    fn test_validate_precedences_with_undeclared_precedences() {
        let mut pool = RulePool::default();

        // v1: seq(prec_left('b', "w"), prec('c', "x"))
        let v1 = {
            let w = leaf(&mut pool, "w");
            let left = prec_left(&mut pool, "b", w);
            let x = leaf(&mut pool, "x");
            let right = prec(&mut pool, "c", x);
            pool.seq(&[left, right])
        };
        // v2: repeat(choice(prec_left('omg', "y"), prec('c', "z")))
        let v2 = {
            let y = leaf(&mut pool, "y");
            let left = prec_left(&mut pool, "omg", y);
            let z = leaf(&mut pool, "z");
            let right = prec(&mut pool, "c", z);
            let choice = pool.choice(&[left, right]);
            pool.repeat(choice)
        };
        let v1_name = pool.intern("v1");
        let v2_name = pool.intern("v2");
        let precedence_orderings = vec![
            vec![name_entry(&mut pool, "a"), name_entry(&mut pool, "b")],
            vec![
                name_entry(&mut pool, "b"),
                name_entry(&mut pool, "c"),
                name_entry(&mut pool, "d"),
            ],
        ];

        let grammar = InputGrammar {
            variables: vec![
                Variable {
                    name: v1_name,
                    root: v1,
                },
                Variable {
                    name: v2_name,
                    root: v2,
                },
            ],
            precedence_orderings,
            pool,
            ..Default::default()
        };

        assert_eq!(
            validate_precedences(&grammar).unwrap_err(),
            ValidatePrecedenceError::Undeclared(UndeclaredPrecedenceError {
                precedence: "omg".to_string(),
                rule: "v2".to_string()
            })
        );
    }

    #[test]
    fn test_validate_precedences_with_conflicting_order() {
        let mut pool = RulePool::default();
        let precedence_orderings = vec![
            vec![name_entry(&mut pool, "a"), name_entry(&mut pool, "b")],
            vec![
                name_entry(&mut pool, "b"),
                name_entry(&mut pool, "c"),
                name_entry(&mut pool, "a"),
            ],
        ];
        let grammar = InputGrammar {
            pool,
            precedence_orderings,
            ..Default::default()
        };

        assert_eq!(
            validate_precedences(&grammar).unwrap_err(),
            ValidatePrecedenceError::Ordering(ConflictingPrecedenceOrderingError {
                precedence_1: "'a'".to_string(),
                precedence_2: "'b'".to_string()
            })
        );
    }

    #[test]
    fn test_validate_indirect_recursion() {
        // a -> b -> a
        let case1 = build_grammar(|p| {
            let b_ref = named(p, "b");
            let x = leaf(p, "x");
            let a = p.choice(&[b_ref, x]);
            let a_ref = named(p, "a");
            let b = p.prec(Precedence::Integer(1), a_ref);
            vec![
                Variable {
                    name: p.intern("a"),
                    root: a,
                },
                Variable {
                    name: p.intern("b"),
                    root: b,
                },
            ]
        });
        // A direct self-reference is allowed.
        let case2 = build_grammar(|p| {
            let a = named(p, "a");
            vec![Variable {
                name: p.intern("a"),
                root: a,
            }]
        });
        // b -> c -> d -> b, entered from a non-cycle start rule.
        let case3 = build_grammar(|p| {
            let x = leaf(p, "x");
            let c_ref = named(p, "c");
            let d_ref = named(p, "d");
            let b_ref = named(p, "b");
            vec![
                Variable {
                    name: p.intern("a"),
                    root: x,
                },
                Variable {
                    name: p.intern("b"),
                    root: c_ref,
                },
                Variable {
                    name: p.intern("c"),
                    root: d_ref,
                },
                Variable {
                    name: p.intern("d"),
                    root: b_ref,
                },
            ]
        });

        let err1 = IndirectRecursionError(vec!["a".to_string(), "b".to_string(), "a".to_string()]);
        let err3 = IndirectRecursionError(vec![
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
            "b".to_string(),
        ]);

        for (g, expected) in &[(case1, Err(err1)), (case2, Ok(())), (case3, Err(err3))] {
            assert_eq!(*expected, validate_indirect_recursion(g));
        }
    }

    fn named(pool: &mut RulePool, name: &str) -> RuleId {
        let id = pool.intern(name);
        pool.named_symbol(id)
    }
    fn leaf(pool: &mut RulePool, s: &str) -> RuleId {
        let id = pool.intern(s);
        pool.string(id)
    }
    fn prec(pool: &mut RulePool, name: &str, content: RuleId) -> RuleId {
        let p = Precedence::Name(pool.intern(name));
        pool.prec(p, content)
    }
    fn prec_left(pool: &mut RulePool, name: &str, content: RuleId) -> RuleId {
        let p = Precedence::Name(pool.intern(name));
        pool.prec_left(p, content)
    }
    fn name_entry(pool: &mut RulePool, name: &str) -> PrecedenceEntry {
        PrecedenceEntry::Name(pool.intern(name))
    }

    fn build_grammar(build: impl FnOnce(&mut RulePool) -> Vec<Variable>) -> InputGrammar {
        let mut pool = RulePool::default();
        let variables = build(&mut pool);
        InputGrammar {
            pool,
            variables,
            ..Default::default()
        }
    }
}

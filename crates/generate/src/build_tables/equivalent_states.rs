use rustc_hash::FxHashMap;

use crate::tables::{ActionListId, GotoAction, ParseAction, ParseTable};

pub(super) fn merge_equivalent_states(table: &mut ParseTable) -> Vec<u32> {
    let mut classes = vec![0; table.states.len()];
    loop {
        let action_classes = classify_actions(&table.action_lists, &classes);
        let mut signatures = FxHashMap::default();
        let next_classes: Vec<_> = table
            .states
            .iter()
            .enumerate()
            .map(|(index, state)| {
                let mut terminals: Vec<_> = state
                    .terminal_entries
                    .iter()
                    .map(|(&symbol, id)| (symbol, action_classes[id.index()], id.reusable()))
                    .collect();
                terminals.sort_unstable();
                let mut gotos: Vec<_> = state
                    .nonterminal_entries
                    .iter()
                    .map(|(&symbol, action)| {
                        (
                            symbol,
                            match *action {
                                GotoAction::Goto(target) => Some(classes[target as usize]),
                                GotoAction::ShiftExtra => None,
                            },
                        )
                    })
                    .collect();
                gotos.sort_unstable();
                let signature = (
                    index.min(2),
                    state.has_eof_gated_reduce,
                    state.lex_state_id,
                    state.lex_state_id_after_extra,
                    state.external_lex_state_id,
                    state.external_lex_state_id_after_extra,
                    &state.reserved_words,
                    terminals,
                    gotos,
                );
                let next = signatures.len() as u32;
                *signatures.entry(signature).or_insert(next)
            })
            .collect();
        if next_classes == classes {
            break;
        }
        classes = next_classes;
    }
    keep_representatives(table, &classes);
    classes
}

fn keep_representatives(table: &mut ParseTable, classes: &[u32]) {
    let mut next = 0;
    let mut kept = 0;
    table.states.retain_mut(|state| {
        let class = classes[next];
        next += 1;
        if class != kept {
            return false;
        }
        kept += 1;
        state.update_nonterminal_references(|target, _| classes[target as usize]);
        true
    });
    table.remap_terminal_references(|target| classes[target as usize]);
    table.action_lists.canonicalize(&mut table.states);
}

fn classify_actions(pool: &crate::tables::ActionListPool, classes: &[u32]) -> Vec<usize> {
    let mut lists = FxHashMap::default();
    (0..pool.len())
        .map(|id| {
            let actions: Vec<_> = pool
                .get(ActionListId::new(id as u32, false))
                .iter()
                .map(|action| match *action {
                    ParseAction::Shift {
                        state,
                        starts_extra,
                    } => ParseAction::Shift {
                        state: classes[state as usize],
                        starts_extra,
                    },
                    other => other,
                })
                .collect();
            let next = lists.len();
            *lists.entry(actions).or_insert(next)
        })
        .collect()
}

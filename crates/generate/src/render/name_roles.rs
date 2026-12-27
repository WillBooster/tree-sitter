use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use super::{ActionListId, Generator, ParseAction, RenderError, RenderResult};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Namespace {
    Local,
    File,
}

#[derive(Default)]
pub(super) struct NameRoleShifts {
    snapshot: BTreeSet<(u32, Namespace)>,
    guarded: BTreeSet<(u32, Namespace)>,
}

impl NameRoleShifts {
    pub(super) fn packed_shift(&self, state: u32) -> String {
        use Namespace::{File, Local};
        let mut shift = format!("SHIFT({state})");
        let snapshot = self.snapshot.contains(&(state, Local));
        let guarded = self.guarded.contains(&(state, Local));
        let file_snapshot = self.snapshot.contains(&(state, File));
        let file_guarded = self.guarded.contains(&(state, File));
        if snapshot || file_snapshot {
            shift.push_str(" | TS_PARSE_ACTION_ROLE_SNAPSHOT");
        }
        if guarded || file_guarded {
            shift.push_str(" | TS_PARSE_ACTION_GUARDED_SHIFT");
        }
        if !snapshot && !guarded && (file_snapshot || file_guarded) {
            shift.push_str(" | TS_PARSE_ACTION_FILE_ROLE_ONLY");
        }
        shift
    }
}

impl Generator {
    pub(super) fn compile_name_roles(&mut self) -> RenderResult<()> {
        if let Some(profile) = &self.name_roles {
            let symbols = self.symbol_and_alias_entries(
                |symbol| {
                    self.default_aliases
                        .get(&symbol)
                        .map_or_else(|| self.metadata_for_symbol(symbol).0, |alias| alias.value)
                },
                |alias| alias.value,
            );
            let names = symbols
                .iter()
                .map(|(_, name)| self.str_pool.resolve(*name))
                .collect::<Vec<_>>();
            let grammar_names = self
                .parse_table
                .symbols
                .iter()
                .map(|&symbol| self.str_pool.resolve(self.metadata_for_symbol(symbol).0))
                .collect::<Vec<_>>();
            let fields = self
                .field_names
                .iter()
                .map(|field| self.str_pool.resolve(*field))
                .collect::<Vec<_>>();
            self.name_role_words = profile
                .compile(&names, &grammar_names, &fields, self.token_count, &|rule| {
                    self.rule_opening_tokens(rule)
                })
                .map_err(RenderError::NameRoles)?;
            for extra in &self.syntax_grammar.extra_symbols {
                if let Some(&id) = self.symbol_order.get(extra)
                    && (self.name_role_words[names.len() + id] != 0
                        || self.name_role_words[id] & 0x7fff != 0)
                {
                    return Err(RenderError::NameRoles(format!(
                        "extra '{}' cannot carry a name-role event. Put the event on ordinary grammar syntax",
                        names[id]
                    )));
                }
            }
        }
        Ok(())
    }

    fn rule_opening_tokens(&self, rule: usize) -> Option<BTreeSet<usize>> {
        let variable = self.parse_table.symbols[rule].index as usize;
        self.syntax_grammar
            .variable_prod_ids(variable)
            .map(|id| {
                let symbol = self.syntax_grammar.production(id).first_symbol()?;
                self.symbol_order
                    .get(&symbol)
                    .copied()
                    .filter(|&id| id < self.token_count)
            })
            .collect()
    }

    pub(super) fn add_name_role_table(
        &mut self,
        entries: &[(u32, ActionListId)],
    ) -> RenderResult<NameRoleShifts> {
        if self.name_role_words.is_empty() {
            return Ok(NameRoleShifts::default());
        }
        let mut words = self.name_role_words.clone();
        let mut suffix_lengths = rustc_hash::FxHashMap::default();
        for &(offset, id) in entries {
            let mut lengths = self.name_role_conflict_lengths(id);
            if !lengths.is_empty() {
                lengths.retain(|&(count, _)| count > 1);
                if !lengths.is_empty() {
                    suffix_lengths.insert(id.index(), lengths);
                }
                words.push(u16::try_from(offset).map_err(|_| {
                    RenderError::NameRoles("name-role conflict offset exceeds 65535".into())
                })?);
            }
        }
        if !suffix_lengths.is_empty() {
            self.mark_identifier_snapshots(&mut words[..self.token_count]);
        }
        let sites = u16::try_from(words.len() - self.name_role_words.len())
            .map_err(|_| RenderError::NameRoles("name-role conflict count exceeds 65535".into()))?;
        words.push(sites);
        add_line!(self, "static const uint16_t ts_name_roles[] = {{");
        for row in words.chunks(16) {
            let values = row
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            add_line!(self, "  {values},");
        }
        add_line!(self, "}};");
        Ok(NameRoleShifts {
            snapshot: self.leading_role_states(&suffix_lengths),
            guarded: self.guarded_shift_states(),
        })
    }

    fn guarded_shift_states(&self) -> BTreeSet<(u32, Namespace)> {
        let Some(profile) = &self.name_roles else {
            return BTreeSet::new();
        };
        if profile.guarded_uses.is_empty() {
            return BTreeSet::new();
        }
        self.parse_table
            .states
            .iter()
            .enumerate()
            .filter_map(|(index, state)| {
                let mut ordinary = state
                    .terminal_entries
                    .iter()
                    .flat_map(|(_, entry)| self.parse_table.action_lists.get(*entry))
                    .filter(|action| {
                        !matches!(
                            action,
                            ParseAction::ShiftExtra
                                | ParseAction::Shift {
                                    starts_extra: true,
                                    ..
                                }
                        )
                    });
                let first = ordinary.next()?;
                let ParseAction::Reduce {
                    symbol,
                    child_count: 1,
                    is_extra: false,
                    ..
                } = first
                else {
                    return None;
                };
                let rule = self.str_pool.resolve(self.metadata_for_symbol(*symbol).0);
                (profile.guarded_uses.contains(rule) && ordinary.all(|action| action == first))
                    .then(|| (index as u32, self.role_namespace(rule)))
            })
            .collect()
    }

    fn leading_role_states(
        &self,
        lengths: &rustc_hash::FxHashMap<usize, BTreeSet<(u16, Namespace)>>,
    ) -> BTreeSet<(u32, Namespace)> {
        if lengths.is_empty() {
            return BTreeSet::new();
        }
        let table = &self.parse_table;
        let mut predecessors = vec![BTreeSet::new(); table.states.len()];
        let mut pending = BTreeMap::<u16, BTreeSet<(u32, Namespace)>>::new();
        for (i, state) in table.states.iter().enumerate() {
            for next in state.referenced_states(&table.action_lists, false) {
                predecessors[next as usize].insert(i as u32);
            }
            for &(count, namespace) in state
                .terminal_entries
                .iter()
                .filter_map(|(_, entry)| lengths.get(&entry.index()))
                .flatten()
            {
                pending
                    .entry(count - 1)
                    .or_default()
                    .insert((i as u32, namespace));
            }
        }
        while let Some((remaining, states)) = pending.pop_last() {
            if remaining == 0 {
                return states;
            }
            let previous = pending.entry(remaining - 1).or_default();
            for (state, namespace) in states {
                previous.extend(
                    predecessors[state as usize]
                        .iter()
                        .map(|&id| (id, namespace)),
                );
            }
        }
        BTreeSet::new()
    }

    fn name_role_conflict_lengths(&self, id: ActionListId) -> BTreeSet<(u16, Namespace)> {
        let profile = self.name_roles.as_ref().unwrap();
        let mut roles_by_length = BTreeMap::new();
        let mut lengths = BTreeSet::new();
        for action in self.parse_table.action_lists.get(id) {
            let ParseAction::Reduce {
                symbol,
                child_count,
                is_extra: false,
                ..
            } = action
            else {
                continue;
            };
            let role = self.name_role_words[self.symbol_order[symbol]] & 0x7fff;
            if *child_count == 0 || role == 0 {
                continue;
            }
            let rule = self.str_pool.resolve(self.metadata_for_symbol(*symbol).0);
            let namespace = self.role_namespace(rule);
            if *child_count > 1 && profile.required_uses.contains(rule) {
                lengths.insert((*child_count, namespace));
            }
            if let Some((other, previous)) = roles_by_length.insert(*child_count, (role, namespace))
                && other != role
            {
                lengths.insert((*child_count, previous));
                lengths.insert((*child_count, namespace));
            }
        }
        lengths
    }

    fn role_namespace(&self, rule: &str) -> Namespace {
        if self.name_roles.as_ref().unwrap().is_file_use(rule) {
            Namespace::File
        } else {
            Namespace::Local
        }
    }

    fn mark_identifier_snapshots(&self, words: &mut [u16]) {
        const SNAPSHOT_IDENTIFIER: u16 = 1;
        for word in words.iter_mut() {
            if *word & 0x8000 != 0 {
                *word |= SNAPSHOT_IDENTIFIER;
            }
        }
        let profile = self.name_roles.as_ref().unwrap();
        for step in &self.syntax_grammar.steps {
            if let Some(alias) = step.alias()
                && profile
                    .identifiers
                    .iter()
                    .any(|name| name == self.str_pool.resolve(alias.value))
                && let Some(&id) = self.symbol_order.get(&step.symbol())
                && id < self.token_count
            {
                words[id] |= SNAPSHOT_IDENTIFIER;
            }
        }
    }
}

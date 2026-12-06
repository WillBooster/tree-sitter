use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use super::{ActionListId, Generator, ParseAction, RenderError, RenderResult};

#[derive(Default)]
pub(super) struct NameRoleShifts {
    pub(super) snapshot: BTreeSet<u32>,
    pub(super) guarded: BTreeSet<u32>,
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
                lengths.remove(&1);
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

    fn guarded_shift_states(&self) -> BTreeSet<u32> {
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
                    .then_some(index as u32)
            })
            .collect()
    }

    fn leading_role_states(
        &self,
        lengths: &rustc_hash::FxHashMap<usize, BTreeSet<u16>>,
    ) -> BTreeSet<u32> {
        if lengths.is_empty() {
            return BTreeSet::new();
        }
        let table = &self.parse_table;
        let mut predecessors = vec![BTreeSet::new(); table.states.len()];
        let mut pending = BTreeMap::<u16, BTreeSet<u32>>::new();
        for (i, state) in table.states.iter().enumerate() {
            for next in state.referenced_states(&table.action_lists, false) {
                predecessors[next as usize].insert(i as u32);
            }
            for &count in state
                .terminal_entries
                .iter()
                .filter_map(|(_, entry)| lengths.get(&entry.index()))
                .flatten()
            {
                pending.entry(count - 1).or_default().insert(i as u32);
            }
        }
        while let Some((remaining, states)) = pending.pop_last() {
            if remaining == 0 {
                return states;
            }
            let previous = pending.entry(remaining - 1).or_default();
            for state in states {
                previous.extend(&predecessors[state as usize]);
            }
        }
        BTreeSet::new()
    }

    fn name_role_conflict_lengths(&self, id: ActionListId) -> BTreeSet<u16> {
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
            if *child_count > 1 && role != 0 {
                let profile = self.name_roles.as_ref().unwrap();
                if !profile.required_uses.is_empty()
                    && profile
                        .required_uses
                        .contains(self.str_pool.resolve(self.metadata_for_symbol(*symbol).0))
                {
                    lengths.insert(*child_count);
                }
            }
            if *child_count > 0
                && role != 0
                && roles_by_length
                    .insert(*child_count, role)
                    .is_some_and(|other| other != role)
            {
                lengths.insert(*child_count);
            }
        }
        lengths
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

    pub(super) fn add_name_role_fields(&mut self) {
        if self.name_roles.is_some() {
            let flags = if self.track_extra_callers {
                "TS_LANGUAGE_FLAG_WIDE_ACTIONS | TS_LANGUAGE_FLAG_EXTRA_RETURNS"
            } else if self.wide_actions {
                "TS_LANGUAGE_FLAG_WIDE_ACTIONS"
            } else {
                "0"
            };
            let block = if self.uses_block_table {
                " | TS_LANGUAGE_FLAG_BLOCK_TABLE"
            } else {
                ""
            };
            add_line!(
                self,
                ".flags = TS_LANGUAGE_FLAG_ROLE_SITE_OFFSETS | {flags}{block},"
            );
            add_line!(self, ".name_roles = ts_name_roles,");
            add_line!(
                self,
                ".name_role_word_count = sizeof(ts_name_roles) / sizeof(ts_name_roles[0]),"
            );
        }
    }
}

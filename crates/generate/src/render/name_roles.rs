use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use super::{ActionListId, Generator, ParseAction, RenderError, RenderResult};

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
    ) -> RenderResult<()> {
        let mut words = self.name_role_words.clone();
        let mut needs_snapshots = false;
        for &(offset, id) in entries {
            let mut roles_by_length = BTreeMap::new();
            let mut has_conflict = false;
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
                if *child_count > 0
                    && role != 0
                    && roles_by_length
                        .insert(*child_count, role)
                        .is_some_and(|other| other != role)
                {
                    has_conflict = true;
                    needs_snapshots |= *child_count > 1;
                }
            }
            if has_conflict {
                words.push(u16::try_from(offset).map_err(|_| {
                    RenderError::NameRoles("name-role conflict offset exceeds 65535".into())
                })?);
            }
        }
        if needs_snapshots {
            for word in &mut words[..self.token_count] {
                if *word & 0x8000 != 0 {
                    *word |= 1;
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
                    words[id] |= 1;
                }
            }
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
        Ok(())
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

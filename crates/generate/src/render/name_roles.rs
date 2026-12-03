use std::{collections::BTreeSet, fmt::Write as _};

use super::{ActionListId, FxHashMap, Generator, ParseAction, RenderError, RenderResult};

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
                    && id < self.token_count
                    && self.name_role_words[names.len() + id] != 0
                {
                    return Err(RenderError::NameRoles(format!(
                        "terminal extra '{}' cannot carry a scope event. Use an ordinary grammar token or a marker inside a nonterminal extra",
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

    // code-gauge-allow functionNcss -- action-list offsets and their deduplicated role lists are emitted as one table
    pub(super) fn add_name_role_table(
        &mut self,
        entries: &[(u32, ActionListId)],
    ) -> RenderResult<()> {
        let count = |n| {
            u16::try_from(n)
                .map_err(|_| RenderError::NameRoles("name-role action index exceeds 65535".into()))
        };
        let header = 2 * (self.parse_table.symbols.len() + self.unique_aliases.len());
        let mut lists = Vec::new();
        let mut offsets = FxHashMap::default();
        let mut sites = Vec::new();
        for &(offset, id) in entries {
            let mut roles: Vec<_> = self
                .parse_table
                .action_lists
                .get(id)
                .iter()
                .filter_map(|action| match action {
                    ParseAction::Reduce {
                        symbol,
                        child_count: 1,
                        is_extra: false,
                        ..
                    } => Some(self.name_role_words[self.symbol_order[symbol]] & 0x7fff),
                    _ => None,
                })
                .filter(|&role| role != 0)
                .collect();
            roles.sort_unstable();
            roles.dedup();
            if roles.len() < 2 {
                continue;
            }
            let list = if let Some(&start) = offsets.get(&roles) {
                start
            } else {
                let start = count(lists.len())?;
                lists.push(count(roles.len())?);
                lists.extend_from_slice(&roles);
                offsets.insert(roles, start);
                start
            };
            sites.extend([count(offset as usize)?, list]);
        }
        let length = count(self.name_role_words.len() - header)?;
        let site_count = count(sites.len() / 2)?;
        count(lists.len())?;
        let words = self
            .name_role_words
            .iter()
            .chain(&lists)
            .chain(&sites)
            .copied()
            .chain([length, site_count])
            .collect::<Vec<_>>();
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
            add_line!(self, ".flags = {flags}{block},");
            add_line!(self, ".name_roles = ts_name_roles,");
            add_line!(
                self,
                ".name_role_word_count = sizeof(ts_name_roles) / sizeof(ts_name_roles[0]),"
            );
        }
    }
}

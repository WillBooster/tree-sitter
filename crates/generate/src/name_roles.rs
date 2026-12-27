use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NameRoles {
    pub(crate) identifiers: Vec<String>,
    uses: BTreeMap<String, SymbolNames>,
    #[serde(default)]
    file_roles: BTreeSet<String>,
    #[serde(default)]
    file_role_groups: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub(crate) required_uses: BTreeSet<String>,
    #[serde(default)]
    pub(crate) guarded_uses: BTreeSet<String>,
    bindings: Vec<Binding>,
    #[serde(default)]
    scopes: Vec<Scope>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    rule: String,
    role: Option<String>,
    field: String,
    next_scope: Option<String>,
    #[serde(default)]
    only_when_bound: bool,
    #[serde(default)]
    file_scope: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    open: SymbolNames,
    close: Option<SymbolNames>,
    owner: Option<String>,
    #[serde(default)]
    reset: Vec<String>,
    #[serde(default)]
    otherwise: Vec<String>,
    #[serde(default)]
    transparent_in: Vec<String>,
    #[serde(rename = "nextScope")]
    destination: Option<String>,
    #[serde(default)]
    next_scope_in: Vec<String>,
    next_scope_at: Option<ScopeOwner>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopeOwner {
    rule: SymbolNames,
    scope_field: String,
    inner_field: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum SymbolNames {
    One(String),
    Many(Vec<String>),
}

impl SymbolNames {
    fn names(&self) -> &[String] {
        match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::Many(names) => names,
        }
    }
}

struct ProfileCompiler<'a> {
    symbols: HashMap<&'a str, Vec<usize>>,
    rules: HashMap<&'a str, Vec<usize>>,
    fields: &'a [&'a str],
    token_count: usize,
    tags: Vec<u16>,
    events: Vec<Vec<u16>>,
    assigned: HashSet<usize>,
    roles: HashMap<&'a str, u16>,
    scopes: HashMap<&'a str, Option<u16>>,
    rule_opening_tokens: &'a dyn Fn(usize) -> Option<BTreeSet<usize>>,
}

fn word(value: usize) -> Result<u16, String> {
    u16::try_from(value).map_err(|_| "name-role index exceeds 65535".into())
}

impl NameRoles {
    pub(crate) fn is_file_use(&self, rule: &str) -> bool {
        self.file_roles
            .iter()
            .any(|role| self.uses[role].names().iter().any(|name| name == rule))
    }

    pub(crate) fn referenced_rules(&self) -> HashSet<&str> {
        let mut names = HashSet::new();
        for use_rules in self.uses.values() {
            names.extend(use_rules.names().iter().map(String::as_str));
        }
        names.extend(self.bindings.iter().map(|binding| binding.rule.as_str()));
        for scope in &self.scopes {
            if let Some(close) = &scope.close {
                names.extend(close.names().iter().map(String::as_str));
            }
            names.extend(scope.owner.as_deref());
            names.extend(
                scope
                    .transparent_in
                    .iter()
                    .chain(&scope.next_scope_in)
                    .map(String::as_str),
            );
            if let Some(owner) = &scope.next_scope_at {
                names.extend(owner.rule.names().iter().map(String::as_str));
            }
        }
        names
    }

    pub(crate) fn referenced_fields(&self) -> impl Iterator<Item = &str> {
        let bindings = self.bindings.iter().map(|binding| &binding.field);
        let owners = self
            .scopes
            .iter()
            .filter_map(|scope| scope.next_scope_at.as_ref())
            .flat_map(|owner| [&owner.scope_field, &owner.inner_field]);
        bindings
            .chain(owners)
            .map(|field| field.trim_end_matches('*'))
    }

    pub(crate) fn shift_contexts(&self) -> impl Iterator<Item = (&[String], bool)> {
        self.scopes
            .iter()
            .flat_map(|scope| {
                let owner = scope.owner.as_slice();
                [
                    (owner, true),
                    (scope.transparent_in.as_slice(), true),
                    (
                        scope.next_scope_in.as_slice(),
                        scope.next_scope_at.is_none(),
                    ),
                ]
            })
            .filter(|(names, _)| !names.is_empty())
    }

    pub(crate) fn validate_use_rules(
        &self,
        grammar: &crate::prepare_grammar::PreparedGrammar,
    ) -> Result<(), String> {
        let syntax = &grammar.syntax_grammar;
        for (index, var) in syntax.variables.iter().enumerate() {
            let name = grammar.str_pool.resolve(var.name);
            let guarded = self.guarded_uses.contains(name);
            if !guarded && !self.required_uses.contains(name) {
                continue;
            }
            let valid = syntax
                .variable_prod_ids(index)
                .flat_map(|id| grammar.inlines.final_prod_ids(id))
                .all(|id| {
                    let steps = &syntax.production(id).steps;
                    (!guarded || steps.len() == 1)
                        && steps
                            .first()
                            .is_some_and(|step| self.is_identifier_token(grammar, step))
                });
            if !valid {
                if guarded {
                    return Err(format!(
                        "guarded use '{name}' must reduce a single direct identifier token in every production"
                    ));
                }
                return Err(format!(
                    "required use '{name}' must begin with a direct identifier token in every production"
                ));
            }
        }
        Ok(())
    }

    fn is_identifier_token(
        &self,
        grammar: &crate::prepare_grammar::PreparedGrammar,
        step: &crate::grammars::ProductionStep,
    ) -> bool {
        use crate::rules::SymbolType;
        let symbol = step.symbol();
        let raw = match symbol.kind {
            SymbolType::Terminal => grammar.lexical_grammar.variables[symbol.index as usize].name,
            SymbolType::External => {
                grammar.syntax_grammar.external_tokens[symbol.index as usize].name
            }
            _ => return false,
        };
        let published = step
            .alias()
            .or_else(|| grammar.default_aliases.get(&symbol).copied())
            .map_or(raw, |alias| alias.value);
        self.identifiers
            .iter()
            .any(|id| id == grammar.str_pool.resolve(published))
    }

    pub fn compile<'a>(
        &'a self,
        names: &[&'a str],
        grammar_names: &[&'a str],
        fields: &'a [&'a str],
        token_count: usize,
        rule_opening_tokens: &'a dyn Fn(usize) -> Option<BTreeSet<usize>>,
    ) -> Result<Vec<u16>, String> {
        let mut symbols = HashMap::<_, Vec<_>>::new();
        for (id, &name) in names.iter().enumerate().skip(1) {
            symbols.entry(name).or_default().push(id);
        }
        let mut rules = HashMap::<_, Vec<_>>::new();
        for (id, &name) in grammar_names.iter().enumerate().skip(token_count) {
            rules.entry(name).or_default().push(id);
        }
        let mut compiler = ProfileCompiler {
            symbols,
            rules,
            fields,
            token_count,
            tags: vec![0; names.len()],
            events: vec![Vec::new(); names.len()],
            assigned: HashSet::new(),
            roles: HashMap::new(),
            scopes: HashMap::new(),
            rule_opening_tokens,
        };
        for name in &self.identifiers {
            let ids = compiler
                .symbols
                .get(name.as_str())
                .ok_or_else(|| format!("unknown public name-role identifier '{name}'"))?;
            for &id in ids {
                compiler.tags[id] = 0x8000;
            }
        }
        for (i, (role, symbols)) in self.uses.iter().enumerate() {
            compiler.add_use(role, symbols.names(), word(i + 1)?)?;
        }
        for (i, scope) in self.scopes.iter().enumerate() {
            for name in scope.open.names() {
                compiler
                    .scopes
                    .entry(name)
                    .and_modify(|scope| *scope = None)
                    .or_insert(Some(word(i + 1)?));
            }
        }
        for (i, scope) in self.scopes.iter().enumerate() {
            compiler.add_scope(scope, word(i + 1)?)?;
        }
        compiler.assigned.clear();
        for (i, scope) in self.scopes.iter().enumerate() {
            compiler.emit_scope_handoff(scope, word(i + 1)?)?;
        }
        compiler.assigned.clear();
        self.compile_bindings(&mut compiler)?;
        self.compile_use_flags(&mut compiler)?;
        compiler.finish()
    }

    fn compile_bindings(&self, compiler: &mut ProfileCompiler) -> Result<(), String> {
        let groups = self.file_role_group_members()?;
        for binding in &self.bindings {
            let file_role = binding
                .role
                .as_ref()
                .is_some_and(|role| self.file_roles.contains(role));
            if binding.file_scope && binding.role.is_some() && !file_role {
                return Err("fileScope binding requires a file role".into());
            }
            let group = binding
                .role
                .as_ref()
                .and_then(|role| groups.get(role.as_str()))
                .map_or(0, |name| compiler.roles[*name]);
            compiler.add_binding(binding, file_role || binding.file_scope, group)?;
        }
        Ok(())
    }

    fn file_role_group_members(&self) -> Result<BTreeMap<&str, &str>, String> {
        let mut groups = BTreeMap::new();
        for (group, members) in &self.file_role_groups {
            if members.is_empty() {
                return Err(format!("file role group '{group}' has no members"));
            }
            for role in std::iter::once(group).chain(members) {
                if !self.file_roles.contains(role) || !self.uses.contains_key(role) {
                    return Err(format!("unknown file role '{role}' in group '{group}'"));
                }
                if groups.insert(role.as_str(), group.as_str()).is_some() {
                    return Err(format!("repeated file role group membership for '{role}'"));
                }
            }
        }
        Ok(groups)
    }

    fn compile_use_flags(&self, compiler: &mut ProfileCompiler) -> Result<(), String> {
        for role in &self.file_roles {
            if !self.uses.contains_key(role) {
                return Err(format!("unknown file role '{role}'"));
            }
        }
        let mut remaining = self.required_uses.clone();
        let mut guards = self.guarded_uses.clone();
        for (role, rules) in &self.uses {
            let mut seen = HashSet::new();
            for rule in rules.names().iter().filter(|rule| seen.insert(*rule)) {
                let flags = u16::from(self.file_roles.contains(role))
                    | (u16::from(remaining.remove(rule)) << 1)
                    | (u16::from(guards.remove(rule)) << 2);
                if flags != 0 {
                    for id in compiler.rule_ids(rule)?.to_vec() {
                        compiler.events[id].splice(..0, [12, flags]);
                    }
                }
            }
        }
        if let Some(rule) = guards.first() {
            return Err(format!("guarded use '{rule}' has no name role"));
        }
        if let Some(rule) = remaining.first() {
            return Err(format!("required use '{rule}' has no name role"));
        }
        Ok(())
    }
}

impl<'a> ProfileCompiler<'a> {
    fn add_use(&mut self, role: &'a str, names: &[String], id: u16) -> Result<(), String> {
        if id >= 0x8000 {
            return Err("too many name roles".into());
        }
        if names.is_empty() {
            return Err(format!("role '{role}' must name a use rule"));
        }
        self.roles.insert(role, id);
        for name in names {
            for index in self.rule_ids(name)?.to_vec() {
                let existing = self.tags[index] & 0x7fff;
                if existing != 0 && existing != id {
                    return Err(format!("multiple roles for '{name}'"));
                }
                self.tags[index] |= id;
            }
        }
        Ok(())
    }

    fn rule_ids(&self, name: &str) -> Result<&[usize], String> {
        self.rules
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| format!("unknown name-role grammar rule '{name}'"))
    }

    fn add_scope(&mut self, scope: &'a Scope, id: u16) -> Result<(), String> {
        if scope.open.names().is_empty() {
            return Err("a scope must declare an opening token".into());
        }
        if scope.destination.is_none() && !scope.next_scope_in.is_empty() {
            return Err("nextScopeIn requires a destination scope".into());
        }
        let destination = self.destination(scope.destination.as_deref())?;
        let owner = scope.owner.as_slice();
        let owners = self.context_openers(owner, scope.open.names())?;
        let transparent = self.context_openers(&scope.transparent_in, scope.open.names())?;
        let transfer = self.context_openers(&scope.next_scope_in, scope.open.names())?;
        self.emit_scope_end(scope, id)?;
        for name in scope.open.names() {
            let tokens = self.token_ids(name)?;
            if !owner.is_empty() && !tokens.iter().any(|id| owners.contains_key(id)) {
                return Err(format!(
                    "no production of the scope owner starts with '{name}'"
                ));
            }
            for token in tokens {
                let contexts = [&owners, &transparent, &transfer]
                    .map(|group| group.get(&token).map_or(&[][..], Vec::as_slice));
                if let Some(op) = Self::scope_open_op(scope, id, destination, contexts)? {
                    self.assign(token, name, &op)?;
                }
            }
        }
        for (code, names) in [(4, &scope.reset), (5, &scope.otherwise)] {
            for name in names {
                self.emit_token(name, &[code, id])?;
            }
        }
        Ok(())
    }

    fn scope_open_op(
        scope: &Scope,
        id: u16,
        destination: u16,
        contexts: [&[u16]; 3],
    ) -> Result<Option<Vec<u16>>, String> {
        if scope.owner.is_some() && contexts[0].is_empty() {
            return Ok(None);
        }
        let conditional = !scope.reset.is_empty() || !scope.otherwise.is_empty();
        let flags = u16::from(conditional) | (u16::from(scope.next_scope_at.is_some()) << 1);
        let transfers = scope.next_scope_in.is_empty() || !contexts[2].is_empty();
        let mut op = vec![8, id, flags, if transfers { destination } else { 0 }];
        for context in contexts {
            Self::append_symbols(&mut op, context)?;
        }
        Ok(Some(op))
    }

    fn context_openers(
        &self,
        context: &[String],
        opens: &[String],
    ) -> Result<BTreeMap<usize, Vec<u16>>, String> {
        let mut groups = BTreeMap::<usize, Vec<u16>>::new();
        for name in context {
            for &rule in self.rule_ids(name)? {
                let tokens = (self.rule_opening_tokens)(rule).ok_or_else(|| {
                    format!(
                        "scope context '{name}' must start every production directly with a token"
                    )
                })?;
                for token in tokens {
                    if !opens.iter().any(|opener| {
                        self.symbols
                            .get(opener.as_str())
                            .is_some_and(|ids| ids.contains(&token))
                    }) {
                        return Err(format!(
                            "scope context '{name}' must start every production directly with a configured opening token"
                        ));
                    }
                    groups.entry(token).or_default().push(word(rule)?);
                }
            }
        }
        Ok(groups)
    }

    fn emit_scope_end(&mut self, scope: &Scope, id: u16) -> Result<(), String> {
        let endings = match (&scope.close, &scope.owner) {
            (Some(close), None) if !close.names().is_empty() => close.names(),
            (None, Some(owner)) => return self.emit_rules(std::slice::from_ref(owner), &[3, id]),
            _ => return Err("a name-role scope must specify exactly one of close or owner".into()),
        };
        for close in endings {
            if !self.rules.contains_key(close.as_str()) {
                self.emit_token(close, &[3, id])?;
            } else if self.token_ids(close).is_ok() {
                return Err(format!(
                    "scope close '{close}' names both a token and a rule. Give the closing token or rule a distinct name"
                ));
            } else {
                self.emit_rules(std::slice::from_ref(close), &[3, id])?;
            }
        }
        Ok(())
    }

    fn emit_scope_handoff(&mut self, scope: &Scope, id: u16) -> Result<(), String> {
        if let Some(owner) = &scope.next_scope_at {
            let destination = self.destination(scope.destination.as_deref())?;
            if destination == 0 || scope.next_scope_in.is_empty() {
                return Err(
                    "nextScopeAt requires nextScope and its source rules in nextScopeIn".into(),
                );
            }
            self.emit_rules(&scope.next_scope_in, &[9, id, destination])?;
            let scope_field = self.direct_field(&owner.scope_field)?;
            let inner_field = self.direct_field(&owner.inner_field)?;
            self.emit_rules(
                owner.rule.names(),
                &[10, id, destination, scope_field, inner_field],
            )?;
        }
        Ok(())
    }

    fn emit_rules(&mut self, names: &[String], op: &[u16]) -> Result<(), String> {
        if names.is_empty() {
            return Err("a name-role instruction must name a grammar rule".into());
        }
        for name in names {
            for id in self.rule_ids(name)?.to_vec() {
                self.assign(id, name, op)?;
            }
        }
        Ok(())
    }

    fn append_symbols(op: &mut Vec<u16>, ids: &[u16]) -> Result<(), String> {
        op.push(word(ids.len())?);
        op.extend_from_slice(ids);
        Ok(())
    }

    fn add_binding(
        &mut self,
        binding: &Binding,
        file_scope: bool,
        group: u16,
    ) -> Result<(), String> {
        if file_scope && binding.next_scope.is_some() {
            return Err("a file role cannot target a local scope".into());
        }
        let role = binding
            .role
            .as_deref()
            .map(|key| {
                self.roles
                    .get(key)
                    .copied()
                    .ok_or_else(|| format!("unknown role '{key}'"))
            })
            .transpose()?
            .unwrap_or(0);
        if binding.role.is_none() && binding.next_scope.is_some() {
            return Err(
                "a role-free binding invalidates its name immediately and cannot specify nextScope"
                    .into(),
            );
        }
        let next = self.destination(binding.next_scope.as_deref())?;
        let role = role | if binding.only_when_bound { 0x8000 } else { 0 };
        let op = [
            if file_scope { 11 } else { 7 },
            role,
            if file_scope { group } else { next },
            self.field_selector(&binding.field)?,
        ];
        self.emit_rules(std::slice::from_ref(&binding.rule), &op)
    }

    fn destination(&self, name: Option<&str>) -> Result<u16, String> {
        let Some(name) = name else { return Ok(0) };
        match self.scopes.get(name) {
            Some(Some(id)) => Ok(*id),
            Some(None) => Err(format!("nextScope '{name}' matches multiple scopes")),
            None => Err(format!("unknown scope '{name}'")),
        }
    }

    fn field_selector(&self, step: &str) -> Result<u16, String> {
        let field = step.strip_suffix('*').unwrap_or(step);
        let id = self.direct_field(field)?;
        Ok(if step.ends_with('*') { id | 0x8000 } else { id })
    }

    fn direct_field(&self, field: &str) -> Result<u16, String> {
        let index = self
            .fields
            .iter()
            .position(|&name| name == field)
            .ok_or_else(|| format!("unknown binding field '{field}'"))?;
        let id = word(index + 1)?;
        if id >= 0x8000 {
            return Err(format!("field ID out of range for '{field}'"));
        }
        Ok(id)
    }

    fn token_ids(&self, name: &str) -> Result<Vec<usize>, String> {
        let ids = self
            .symbols
            .get(name)
            .ok_or_else(|| format!("unknown name-role token '{name}'"))?;
        let tokens = ids
            .iter()
            .copied()
            .filter(|&id| id < self.token_count)
            .collect::<Vec<_>>();
        if tokens.is_empty() {
            return Err(format!("'{name}' has no matching parser token"));
        }
        Ok(tokens)
    }

    fn emit_token(&mut self, name: &str, op: &[u16]) -> Result<(), String> {
        for id in self.token_ids(name)? {
            self.assign(id, name, op)?;
        }
        Ok(())
    }

    fn assign(&mut self, id: usize, name: &str, op: &[u16]) -> Result<(), String> {
        if !self.assigned.insert(id) {
            let event = match op[0] {
                7 | 11 => "name bindings",
                9 | 10 => "parameter handoffs",
                _ => "structural scope events",
            };
            return Err(format!("name-role symbol '{name}' has multiple {event}"));
        }
        self.events[id].extend_from_slice(op);
        Ok(())
    }

    fn finish(self) -> Result<Vec<u16>, String> {
        let mut words = self.tags;
        let count = words.len();
        words.resize(count * 2, 0);
        let mut offsets = HashMap::new();
        for (i, mut ops) in self.events.into_iter().enumerate() {
            if ops.is_empty() {
                continue;
            }
            ops.push(0);
            let offset = if let Some(&offset) = offsets.get(&ops) {
                offset
            } else {
                let offset = word(words.len() - 2 * count + 1)?;
                words.extend_from_slice(&ops);
                offsets.insert(ops, offset);
                offset
            };
            words[count + i] = offset;
        }
        word(words.len() - 2 * count)?;
        Ok(words)
    }
}

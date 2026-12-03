use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NameRoles {
    identifiers: Vec<String>,
    uses: BTreeMap<String, SymbolNames>,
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
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    open: SymbolNames,
    close: Option<String>,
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
    scopes: HashMap<&'a str, u16>,
    owner_starts_with: &'a dyn Fn(usize, &[String]) -> bool,
}

fn word(value: usize) -> Result<u16, String> {
    u16::try_from(value).map_err(|_| "name-role index exceeds 65535".into())
}

impl NameRoles {
    pub(crate) fn referenced_rules(&self) -> HashSet<&str> {
        let mut names = HashSet::new();
        for use_rules in self.uses.values() {
            names.extend(use_rules.names().iter().map(String::as_str));
        }
        names.extend(self.bindings.iter().map(|binding| binding.rule.as_str()));
        for scope in &self.scopes {
            names.extend(scope.close.as_deref());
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

    pub(crate) fn owners(&self) -> impl Iterator<Item = &str> {
        self.scopes
            .iter()
            .filter_map(|scope| scope.owner.as_deref())
    }

    pub fn compile<'a>(
        &'a self,
        names: &[&'a str],
        grammar_names: &[&'a str],
        fields: &'a [&'a str],
        token_count: usize,
        owner_starts_with: &'a dyn Fn(usize, &[String]) -> bool,
    ) -> Result<Vec<u16>, String> {
        let mut symbols = HashMap::<_, Vec<_>>::new();
        for (id, &name) in names.iter().enumerate() {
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
            owner_starts_with,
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
                compiler.scopes.insert(name, word(i + 1)?);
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
        for binding in &self.bindings {
            compiler.add_binding(binding)?;
        }
        compiler.finish()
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
        let opens = scope.open.names();
        if opens.is_empty() {
            return Err("a scope must declare an opening token".into());
        }
        let destination = self.destination(scope.destination.as_deref())?;
        let conditional = u16::from(!scope.reset.is_empty() || !scope.otherwise.is_empty());
        let mut op = vec![
            8,
            id,
            conditional | (u16::from(scope.next_scope_at.is_some()) << 1),
            destination,
        ];
        if scope.destination.is_none() && !scope.next_scope_in.is_empty() {
            return Err("nextScopeIn requires a destination scope".into());
        }
        self.emit_scope_end(scope, id, &mut op)?;
        for contexts in [&scope.transparent_in, &scope.next_scope_in] {
            Self::append_symbols(&mut op, &self.rule_indices(contexts)?)?;
        }
        for name in opens {
            self.emit_token(name, &op)?;
        }
        for (code, names) in [(4, &scope.reset), (5, &scope.otherwise)] {
            for name in names {
                self.emit_token(name, &[code, id])?;
            }
        }
        Ok(())
    }

    fn emit_scope_end(&mut self, scope: &Scope, id: u16, op: &mut Vec<u16>) -> Result<(), String> {
        match (&scope.close, &scope.owner) {
            (Some(close), None) => {
                op.push(0);
                if self.rules.contains_key(close.as_str()) {
                    self.emit_rules(std::slice::from_ref(close), &[3, id])?;
                } else {
                    self.emit_token(close, &[3, id])?;
                }
            }
            (None, Some(owner)) => {
                let rules = self.rule_ids(owner)?.to_vec();
                op.push(word(rules.len())?);
                for rule in rules {
                    if !(self.owner_starts_with)(rule, scope.open.names()) {
                        return Err(format!(
                            "scope owner '{owner}' must start every production directly with a configured token and use every configured opener"
                        ));
                    }
                    op.push(word(rule)?);
                    self.assign(rule, owner, &[3, id])?;
                }
            }
            _ => return Err("a name-role scope must specify exactly one of close or owner".into()),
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

    fn rule_indices(&self, names: &[String]) -> Result<Vec<u16>, String> {
        let mut indices = Vec::new();
        for name in names {
            for &id in self.rule_ids(name)? {
                indices.push(word(id)?);
            }
        }
        Ok(indices)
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

    fn add_binding(&mut self, binding: &Binding) -> Result<(), String> {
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
        let op = [7, role, next, self.field_selector(&binding.field)?];
        self.emit_rules(std::slice::from_ref(&binding.rule), &op)
    }

    fn destination(&self, name: Option<&str>) -> Result<u16, String> {
        match name {
            Some(name) => self
                .scopes
                .get(name)
                .copied()
                .ok_or_else(|| format!("unknown scope '{name}'")),
            None => Ok(0),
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

    fn emit_token(&mut self, name: &str, op: &[u16]) -> Result<(), String> {
        let ids = self
            .symbols
            .get(name)
            .ok_or_else(|| format!("unknown name-role token '{name}'"))?
            .clone();
        let mut emitted = false;
        for id in ids {
            if id >= self.token_count {
                continue;
            }
            self.assign(id, name, op)?;
            emitted = true;
        }
        if !emitted {
            return Err(format!("'{name}' has no matching parser token"));
        }
        Ok(())
    }

    fn assign(&mut self, id: usize, name: &str, op: &[u16]) -> Result<(), String> {
        if !self.assigned.insert(id) {
            let event = match op[0] {
                7 => "name bindings",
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

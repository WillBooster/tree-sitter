use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NameRoles {
    identifiers: Vec<String>,
    uses: BTreeMap<String, String>,
    bindings: Vec<Binding>,
    #[serde(default)]
    scopes: Vec<Scope>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    rule: String,
    role: Option<String>,
    path: Vec<String>,
    next_scope: Option<String>,
    #[serde(default)]
    only_when_bound: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    open: ScopeStart,
    close: String,
    #[serde(default)]
    reset: Vec<String>,
    #[serde(default)]
    otherwise: Vec<String>,
    #[serde(default)]
    transparent_in: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum ScopeStart {
    One(String),
    Many(Vec<String>),
}

impl ScopeStart {
    fn names(&self) -> &[String] {
        match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::Many(names) => names,
        }
    }
}

struct ProfileCompiler<'a> {
    symbols: HashMap<&'a str, Vec<usize>>,
    fields: &'a [&'a str],
    token_count: usize,
    symbol_count: usize,
    tags: Vec<u16>,
    events: Vec<Vec<u16>>,
    roles: HashMap<&'a str, u16>,
    scopes: HashMap<&'a str, u16>,
}

fn word(value: usize) -> Result<u16, String> {
    u16::try_from(value).map_err(|_| "name-role index exceeds 65535".into())
}

impl NameRoles {
    pub fn compile<'a>(
        &'a self,
        names: &[&'a str],
        fields: &'a [&'a str],
        token_count: usize,
        symbol_count: usize,
    ) -> Result<Vec<u16>, String> {
        let mut symbols = HashMap::<_, Vec<_>>::new();
        for (id, &name) in names.iter().enumerate() {
            symbols.entry(name).or_default().push(id);
        }
        let mut compiler = ProfileCompiler {
            symbols,
            fields,
            token_count,
            symbol_count,
            tags: vec![0; names.len()],
            events: vec![Vec::new(); names.len()],
            roles: HashMap::new(),
            scopes: HashMap::new(),
        };
        for name in &self.identifiers {
            for id in compiler.ids(name)?.to_vec() {
                compiler.tags[id] = 0x8000;
            }
        }
        for (i, (role, symbol)) in self.uses.iter().enumerate() {
            compiler.add_use(role, symbol, word(i + 1)?)?;
        }
        for (i, scope) in self.scopes.iter().enumerate() {
            compiler.add_scope(scope, word(i + 1)?)?;
        }
        for binding in &self.bindings {
            compiler.add_binding(binding)?;
        }
        compiler.finish()
    }
}

impl<'a> ProfileCompiler<'a> {
    fn ids(&self, name: &str) -> Result<&[usize], String> {
        self.symbols
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| format!("unknown name-role symbol '{name}'"))
    }

    fn add_use(&mut self, role: &'a str, symbol: &str, id: u16) -> Result<(), String> {
        if id >= 0x8000 {
            return Err("too many name roles".into());
        }
        self.roles.insert(role, id);
        let mut found = false;
        let ids = self.ids(symbol)?.to_vec();
        for index in ids {
            if index < self.token_count || index >= self.symbol_count {
                continue;
            }
            found = true;
            if self.tags[index] & 0x7fff != 0 {
                return Err(format!("multiple roles for '{symbol}'"));
            }
            self.tags[index] |= id;
        }
        if !found {
            return Err(format!("'{symbol}' must name a reducible rule"));
        }
        Ok(())
    }

    fn add_scope(&mut self, scope: &'a Scope, id: u16) -> Result<(), String> {
        let opens = scope.open.names();
        if opens.is_empty() {
            return Err("a scope must declare an opening token".into());
        }
        let mut op = vec![
            6,
            id,
            u16::from(!scope.reset.is_empty() || !scope.otherwise.is_empty()),
        ];
        let owners = self.nonterminal_ids(std::slice::from_ref(&scope.close))?;
        Self::append_symbols(&mut op, &owners)?;
        let transparent = self.nonterminal_ids(&scope.transparent_in)?;
        if !scope.transparent_in.is_empty() && transparent.is_empty() {
            return Err("scope context must name a rule".into());
        }
        Self::append_symbols(&mut op, &transparent)?;
        for name in opens {
            if self.scopes.insert(name, id).is_some() {
                return Err(format!("multiple scopes starting at '{name}'"));
            }
            self.emit(name, &op, 0..self.token_count)?;
        }
        self.emit(&scope.close, &[3, id], 0..self.symbol_count)?;
        for (code, names) in [(4, &scope.reset), (5, &scope.otherwise)] {
            for name in names {
                self.emit(name, &[code, id], 0..self.token_count)?;
            }
        }
        Ok(())
    }

    fn nonterminal_ids(&self, names: &[String]) -> Result<Vec<u16>, String> {
        let mut result = Vec::new();
        for name in names {
            for &id in self.ids(name)? {
                if id >= self.token_count && id < self.symbol_count {
                    result.push(word(id)?);
                }
            }
        }
        Ok(result)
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
        let next = binding
            .next_scope
            .as_deref()
            .map(|key| {
                self.scopes
                    .get(key)
                    .copied()
                    .ok_or_else(|| format!("unknown scope '{key}'"))
            })
            .transpose()?
            .unwrap_or(0);
        if binding.path.is_empty() {
            return Err("binding paths must contain a field or child step".into());
        }
        let role = role | if binding.only_when_bound { 0x8000 } else { 0 };
        let mut op = vec![1, role, next, word(binding.path.len())?];
        for (index, step) in binding.path.iter().enumerate() {
            let encoded = self.path_step(step)?;
            if encoded & 0x8000 != 0 && index + 1 != binding.path.len() {
                return Err("a recursive binding field must end its path".into());
            }
            op.push(encoded);
        }
        self.emit(&binding.rule, &op, self.token_count..self.symbol_count)
    }

    fn path_step(&self, step: &str) -> Result<u16, String> {
        if step == "*" {
            return Ok(0);
        }
        let field = step.strip_suffix('*').unwrap_or(step);
        let index = self
            .fields
            .iter()
            .position(|&name| name == field)
            .ok_or_else(|| format!("unknown binding field '{field}'"))?;
        let id = word(index + 1)?;
        if id >= 0x8000 {
            return Err(format!("field ID out of range for '{field}'"));
        }
        Ok(if step.ends_with('*') { id | 0x8000 } else { id })
    }

    fn emit(
        &mut self,
        name: &str,
        op: &[u16],
        range: std::ops::Range<usize>,
    ) -> Result<(), String> {
        let ids = self.ids(name)?.to_vec();
        let mut emitted = false;
        for id in ids {
            if range.contains(&id) {
                self.events[id].extend_from_slice(op);
                emitted = true;
            }
        }
        if !emitted {
            return Err(format!("'{name}' has no matching parser action"));
        }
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

function alias(rule, value) {
  const result = {
    type: "ALIAS",
    content: normalize(rule),
    named: false,
    value: undefined
  };

  switch (value.constructor) {
    case String: {
      result.named = false;
      result.value = value;
      return result;
    }
    case ReferenceError: {
      result.named = true;
      result.value = value.symbol.name;
      return result;
    }
    case Object:
    case GrammarSymbol: {
      if (typeof value.type === 'string' && value.type === 'SYMBOL') {
        result.named = true;
        result.value = value.name;
        return result;
      }
    }
  }

  throw new Error(`Invalid alias value ${value}`);
}

function blank() {
  return {
    type: "BLANK"
  };
}

function eof() {
  return {
    type: "EOF"
  };
}

function field(name, rule) {
  if (typeof name !== "string" || !/^[a-zA-Z_][a-zA-Z0-9_]*$/.test(name)) {
    throw new Error(`Invalid field name '${name}': field names must start with a letter or underscore, followed by letters, digits, or underscores`);
  }
  return {
    type: "FIELD",
    name,
    content: normalize(rule)
  }
}

function choice(...elements) {
  return {
    type: "CHOICE",
    members: elements.map(normalize)
  };
}

function conditionalList(name, options) {
  return new ConditionalList(name, options).rules();
}

const LIST_ITEM = 1;
const LIST_SEPARATOR = 2;
const LIST_END = 4;

class ConditionalList {
  constructor(name, options) {
    this.name = name;
    this.options = options;
    this.start = options.allowEmpty ? LIST_ITEM | LIST_END : LIST_ITEM;
    this.afterItem = LIST_SEPARATOR | LIST_END;
    this.afterSeparator = options.trailingSeparator ? LIST_ITEM | LIST_END : LIST_ITEM;
    this.branchName = sym(options.branchName ?? name + '_conditional');
    this.reachable = new Map([...this.exits(this.start)].map(from => [from, this.exits(from)]));
  }

  rules() {
    const accepted = [...this.reachable.get(this.start)].filter(state => state & LIST_END);
    const rules = { [this.name]: () => choice(...accepted.map(to => this.path(this.start, to))) };
    for (const [from, exits] of this.reachable) {
      for (const to of exits) {
        rules[this.path(from, to).name] = () => this.steps(from, to);
        const openings = [];
        for (const joined of exits) {
          const tails = this.alternatives(from, joined, to);
          if (tails.length === 0) continue;
          const tail = this.symbol('arms', from, joined, to);
          rules[tail.name] = () => choice(...tails);
          openings.push(seq(this.options.open, this.arm(from, joined), tail));
        }
        rules[this.symbol('branch', from, to).name] = () => choice(...openings);
      }
    }
    const owner = this.options.conflictOwner ?? this.name;
    return Object.fromEntries(Object.entries(rules).map(([key, build]) => [
      key, $ => ({ ...build(), conflict_owner: normalize($[owner]).name }),
    ]));
  }

  // Intersect the legal next tokens across arms, including the identity
  // transition contributed by an omitted else arm.
  exits(entry) {
    const exits = new Set([entry]);
    for (const state of exits) {
      if (state & LIST_ITEM) {
        exits.add(this.afterItem);
        if (this.options.finalItem !== undefined) exits.add(LIST_END);
      }
      if (state & LIST_SEPARATOR) exits.add(this.afterSeparator);
      for (const other of exits) {
        if (state & other) exits.add(state & other);
      }
    }
    return exits;
  }

  steps(from, to) {
    const steps = [];
    for (const before of this.reachable.get(from)) {
      const previous = this.arm(from, before);
      if ((before & LIST_ITEM) && to === this.afterItem) steps.push(seq(previous, this.options.item));
      if ((before & LIST_ITEM) && to === LIST_END && this.options.finalItem !== undefined) {
        steps.push(seq(previous, this.options.finalItem));
      }
      if ((before & LIST_SEPARATOR) && to === this.afterSeparator) steps.push(seq(previous, this.options.separator));
      if (this.reachable.get(before).has(to)) {
        steps.push(seq(previous, alias(this.symbol('branch', before, to), this.branchName)));
      }
    }
    return choice(...steps);
  }

  alternatives(from, joined, to) {
    const tails = [];
    if ((joined & from) === to) tails.push(this.options.close);
    for (const end of this.reachable.get(from)) {
      const common = joined & end;
      if (common === to) tails.push(seq(this.options.else, this.arm(from, end), this.options.close));
      if (this.options.elif !== undefined && (common & to) === to) {
        tails.push(seq(this.options.elif, this.arm(from, end), this.symbol('arms', from, common, to)));
      }
    }
    return tails;
  }

  arm(from, to) {
    const path = this.path(from, to);
    return from === to ? optional(path) : path;
  }

  path(from, to) {
    return this.symbol('path', from, to);
  }

  symbol(role, ...states) {
    return sym('_' + [this.name, role, ...states].join('_'));
  }
}

function optional(value) {
  checkArguments(arguments, arguments.length, optional, 'optional');
  return choice(value, blank());
}

function prec(number, rule) {
  return precedenceRule('PREC', number, rule, { args: arguments, caller: prec, name: 'prec' });
}

prec.left = function (number, rule) {
  return precedenceRule('PREC_LEFT', number, rule, { args: arguments, caller: prec.left, name: 'prec.left', optional: true });
}

prec.right = function (number, rule) {
  return precedenceRule('PREC_RIGHT', number, rule, { args: arguments, caller: prec.right, name: 'prec.right', optional: true });
}

prec.dynamic = function (number, rule) {
  return precedenceRule('PREC_DYNAMIC', number, rule, { args: arguments, caller: prec.dynamic, name: 'prec.dynamic' });
}

function precedenceRule(type, number, rule, options) {
  // oxlint-disable-next-line unicorn/no-null -- Null and undefined both denote an omitted precedence argument.
  if (options.optional && (rule === undefined || rule === null)) {
    rule = number;
    number = 0;
  }
  checkPrecedence(number);
  checkArguments(
    options.args,
    options.args.length - 1,
    options.caller,
    options.name,
    options.optional ? ' and an optional precedence argument' : ' and a precedence argument'
  );
  return { type, value: number, content: normalize(rule) };
}

function repeat(rule) {
  checkArguments(arguments, arguments.length, repeat, 'repeat');
  return {
    type: "REPEAT",
    content: normalize(rule)
  };
}

function repeat1(rule) {
  checkArguments(arguments, arguments.length, repeat1, 'repeat1');
  return {
    type: "REPEAT1",
    content: normalize(rule)
  };
}

function seq(...elements) {
  return {
    type: "SEQ",
    members: elements.map(normalize)
  };
}

class GrammarSymbol {
  type = 'SYMBOL';
constructor(name) {
    
    this.name = name;
  }
}

function reserved(wordset, rule) {
  if (typeof wordset !== 'string') {
    throw new TypeError('Invalid reserved word set name: ' + wordset)
  }
  return {
    type: "RESERVED",
    content: normalize(rule),
    context_name: wordset,
  }
}

function sym(name) {
  return new GrammarSymbol(name);
}

function token(value) {
  checkArguments(arguments, arguments.length, token, 'token', '', 'literal');
  return {
    type: "TOKEN",
    content: normalize(value)
  };
}

token.nonkeyword = function (value) {
  checkArguments(arguments, arguments.length, token.nonkeyword, 'token.nonkeyword', '', 'literal');
  return {
    type: "NONKEYWORD_TOKEN",
    content: normalize(value)
  };
}

token.immediate = function (value) {
  checkArguments(arguments, arguments.length, token.immediate, 'token.immediate', '', 'literal');
  return {
    type: "IMMEDIATE_TOKEN",
    content: normalize(value)
  };
}

function normalize(value) {
  if (value === undefined)
    throw new Error("Undefined symbol");

  switch (value.constructor) {
    case String: {
      return {
        type: 'STRING',
        value
      };
    }
    case RegExp: {
      return value.flags ? {
        type: 'PATTERN',
        value: value.source,
        flags: value.flags
      } : {
        type: 'PATTERN',
        value: value.source
      };
    }
    case RustRegex: {
      return {
        type: 'PATTERN',
        value: value.value
      };
    }
    case ReferenceError: {
      throw value
    }
    default: {
      if (typeof value.type === 'string') {
        return value;
      } else {
        throw new TypeError(`Invalid rule: ${value}`);
      }
    }
  }
}

function RuleBuilder(ruleMap) {
  return new Proxy({}, {
    get(_, propertyName) {
      const symbol = sym(propertyName);

      if (!ruleMap || Object.prototype.hasOwnProperty.call(ruleMap, propertyName)) {
        return symbol;
      } else {
        const error = new ReferenceError(`Undefined symbol '${String(propertyName)}'`);
        error.symbol = symbol;
        return error;
      }
    }
  })
}

function grammar(baseGrammar, options) {
  let inherits;

  if (!options) {
    options = baseGrammar;
    baseGrammar = {
      name: undefined,
      rules: {},
      extras: [normalize(/\s/)],
      conflicts: [],
      externals: [],
      inline: [],
      supertypes: [],
      precedences: [],
      reserved: {},
    };
  } else {
    baseGrammar = baseGrammar.grammar;
    inherits = baseGrammar.name;
  }

  let externals = baseGrammar.externals;
  if (options.externals) {
    if (typeof options.externals !== "function") {
      throw new TypeError("Grammar's 'externals' property must be a function.");
    }

    const externalsRuleBuilder = RuleBuilder()
    const externalRules = options.externals.call(externalsRuleBuilder, externalsRuleBuilder, baseGrammar.externals);

    if (!Array.isArray(externalRules)) {
      throw new TypeError("Grammar's 'externals' property must return an array of rules.");
    }

    externals = externalRules.map(normalize);
  }

  const ruleMap = {};
  for (const key of Object.keys(options.rules)) {
    ruleMap[key] = true;
  }
  for (const key of Object.keys(baseGrammar.rules)) {
    ruleMap[key] = true;
  }
  for (const external of externals) {
    if (typeof external.name === 'string') {
      ruleMap[external.name] = true;
    }
  }

  const caseInsensitiveKeywords = options.caseInsensitiveKeywords ?? baseGrammar.case_insensitive_keywords;
  if (caseInsensitiveKeywords !== undefined && typeof caseInsensitiveKeywords !== "boolean") {
    throw new Error("Grammar's 'caseInsensitiveKeywords' property must be a boolean.");
  }

  const ruleBuilder = RuleBuilder(ruleMap);

  const name = options.name;
  if (typeof name !== "string") {
    throw new TypeError("Grammar's 'name' property must be a string.");
  }

  if (!/^[a-zA-Z_]\w*$/.test(name)) {
    throw new Error("Grammar's 'name' property must not start with a digit and cannot contain non-word characters.");
  }

  if (inherits && typeof inherits !== "string") {
    throw new Error("Base grammar's 'name' property must be a string.");
  }

  if (inherits && !/^[a-zA-Z_]\w*$/.test(name)) {
    throw new Error("Base grammar's 'name' property must not start with a digit and cannot contain non-word characters.");
  }

  const rules = Object.assign({}, baseGrammar.rules);
  if (options.rules) {
    if (typeof options.rules !== "object") {
      throw new TypeError("Grammar's 'rules' property must be an object.");
    }

    for (const ruleName of Object.keys(options.rules)) {
      const ruleFn = options.rules[ruleName];
      if (typeof ruleFn !== "function") {
        throw new TypeError(`Grammar rules must all be functions. '${ruleName}' rule is not.`);
      }
      const rule = ruleFn.call(ruleBuilder, ruleBuilder, baseGrammar.rules[ruleName]);
      if (rule === undefined) {
        throw new Error(`Rule '${ruleName}' returned undefined.`);
      }
      rules[ruleName] = normalize(rule);
    }
  }

  let reserved = { ...baseGrammar.reserved };
  if (options.reserved) {
    if (typeof options.reserved !== "object") {
      throw new TypeError("Grammar's 'reserved' property must be an object.");
    }

    for (const reservedWordSetName of Object.keys(options.reserved)) {
      const reservedWordSetFn = options.reserved[reservedWordSetName]
      if (typeof reservedWordSetFn !== "function") {
        throw new TypeError(`Grammar reserved word sets must all be functions. '${reservedWordSetName}' is not.`);
      }

      const reservedTokens = reservedWordSetFn.call(ruleBuilder, ruleBuilder, baseGrammar.reserved[reservedWordSetName]);

      if (!Array.isArray(reservedTokens)) {
        throw new TypeError(`Grammar's reserved word set functions must all return arrays of rules. '${reservedWordSetName}' does not.`);
      }

      reserved[reservedWordSetName] = reservedTokens.map(normalize);
    }
  }

  let extras = [...baseGrammar.extras];
  if (options.extras) {
    if (typeof options.extras !== "function") {
      throw new TypeError("Grammar's 'extras' property must be a function.");
    }

    extras = options.extras
      .call(ruleBuilder, ruleBuilder, baseGrammar.extras)

    if (!Array.isArray(extras)) {
      throw new TypeError("Grammar's 'extras' function must return an array.")
    }

    extras = extras.map(normalize);
  }

  let word = baseGrammar.word;
  if (options.word) {
    const wordRule = options.word.call(ruleBuilder, ruleBuilder);
    if (wordRule?.name === 'ReferenceError') {
      throw new Error("Grammar's 'word' property must be a valid named rule.");
    }

    if (wordRule?.type !== 'SYMBOL' || typeof wordRule.name !== 'string') {
      throw new Error("Grammar's 'word' property must be a named rule.");
    }

    word = wordRule.name;
  }

  let conflicts = baseGrammar.conflicts;
  if (options.conflicts) {
    if (typeof options.conflicts !== "function") {
      throw new TypeError("Grammar's 'conflicts' property must be a function.");
    }

    const baseConflictRules = baseGrammar.conflicts.map(conflict => conflict.map(sym));
    const conflictRules = options.conflicts.call(ruleBuilder, ruleBuilder, baseConflictRules);

    conflicts = normalizeRuleGroups(
      conflictRules,
      'conflicts',
      ['SYMBOL'],
      "Grammar's conflicts must contain only named rules."
    ).map(group => group.map(rule => rule.name));
  }

  let inline = baseGrammar.inline;
  if (options.inline) {
    if (typeof options.inline !== "function") {
      throw new TypeError("Grammar's 'inline' property must be a function.");
    }

    const baseInlineRules = baseGrammar.inline.map(sym);
    const inlineRules = options.inline.call(ruleBuilder, ruleBuilder, baseInlineRules);

    if (!Array.isArray(inlineRules)) {
      throw new TypeError("Grammar's inline must be an array of rules.");
    }

    inline = inlineRules.filter((symbol, index, self) => {
      if (symbol?.name === 'ReferenceError') {
        console.log(`Warning: inline rule '${symbol.symbol.name}' is not defined.`);
        return false;
      }
      if (symbol?.type !== 'SYMBOL' || typeof symbol.name !== 'string') {
        throw new Error("Grammar's inline property must contain only named rules.");
      }
      if (self.findIndex(s => s?.name === symbol.name) !== index) {
        console.log(`Warning: duplicate inline rule '${symbol.name}'`);
        return false;
      }
      return true;
    }).map(symbol => symbol.name);
  }

  const supertypes = namedRules(options, 'supertypes', ruleBuilder, baseGrammar.supertypes, 'Supertype rule');
  const mergeableExternals = normalizeMergeableExternals(options, ruleBuilder, baseGrammar.mergeable_externals ?? []);

  let precedences = baseGrammar.precedences;
  if (options.precedences) {
    if (typeof options.precedences !== "function") {
      throw new TypeError("Grammar's 'precedences' property must be a function");
    }
    precedences = options.precedences.call(ruleBuilder, ruleBuilder, baseGrammar.precedences);
    precedences = normalizeRuleGroups(
      precedences,
      'precedences',
      ['STRING', 'SYMBOL'],
      "Grammar's precedences must contain only precedence names or named rules."
    );
  }

  if (Object.keys(rules).length === 0) {
    throw new Error("Grammar must have at least one rule.");
  }

  return {
    grammar: {
      name,
      inherits,
      case_insensitive_keywords: caseInsensitiveKeywords,
      word,
      rules,
      extras,
      conflicts,
      precedences,
      externals,
      inline,
      supertypes,
      name_roles: options.nameRoles,
      mergeable_externals: mergeableExternals.length > 0 ? mergeableExternals : undefined,
      reserved,
    },
  };
}

function normalizeRuleGroups(groups, property, allowedTypes, invalidRuleMessage) {
  const invalidGroupMessage = `Grammar's ${property} must be an array of arrays of rules.`;
  if (!Array.isArray(groups)) throw new TypeError(invalidGroupMessage);
  return groups.map(group => {
    if (!Array.isArray(group)) throw new TypeError(invalidGroupMessage);
    return group.map(entry => {
      const rule = normalize(entry);
      if (!allowedTypes.includes(rule.type)) throw new Error(invalidRuleMessage);
      return rule;
    });
  });
}

function namedRules(options, property, ruleBuilder, previous, description) {
  if (!options[property]) {
    return previous;
  }
  if (typeof options[property] !== "function") {
    throw new TypeError(`Grammar's '${property}' property must be a function.`);
  }

  const rules = options[property].call(ruleBuilder, ruleBuilder, previous.map(sym));

  if (!Array.isArray(rules)) {
    throw new TypeError(`Grammar's ${property} must be an array of rules.`);
  }

  return rules.map(symbol => {
    if (symbol?.name === 'ReferenceError') {
      throw new Error(`${description} \`${symbol.symbol.name}\` is not defined.`);
    }
    if (symbol?.type !== 'SYMBOL' || typeof symbol.name !== 'string') {
      throw new Error(`Grammar's ${property} property must contain only named rules.`);
    }
    return symbol.name;
  });
}

function normalizeMergeableExternals(options, ruleBuilder, previous) {
  if (!options.mergeableExternals) return previous;
  if (typeof options.mergeableExternals !== 'function') {
    throw new TypeError("Grammar's 'mergeableExternals' property must be a function.");
  }
  const entries = options.mergeableExternals.call(
    ruleBuilder,
    ruleBuilder,
    previous.map(entry => typeof entry === 'string' ? sym(entry) : {token: sym(entry.name), unless: entry.unless}),
  );
  if (!Array.isArray(entries)) throw new TypeError("Grammar's mergeableExternals must be an array.");
  return entries.map(entry => {
    const {name} = tokenSymbol(entry?.token ?? entry);
    if (!entry.token) return name;
    if (!Array.isArray(entry.unless)) {
      throw new TypeError(`\`unless\` of the mergeable external \`${name}\` must be an array of tokens.`);
    }
    return {name, unless: entry.unless.map(normalize)};
  });
}

function tokenSymbol(symbol) {
  if (symbol?.name === 'ReferenceError') {
    throw new Error(`Mergeable external \`${symbol.symbol.name}\` is not defined.`);
  }
  if (symbol?.type !== 'SYMBOL' || typeof symbol.name !== 'string') {
    throw new Error("Grammar's mergeableExternals must contain only named rules or objects with `token` and `unless`.");
  }
  return symbol;
}

class RustRegex {
  constructor(value) {
    this.value = value;
  }
}

function checkArguments(args, ruleCount, caller, callerName, suffix = '', argType = 'rule') {
  // Allow for .map() usage where additional arguments are index and the entire array.
  const isMapCall = ruleCount === 3 && typeof args[1] === 'number' && Array.isArray(args[2]);
  if (isMapCall) {
    ruleCount = typeof args[2] === 'number' ? 1 : args[2].length;
  }
  if (ruleCount > 1 && !isMapCall) {
    const error = new Error(`The \`${callerName}\` function only takes one ${argType} argument${suffix}.\nYou passed in multiple ${argType}s. Did you mean to call \`seq\`?\n`);
    Error.captureStackTrace(error, caller);
    throw error
  }
}

function checkPrecedence(value) {
  // oxlint-disable-next-line unicorn/no-null -- Null and undefined both denote an omitted precedence argument.
  if (value === undefined || value === null) {
    throw new Error('Missing precedence value');
  }
}

function getEnv(name) {
  if (globalThis.native) return globalThis.__ts_grammar_path;
  if (globalThis.process) return process.env[name]; // Node/Bun
  if (globalThis.Deno) return Deno.env.get(name); // Deno
  throw new Error("Unsupported JS runtime");
}

globalThis.alias = alias;
globalThis.blank = blank;
globalThis.eof = eof;
globalThis.choice = choice;
globalThis.conditionalList = conditionalList;
globalThis.optional = optional;
globalThis.prec = prec;
globalThis.repeat = repeat;
globalThis.repeat1 = repeat1;
globalThis.reserved = reserved;
globalThis.seq = seq;
globalThis.sym = sym;
globalThis.token = token;
globalThis.grammar = grammar;
globalThis.field = field;
globalThis.RustRegex = RustRegex;

const grammarPath = getEnv("TREE_SITTER_GRAMMAR_PATH");
let result = await import(grammarPath);
let grammarObj = result.default?.grammar ?? result.grammar;

if (globalThis.native && !grammarObj) {
  grammarObj = globalThis.module.exports.grammar;
}

const object = {
  "$schema": "https://tree-sitter.github.io/tree-sitter/assets/schemas/grammar.schema.json",
  ...grammarObj,
};
const output = JSON.stringify(object);

if (globalThis.native) {
  globalThis.output = output;
} else if (globalThis.process) { // Node/Bun
  process.stdout.write(output);
} else if (globalThis.Deno) { // Deno
  Deno.stdout.writeSync(new TextEncoder().encode(output));
} else {
  throw new Error("Unsupported JS runtime");
}

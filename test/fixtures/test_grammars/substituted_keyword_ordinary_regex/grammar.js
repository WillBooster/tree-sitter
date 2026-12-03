module.exports = grammar({
 name: 'substituted_keyword_ordinary_regex',
 word: $ => $.identifier,
 reserved: { global: _ => [], labels: _ => ['if'] },
 rules: {
   source: $ => repeat(choice($.a, $.b, $.c, $.e)),
   a: $ => seq('a', $.group, choice($.label, $.alternate)),
   b: _ => seq('b', 'if'),
   c: $ => seq('c', $.group, $.raw, ':'),
   e: $ => seq('e', $.group, 'for', '!'),
   alternate: _ => /@|#/,
   label: $ => reserved('labels', $.identifier),
   identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
   raw: _ => /if|IF|@/,
   group: _ => seq('(', ')'),
 }
});

module.exports = grammar({
  name: 'substituted_keyword_raw_token',
  word: $ => $.identifier,
  reserved: {
    global: _ => ['for'],
    empty: _ => [],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.e)),
    a: $ => seq('a', $.group, $.label),
    b: $ => seq('b', choice('if', $.raw)),
    c: $ => seq('c', $.group, $.raw, ':'),
    e: $ => seq('e', $.group, 'for', '!'),
    identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
    raw: _ => token.nonkeyword(/if|IF/),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
  },
});

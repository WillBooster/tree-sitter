module.exports = grammar({
  name: 'substituted_keyword_raw_prefix',
  word: $ => $.identifier,
  reserved: {
    global: _ => ['for'],
    empty: _ => [],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.e)),
    a: $ => seq('a', $.group, $.label),
    b: $ => seq('b', choice('if', $.fallback)),
    fallback: _ => token.nonkeyword(/if|ix/),
    c: $ => seq('c', $.group, $.raw, ':'),
    e: $ => seq('e', $.group, 'for', '!'),
    identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
    raw: _ => token.nonkeyword(prec(2, /fo|FO/)),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
  },
});

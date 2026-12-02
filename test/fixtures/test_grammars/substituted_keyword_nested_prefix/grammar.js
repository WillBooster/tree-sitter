module.exports = grammar({
  name: 'substituted_keyword_nested_prefix',
  word: $ => $.identifier,
  reserved: { global: _ => [], empty: _ => [] },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.e)),
    a: $ => seq('a', $.group, choice($.label, $.alternate)),
    b: $ => seq('b', choice('if1', $.fallback)),
    fallback: _ => token.nonkeyword(/if1|ix1/),
    c: $ => seq('c', $.group, $.raw, ':'),
    e: $ => seq('e', $.group, $.kw, choice('!', '?')),
    kw: _ => token(prec(3, seq('fo', prec(1, 'r1')))),
    alternate: _ => /fo|#|@/,
    identifier: _ => /[A-Za-z]+[0-9]/,
    raw: _ => token(prec(2, seq('fo', optional(prec(1, 'ra'))))),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
  },
});

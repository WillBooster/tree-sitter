module.exports = grammar({
  name: 'substituted_keyword_incomplete_word',
  word: $ => $.identifier,
  reserved: { global: _ => [], empty: _ => [] },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.e)),
    a: $ => seq('a', $.group, choice($.label, $.alternate)),
    b: $ => seq('b', choice('if1', $.fallback)),
    fallback: _ => token.nonkeyword(/if1|ix1/),
    c: $ => seq('c', $.group, $.raw, ':'),
    e: $ => seq('e', $.group, $.kw, choice('!', '?')),
    kw: _ => token(prec(3, 'for1')),
    alternate: _ => /#|@/,
    identifier: _ => /[A-Za-z]+[0-9]/,
    raw: _ => token(prec(2, /fo|FO|@/)),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
  },
});

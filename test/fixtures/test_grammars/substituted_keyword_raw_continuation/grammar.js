module.exports = grammar({
  name: 'substituted_keyword_raw_continuation',
  word: $ => $.identifier,
  reserved: { global: _ => [], empty: _ => [] },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.e)),
    a: $ => seq('a', $.group, choice($.label, $.alternate)),
    b: $ => seq('b', choice('if', $.fallback)),
    fallback: _ => token.nonkeyword(/if|ix/),
    c: $ => seq('c', $.group, $.raw, ':'),
    e: $ => seq('e', $.group, $.kw, choice('!', '?')),
    kw: _ => token(prec(3, 'for')),
    alternate: _ => /#|@/,
    identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
    raw: _ => token(prec(2, /for[!?]|@/)),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
  },
});

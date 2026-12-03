module.exports = grammar({
  name: 'deferred_keyword_word_import',
  word: $ => $.identifier,
  reserved: {
    global: _ => ['for'],
    empty: _ => [],
  },
  rules: {
    source: $ => repeat(choice($.c, $.a, $.b, $.for_stmt)),
    c: $ => seq('c', $.group, choice($.identifier, $.keyword, $.raw, $.conflicting)),
    a: $ => seq('a', $.group, choice($.label, $.keyword, $.raw)),
    b: $ => seq('b', $.group, choice(seq($.keyword, ";"), seq($.raw, ":"), $.marker)),
    for_stmt: _ => seq('for', ';'),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
    identifier: _ => /[a-z]+/,
    keyword: _ => token(prec(3, 'if')),
    raw: _ => token.nonkeyword(prec(2, /if|xx/)),
    conflicting: _ => token(prec(3, '%')),
    marker: _ => /%+/,
  }
});

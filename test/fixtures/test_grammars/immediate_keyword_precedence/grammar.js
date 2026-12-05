export default grammar({
  name: 'immediate_keyword_precedence',
  word: $ => $.identifier,
  reserved: { global: $ => [$.keyword] },
  rules: {
    source: $ => repeat1(choice($.raw_pair, $.conditional, $.label)),
    raw_pair: $ => seq('a', $.group, $.raw, 'x'),
    conditional: $ => seq('b', $.group, choice($.keyword, $.raw)),
    keyword: () => token.immediate(prec(1, /i+f/)),
    label: $ => seq('c', $.identifier),
    group: () => seq('(', ')'),
    raw: () => token.nonkeyword(prec(3, /i|ifx|q|@/)),
    identifier: () => /[a-z]+/,
  },
});

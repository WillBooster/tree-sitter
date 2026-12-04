export default grammar({
  name: 'mixed_reserved_keyword_precedence',
  word: $ => $.identifier,
  reserved: { global: $ => [$.keyword, $.other] },
  rules: {
    source: $ => repeat1(choice(
      seq('a', $.group, choice(seq($.raw, 'x'), $.keyword, $.other)),
      seq('c', $.identifier),
    )),
    group: $ => seq('(', ')'),
    raw: $ => token(prec(3, /i|ifx|@/)),
    keyword: $ => 'if',
    other: $ => 'go',
    identifier: $ => /[a-z]+/,
  },
});

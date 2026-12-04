export default grammar({
  name: 'reserved_word_import_precedence',
  word: $ => $.identifier,
  reserved: { global: $ => [$.keyword] },
  rules: {
    source_file: $ => repeat1(choice($.first, $.second, $.label)),
    first: $ => seq('a', $.group, $.raw, 'x'),
    second: $ => seq('b', $.group, $.keyword),
    label: $ => seq('c', $.identifier),
    group: $ => seq('(', ')'),
    keyword: _ => token(prec(1, 'if')),
    raw: _ => token(prec(2, /i|ifx|@/)),
    identifier: _ => /[a-z]+/,
  },
});

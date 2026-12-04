export default grammar({
  name: 'reserved_immediate_word_import',
  word: $ => $.identifier,
  reserved: { global: $ => [$.keyword] },
  rules: {
    source: $ => repeat1(choice($.raw_pair, $.conditional, $.label)),
    raw_pair: $ => seq('a', $.group, $.raw, 'x'),
    conditional: $ => seq('b', $.group, $.keyword),
    keyword: () => token.immediate('if'),
    label: $ => seq('c', $.identifier),
    group: () => seq('(', ')'),
    raw: () => /q|@/,
    identifier: () => /[a-z]+/,
  },
});

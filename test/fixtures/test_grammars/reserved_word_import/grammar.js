export default grammar({
  name: 'reserved_word_import',
  word: $ => $.identifier,
  reserved: { global: () => ['if'] },
  rules: {
    source: $ => repeat1(choice($.raw_pair, $.conditional, $.label)),
    raw_pair: $ => seq('a', $.group, $.raw, 'x'),
    conditional: $ => seq('b', $.group, 'if'),
    label: $ => seq('c', $.identifier),
    group: () => seq('(', ')'),
    raw: () => /q|@/,
    identifier: () => /[a-z]+/,
  },
});

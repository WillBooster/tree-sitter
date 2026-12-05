export default grammar({
  name: 'reserved_separator_eof',
  word: $ => $.identifier,
  extras: () => [/[~\s]+/],
  reserved: { global: $ => [$.keyword] },
  rules: {
    source: $ => repeat1(choice(
      seq('a', $.group, optional($.raw)),
      seq('b', $.group, $.keyword),
      seq('c', $.identifier),
      seq('d', $.group, choice($.keyword, $.raw)),
      seq('e', $.group, $.keyword, 'x'),
    )),
    group: () => seq('(', ')'),
    raw: () => '@',
    keyword: () => 'if',
    identifier: () => /[a-z~]+/,
  },
});

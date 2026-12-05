export default grammar({
  name: 'reserved_separator_fallback',
  word: $ => $.identifier,
  extras: () => [/ @|[~\s]+/],
  reserved: { global: $ => [$.keyword] },
  rules: {
    source: $ => repeat1(choice(
      seq('a', $.group, $.keyword),
      seq('b', $.group, $.raw),
      seq('c', $.identifier),
    )),
    group: () => seq('(', ')'),
    raw: () => '@',
    keyword: () => 'if',
    identifier: () => /[a-z~]+/,
  },
});

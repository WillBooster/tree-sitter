export default grammar({
  name: 'reserved_keyword_successor',
  word: $ => $.identifier,
  extras: () => [/[~\s]+/],
  reserved: { global: $ => [$.keyword, $.tail] },
  rules: {
    source: $ => repeat1(choice(
      seq('a', $.head, $.digit),
      seq('b', $.head, $.tail),
      seq('c', $.identifier),
      seq('d', $.group, choice($.keyword, $.raw)),
    )),
    head: $ => seq($.group, $.keyword),
    group: () => token(seq('(', ')')),
    raw: () => '@',
    digit: () => /[0-9]+/,
    tail: () => 'x',
    keyword: () => 'if',
    identifier: () => /[a-z~][a-z~0-9]*/,
  },
});

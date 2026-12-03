module.exports = grammar({
  name: 'reservation_merged_from_later_state',
  word: $ => $.identifier,
  reserved: { global: _ => ['this'] },
  rules: {
    source: $ => repeat($.stmt),
    stmt: $ => choice(
      seq('b', $.val, ';'),
      seq('c', $.val, $.val, ';'),
      seq('x', 'this', ';'),
    ),
    val: $ => choice($.identifier, 'do'),
    identifier: _ => /[a-z]+/,
  },
});

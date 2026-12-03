module.exports = grammar({
  name: 'raw_reservation_merging',
  word: $ => $.identifier,
  reserved: {
    global: $ => ['for', $.reserved_if],
    empty: _ => [],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.raw_stmt, $.for_stmt)),
    a: $ => seq('a', $.value, choice($.label, $.if_marker)),
    b: $ => seq('b', $.value, $.identifier),
    c: $ => seq('c', $.value, $.upper_identifier),
    raw_stmt: $ => seq('raw', $.reserved_if),
    for_stmt: _ => seq('for', ';'),
    label: $ => reserved('empty', $.identifier),
    value: _ => seq('(', ')'),
    identifier: _ => /[a-z]+/,
    upper_identifier: _ => /[A-Z]+/,
    if_marker: _ => token(prec(1, 'IF')),
    reserved_if: _ => token.nonkeyword(prec(2, 'IF')),
  },
});

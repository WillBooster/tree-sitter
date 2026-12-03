module.exports = grammar({
  name: 'ordinary_keyword_state_merging',
  word: $ => $.identifier,
  reserved: {
    global: $ => ['for'],
    empty: _ => [],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.for_stmt)),
    a: $ => seq('a', choice(seq($.group, $.label), seq($.attribute, ';'))),
    b: $ => seq('b', choice(seq($.group, $.identifier), seq($.attribute, $.b_marker))),
    c: $ => seq('c', choice(seq($.group, '?'), seq($.attribute, choice('if', 'as', $.c_marker)))),
    for_stmt: _ => seq('for', ';'),
    label: $ => reserved('empty', $.identifier),
    group: _ => seq('(', ')'),
    attribute: _ => seq('(', ')'),
    identifier: _ => /[a-z][a-z0-9]*/,
    b_marker: _ => token(prec(1, 'C')),
    c_marker: _ => /C+/,
  },
});

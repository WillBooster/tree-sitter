module.exports = grammar({
  name: 'reserved_immediate_keyword_state_merging',
  word: $ => $.identifier,
  reserved: {
    global: $ => ['for', $.keyword],
    label_words: $ => [$.keyword],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c, $.for_stmt)),
    a: $ => seq('a', $.value, $.label),
    label: $ => reserved('label_words', $.identifier),
    b: $ => seq('b', $.value, choice($.identifier, $.b_marker)),
    c: $ => seq('c', $.value, choice(seq($.keyword, $.digits), $.label, $.c_marker)),
    for_stmt: _ => seq('for', ';'),
    value: _ => seq('(', ')'),
    identifier: _ => /[a-z][a-z0-9]*/,
    keyword: _ => token.immediate(prec(2, 'if')),
    digits: _ => /[0-9]+/,
    b_marker: _ => token(prec(1, 'C')),
    c_marker: _ => /C+/,
  },
});

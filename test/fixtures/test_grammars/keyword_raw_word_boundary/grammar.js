module.exports = grammar({
  name: 'keyword_raw_word_boundary',
  word: $ => $.identifier,
  rules: {
    source: $ => repeat(choice($.label, $.raw_value, $.keyword_value)),
    label: $ => seq('a', $.group, $.identifier),
    raw_value: $ => seq('c', $.group, $.raw, ':'),
    keyword_value: $ => seq('e', $.group, $.keyword, $.suffix),
    raw: _ => token(prec(0, /ix|@/)),
    keyword: _ => token(prec(0, 'for')),
    suffix: _ => /[xy][!?]/,
    identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
    group: _ => seq('(', ')'),
  },
});

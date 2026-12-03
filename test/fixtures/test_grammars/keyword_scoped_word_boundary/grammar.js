module.exports = grammar({
  name: 'keyword_scoped_word_boundary',
  word: $ => $.identifier,
  reserved: { global: _ => [], field: $ => [$.keyword] },
  rules: {
    source: $ => repeat(choice($.label, $.raw_value, $.keyword_value)),
    label: $ => seq('a', $.group, reserved('field', $.identifier)),
    raw_value: $ => seq('c', $.group, $.raw, ':'),
    keyword_value: $ => seq('e', $.group, $.keyword, $.suffix),
    raw: _ => token(prec(0, /for[!?]|@/)),
    keyword: _ => token(prec(0, 'for')),
    suffix: _ => /[xy][!?]/,
    identifier: _ => /[A-Za-z][A-Za-z0-9]*/,
    group: _ => seq('(', ')'),
  },
});

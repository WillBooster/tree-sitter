module.exports = grammar({
  name: 'reservation_overridden_wrapper',
  word: $ => $.identifier,
  reserved: {global: _ => [], open: _ => [], blocked: _ => ['for']},
  rules: {
    source: $ => repeat(choice($.label, $.keyword)),
    label: $ => seq('a', $.group, reserved('blocked', $.name)),
    name: $ => reserved('open', $.identifier),
    keyword: _ => seq('for', ';'),
    identifier: _ => /[a-z]+/,
    group: _ => seq('(', ')'),
  },
});

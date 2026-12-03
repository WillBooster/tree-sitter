module.exports = grammar({
  name: 'reservation_unrelated_follow',
  word: $ => $.identifier,
  reserved: {global: _ => [], blocked: _ => ['for']},
  rules: {
    source: $ => repeat(choice($.label, $.bang, $.keyword)),
    label: $ => seq($.group, $.identifier, ':'),
    bang: $ => seq($.group, reserved('blocked', '!')),
    keyword: _ => seq('for', ';'),
    identifier: _ => /[a-z]+/,
    group: _ => seq('(', ')'),
  },
});

// Inlining `_marked` replaces the dynamic precedence of `preferred` with -6. If the generator moved the
// inlined rule into a hidden rule, both would count and `preferred` would win with -2.
export default grammar({
  name: 'shared_rule_tails_with_inlined_precedence',

  inline: $ => [$._marked],

  conflicts: $ => [[$.preferred, $.other]],

  rules: {
    program: $ => choice($.preferred, $.other),

    preferred: $ => prec.dynamic(4, seq(
      optional('public'),
      optional('static'),
      optional('volatile'),
      optional('atomic'),
      'use',
      $._marked,
      '(',
      ')',
      ';',
    )),

    other: $ => prec.dynamic(-4, seq('public', 'static', 'volatile', 'atomic', 'use', $.name, '(', ')', ';')),

    _marked: $ => prec.dynamic(-6, $.name),

    name: _ => /[A-Z]+/,
  },
});

// The error shows whole productions, not the hidden rule for the end of `guard`.
export default grammar({
  name: 'shared_rule_tails_with_undeclared_conflict',

  rules: {
    program: $ => repeat($.statement),

    statement: $ => choice($.guard, ';'),

    guard: $ => seq(
      optional('public'), optional('static'), optional('final'), optional('sealed'),
      'if', '(', 'x', ')', $.statement, optional(seq('else', $.statement)),
    ),
  },
});

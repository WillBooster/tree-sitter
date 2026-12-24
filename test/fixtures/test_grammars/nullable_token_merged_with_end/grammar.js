// `t` can match the empty string, and the end of input is valid after `#` but not after `@`. If
// both sets shared a lex state, the state after `@` would gain the end of input: on `@ `, the lexer
// would read the space as the start of `u`, find the end of input instead of `y`, and return the
// end of input rather than the empty `t` it had accepted.
export default grammar({
  name: 'nullable_token_merged_with_end',

  rules: {
    source_file: $ => choice($.a, $.b),

    a: $ => seq('@', choice($.t, $.u, $.v)),

    b: $ => seq('#', optional(choice($.t, $.u, $.v))),

    t: _ => token.immediate(/x*/),

    u: _ => token.immediate(prec(1, ' y')),

    v: _ => 'z',
  },
});

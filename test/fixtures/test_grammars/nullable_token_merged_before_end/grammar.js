// `t` can match the empty string, and the end of input is valid after `@`, `"` and `#`. After `@`,
// neither `t` nor `u` can follow separators; after `"` and `#`, `"` and `q` can. If these sets shared
// a lex state, the lexer would prefer an empty `t` over `u`, so `@y` would give an error.
export default grammar({
  name: 'nullable_token_merged_before_end',

  rules: {
    source_file: $ => choice($.quoted, $.other, $.both),

    quoted: $ => seq('"', optional($.t), optional('"')),

    other: $ => seq('#', optional(choice($.t, $.q))),

    both: $ => seq('@', optional(choice($.t, $.u))),

    t: _ => token.immediate(/x*/),

    u: _ => token.immediate('y'),

    q: _ => 'z',
  },
});

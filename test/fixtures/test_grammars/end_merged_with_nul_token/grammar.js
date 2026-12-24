// `'\0'` also matches the end of input, but only in a lex state without the end of input, so the
// state after `thing` in `a` must not merge with the one in `b`.
export default grammar({
  name: 'end_merged_with_nul_token',

  rules: {
    source_file: $ => choice(seq('a', $.thing, choice('\n', '\0')), seq('b', $.thing)),

    thing: _ => seq('n', optional('?')),
  },
});

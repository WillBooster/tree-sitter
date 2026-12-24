// `'\0'` also matches the end of input, but only in a lex state without the end of input, so
// neither the parse state after `thing` in `a` nor its lex state may merge with one that accepts
// the end of input.
export default grammar({
  name: 'end_merged_with_nul_token',

  rules: {
    source_file: $ => choice(seq('a', $.thing, choice(';', '\0')), seq('b', $.thing)),

    thing: _ => seq('n', optional('?')),
  },
});

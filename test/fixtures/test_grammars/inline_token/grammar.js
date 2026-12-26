// The inlined token has a higher index than any rule.
export default grammar({
  name: 'inline_token',

  inline: $ => [$.word],

  rules: {
    program: $ => seq('(', '[', $.word, ']', ')'),
    word: _ => /[a-z]+/,
  },
});

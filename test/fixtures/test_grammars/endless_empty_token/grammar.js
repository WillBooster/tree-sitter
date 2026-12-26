export default grammar({
  name: 'endless_empty_token',
  externals: $ => [$._indent],
  rules: {
    document: $ => repeat(choice($.word, $.block)),
    block: $ => seq('do', $._indent, $.word),
    word: _ => /[a-c]+/,
  },
});

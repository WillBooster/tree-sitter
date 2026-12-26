export default grammar({
  name: 'endless_empty_token',
  externals: $ => [$._indent],
  rules: {
    document: $ => repeat(choice($.word, $.block)),
    block: $ => seq('do', repeat1(seq($._indent, $.word)), 'end'),
    word: _ => /[a-c]+/,
  },
});

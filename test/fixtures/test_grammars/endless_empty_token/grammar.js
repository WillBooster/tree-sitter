export default grammar({
  name: 'endless_empty_token',
  externals: $ => [$._indent, $._same],
  rules: {
    document: $ => repeat(choice($.word, $.block, $.list, $.nested)),
    nested: $ => seq('(', choice($.nested, $.word), $._same),
    block: $ => seq('do', repeat1(seq($._indent, $.word)), 'end'),
    list: $ => seq('[', repeat1($._same), $.word),
    word: _ => /[a-c]+/,
  },
});

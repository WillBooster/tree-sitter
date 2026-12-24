// Six words are two triples or three pairs. A comment after the third word lands between two
// triples, but inside the middle pair, so the choice must not count extras as items.
export default grammar({
  name: 'ambiguous_repetition_with_extras',

  extras: $ => [/\s/, $.comment],

  conflicts: $ => [[$.pair, $.triple]],

  rules: {
    source_file: $ => repeat1(choice($.pair, $.triple)),

    pair: $ => seq($.word, $.word),

    triple: $ => seq($.word, $.word, $.word),

    comment: _ => /#[^\n]*\n/,

    word: _ => /[a-z]/,
  },
});

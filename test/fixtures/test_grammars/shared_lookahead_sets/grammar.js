const keywords = () => choice(...Array.from({ length: 80 }, (_, i) => `k${i}`));

module.exports = grammar({
  name: 'shared_lookahead_sets',

  extras: ($) => [/\s/, $.comment],
  rules: {
    source_file: ($) => repeat(choice($.statement, $.other_statement)),
    statement: ($) => choice(seq($.identifier, keywords(), ';'), seq('[', keywords(), ']'), seq('{', keywords(), '}')),
    other_statement: () => seq('(', choice(...Array.from({ length: 80 }, (_, i) => `other${i}`)), ')'),
    identifier: () => /[a-z]+/,
    comment: () => /#[^\n]*/,
  },
});

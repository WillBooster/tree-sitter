// A `b` after an `a` can end that alternative or be repeated on its own. Both accept the same input, but the tree is
// undecided.
module.exports = grammar({
  name: 'repeated_choice_with_optional_separator_conflict',
  rules: {
    source: () => repeat(choice(seq('a', optional('b')), 'b')),
  },
});

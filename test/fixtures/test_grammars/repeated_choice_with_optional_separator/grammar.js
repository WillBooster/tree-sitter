// A `b` after an `a` can end that alternative or be repeated on its own. Both accept the same input, so this is no
// conflict.
module.exports = grammar({
  name: 'repeated_choice_with_optional_separator',
  rules: {
    source: ($) => repeat(choice(seq('a', optional('b')), 'b')),
  },
});

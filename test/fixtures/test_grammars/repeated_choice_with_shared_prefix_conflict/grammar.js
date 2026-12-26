// A `b` after an `a` can continue the longer alternative or be repeated on its own, but only the former accepts `a b c`.
module.exports = grammar({
  name: 'repeated_choice_with_shared_prefix_conflict',
  rules: {
    source: ($) => repeat(choice('a', seq('a', 'b', 'c'), 'b')),
  },
});

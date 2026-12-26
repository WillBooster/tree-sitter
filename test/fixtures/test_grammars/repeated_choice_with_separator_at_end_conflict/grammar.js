// A `b` after an `a` is repeated on its own only at the end of the input, so only the longer alternative accepts `a b a`.
module.exports = grammar({
  name: 'repeated_choice_with_separator_at_end_conflict',
  rules: {
    source: ($) => repeat(choice('a', seq('a', 'b'), seq('b', eof()))),
  },
});

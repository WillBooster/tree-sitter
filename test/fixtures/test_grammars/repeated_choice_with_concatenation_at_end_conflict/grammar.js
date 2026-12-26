// Except for `eof()`, the last alternative equals the concatenation that the generator adds to the repetition.
module.exports = grammar({
  name: 'repeated_choice_with_concatenation_at_end_conflict',
  rules: {
    source: ($) => seq('<', $._list),
    _list: ($) => repeat1(choice('a', seq($._list, $._list, eof()))),
  },
});

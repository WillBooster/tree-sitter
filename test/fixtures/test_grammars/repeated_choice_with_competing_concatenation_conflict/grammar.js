// Only the generated concatenation of the repetition ends before `x`, so no associativity can be specified there.
module.exports = grammar({
  name: 'repeated_choice_with_competing_concatenation_conflict',
  rules: {
    source: ($) => seq('<', $._list, optional('x'), '>'),
    _list: ($) => repeat1(choice('a', seq($._list, $._list, 'x'))),
  },
});

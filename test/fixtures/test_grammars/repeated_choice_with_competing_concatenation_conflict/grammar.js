// Before the fourth `a`, the written pair and the generated concatenation of the repetition both end. An associativity of
// the pair alone decides nothing.
module.exports = grammar({
  name: 'repeated_choice_with_competing_concatenation_conflict',
  rules: {
    source: ($) => seq('a', $._list, '>'),
    _list: ($) => repeat1(choice('a', seq(alias($._list, $.left), alias($._list, $.right)))),
  },
});

// After `a`, a separate `b` could be the second list of the last alternative, which takes the last `c` of `< a b c >`.
module.exports = grammar({
  name: 'repeated_choice_before_recursive_rest_conflict',
  rules: {
    source: ($) => seq('<', $._list, 'c', '>'),
    _list: ($) => repeat1(choice('a', seq('a', 'b'), 'b', prec(1, seq($._list, $._list, 'c')))),
  },
});

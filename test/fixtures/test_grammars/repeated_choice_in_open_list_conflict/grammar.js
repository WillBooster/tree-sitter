// After `x a`, a separate `b` could be the next element of the outer list, which leaves the `c` of `< x a b c >` without
// its `x`.
module.exports = grammar({
  name: 'repeated_choice_in_open_list_conflict',
  rules: {
    source: ($) => seq('<', $._list, '>'),
    _list: ($) => repeat1(choice('a', seq('a', 'b'), 'b', prec(1, seq('x', $._list)), seq('x', $._list, 'c'))),
  },
});

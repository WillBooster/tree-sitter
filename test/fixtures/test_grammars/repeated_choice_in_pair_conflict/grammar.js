// After `a`, a separate `b` could be the second list of a pair, which needs a `d` after `< a b c`.
module.exports = grammar({
  name: 'repeated_choice_in_pair_conflict',
  precedences: ($) => [[$.pair, $._list]],
  rules: {
    source: ($) => seq('<', choice(seq($._list, 'c'), seq($.pair, 'c', 'd')), '>'),
    pair: ($) => seq($._list, $._list),
    _list: () => repeat1(choice('a', seq('a', 'b'), 'b')),
  },
});

// After `a`, a separate `b` could start the alternative with the higher precedence, which takes the last `c` of `a b c`.
module.exports = grammar({
  name: 'repeated_choice_with_competing_rest_conflict',
  rules: {
    source: () => seq(repeat1(choice('a', seq('a', 'b'), 'b', prec(1, seq('b', 'c')))), 'c'),
  },
});

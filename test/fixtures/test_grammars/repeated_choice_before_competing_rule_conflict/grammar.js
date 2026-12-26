// After `a`, a separate `b` could start the last rule with the higher precedence, which needs a `d` after `a b c`.
module.exports = grammar({
  name: 'repeated_choice_before_competing_rule_conflict',
  rules: {
    source: () => seq(repeat1(choice('a', seq('a', 'b'), 'b')), choice('c', prec(1, seq('b', 'c', 'd')))),
  },
});

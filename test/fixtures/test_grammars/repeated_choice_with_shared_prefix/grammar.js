// A `b` after an `a` can continue the repeated choice or follow the repetition. The precedence selects the former.
module.exports = grammar({
  name: 'repeated_choice_with_shared_prefix',
  rules: {
    source: ($) => seq('x', repeat1(choice('a', prec(1, seq('a', alias('b', $.attached))))), optional(alias('b', $.trailing)), ';'),
  },
});

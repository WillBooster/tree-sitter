// The declared conflict keeps both interpretations of a `b` after an `a`, and the dynamic precedence selects one.
module.exports = grammar({
  name: 'repeated_choice_with_declared_conflict',
  conflicts: ($) => [[$.source]],
  rules: {
    source: ($) =>
      repeat(choice('a', prec.dynamic(1, seq('a', alias('b', $.attached))), alias('b', $.separator))),
  },
});

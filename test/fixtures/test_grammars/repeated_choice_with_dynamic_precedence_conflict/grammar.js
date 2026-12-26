// A dynamic precedence decides only between interpretations that a declared conflict keeps.
module.exports = grammar({
  name: 'repeated_choice_with_dynamic_precedence_conflict',
  rules: {
    source: ($) =>
      repeat(choice('a', prec.dynamic(1, seq('a', alias('b', $.attached))), alias('b', $.separator))),
  },
});

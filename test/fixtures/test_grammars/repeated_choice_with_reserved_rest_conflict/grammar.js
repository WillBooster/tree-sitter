// Only the longer alternative accepts the word `in` after `static`.
module.exports = grammar({
  name: 'repeated_choice_with_reserved_rest_conflict',
  word: ($) => $.id,
  reserved: { global: () => ['in'], property: () => [] },
  rules: {
    source: ($) => repeat(choice('static', seq('static', reserved('property', $.id)), $.id, seq('(', 'in', ')'))),
    id: () => /[a-z]+/,
  },
});

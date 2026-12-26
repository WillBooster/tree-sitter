// Both repetitions share one rule. After `if x`, a `;` ends the one-line form or is repeated in the block, which needs `end`.
module.exports = grammar({
  name: 'repeated_choice_in_itself_conflict',
  rules: {
    source: ($) => repeat(choice($.block, seq('if', $.id, ';'), $.id, ';')),
    block: ($) => seq('if', repeat(choice($.block, seq('if', $.id, ';'), $.id, ';')), 'end'),
    id: () => /[xyz]/,
  },
});

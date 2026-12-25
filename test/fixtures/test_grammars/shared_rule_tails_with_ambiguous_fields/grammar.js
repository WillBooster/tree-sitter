// The conflict names both rules. If only `declaration` ended with a hidden rule, its two readings would be
// a conflict that the grammar does not declare.
export default grammar({
  name: 'shared_rule_tails_with_ambiguous_fields',

  conflicts: $ => [[$.declaration, $.expression]],

  rules: {
    program: $ => repeat(choice($.declaration, $.expression)),

    declaration: $ => prec.dynamic(1, seq(
      choice(field('type', $.identifier), field('name', $.identifier)),
      optional('a:'), optional('b:'), optional('c:'), optional('d:'),
      '(', ')', '=>', '{', '}', ';',
    )),

    expression: $ => seq(
      $.identifier,
      optional('a:'), optional('b:'), optional('c:'), optional('d:'),
      '(', ')', '=>', '{', '}', ';',
    ),

    identifier: _ => /[A-Z]+/,
  },
});

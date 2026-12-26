// The conflict names both rules. A hidden rule for the end of `declaration` would leave a conflict between
// its two readings only, which the grammar does not declare.
export default grammar({
  name: 'shared_rule_tails_with_ambiguous_fields',

  inline: $ => [$._name],

  conflicts: $ => [[$.declaration, $.expression]],

  rules: {
    program: $ => repeat(choice($.declaration, $.expression)),

    declaration: $ => prec.dynamic(1, seq(
      $._name,
      optional('a:'), optional('b:'), optional('c:'), optional('d:'),
      '(', ')', '=>', '{', '}', ';',
    )),

    expression: $ => seq(
      $.identifier,
      optional('a:'), optional('b:'), optional('c:'), optional('d:'),
      '(', ')', '=>', '{', '}', ';',
    ),

    _name: $ => choice(field('type', $.identifier), field('name', $.identifier)),

    identifier: _ => /[A-Z]+/,
  },
});

// Scopes only know tokens by the default alias. Without hidden rules, `parameters_start` is the more frequent
// alias of `lparen`.
export default grammar({
  name: 'shared_rule_tails_with_scope_alias',
  nameRoles: {
    identifiers: ['identifier'],
    uses: {value: 'value_use'},
    bindings: [],
    scopes: [{open: 'parameters_start', close: ')'}],
  },
  rules: {
    program: $ => repeat1(choice($.declaration, $.call)),
    declaration: $ => seq(
      optional('public'), optional('static'), optional('final'), optional('sealed'),
      'fn', alias($.lparen, $.parameters_start), $.identifier, ')', '=>', $.value_use, ';',
    ),
    call: $ => seq(choice('call', 'invoke'), alias($.lparen, $.arguments_start), $.identifier, ')'),
    lparen: _ => '(',
    value_use: $ => $.identifier,
    identifier: _ => /[A-Z]+/,
  },
});

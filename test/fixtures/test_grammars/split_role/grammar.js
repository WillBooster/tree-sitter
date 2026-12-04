export default grammar({
  name: 'split_role',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: ['value_use', 'literal_use']},
    bindings: [{rule: 'binding', role: 'value', field: 'name'}],
  },
  conflicts: $ => [[$.type_prefix, $.value_prefix], [$.type_use, $.literal_use]],
  rules: {
    source: $ => seq($.binding, choice($.declaration, $.call, $.literal)),
    binding: $ => seq('value', field('name', $.name), ';'),
    declaration: $ => prec.dynamic(2, seq($.type_prefix, $.type_use, ')')),
    call: $ => seq($.value_prefix, $.value_use, ')'),
    literal: $ => seq($.type_prefix, $.literal_use, ')', '!'),
    literal_use: $ => alias($.name, $.keyword),
    type_prefix: () => '(',
    value_prefix: () => '(',
    type_use: $ => $.name,
    value_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

export default grammar({
  name: 'split_role',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: ['value_use', 'literal_use']},
    bindings: [{rule: 'binding', role: 'value', field: 'name'}, {rule: 'typedef', role: 'type', field: 'name'}],
  },
  conflicts: $ => [[$.type_prefix, $.value_prefix], [$.type_use, $.literal_use]],
  rules: {
    source: $ => seq(repeat($.typedef), $.binding, choice($.declaration, $.call, $.literal)),
    typedef: $ => seq('type', field('name', $.name), ';'),
    binding: $ => seq('value', field('name', $.name), ';'),
    declaration: $ => prec.dynamic(2, seq($.type_prefix, $.type_use, repeat(seq(',', $.type_use)), ')')),
    call: $ => seq($.value_prefix, $.value_use, repeat(seq(',', $.name)), ')'),
    literal: $ => seq($.type_prefix, $.literal_use, ')', '!'),
    literal_use: $ => alias($.name, $.keyword),
    type_prefix: () => '(',
    value_prefix: () => '(',
    type_use: $ => $.name,
    value_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

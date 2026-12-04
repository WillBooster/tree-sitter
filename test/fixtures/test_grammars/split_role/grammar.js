export default grammar({
  name: 'split_role',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: 'value_use'},
    bindings: [{rule: 'binding', role: 'value', field: 'name'}],
  },
  conflicts: $ => [[$.type_prefix, $.value_prefix]],
  rules: {
    source: $ => seq($.binding, choice($.declaration, $.call)),
    binding: $ => seq('value', field('name', $.name), ';'),
    declaration: $ => prec.dynamic(2, seq($.type_prefix, $.type_use, ')')),
    call: $ => seq($.value_prefix, $.value_use, ')'),
    type_prefix: () => '(',
    value_prefix: () => '(',
    type_use: $ => $.name,
    value_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

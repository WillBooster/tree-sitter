export default grammar({
  name: 'name_role_stack_budget',
  nameRoles: {
    identifiers: ['name'],
    uses: {value: 'value_use', type: 'type_use'},
    bindings: [{rule: 'declaration', role: 'value', field: 'name'}],
  },
  conflicts: $ => [
    [$._code_start, $._list_start],
    [$.declaration, $.multiply],
    [$.value_use, $.type_use],
  ],
  rules: {
    document: $ => choice($.code, $.list),
    _code_start: () => prec.dynamic(1, 'open'),
    _list_start: () => 'open',
    code: $ => seq($._code_start, repeat(choice($.declaration, $.multiply, $.use)), 'endcode'),
    list: $ => seq($._list_start, repeat($.item), 'endlist'),
    declaration: $ => seq('word', '*', field('name', $.name), ';'),
    multiply: $ => seq('word', '*', $.name, ';'),
    item: $ => seq('word', '*', $.name, ';'),
    use: $ => seq('use', choice($.value_use, $.type_use), ';'),
    value_use: $ => $.name,
    type_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

export default grammar({
  name: 'parameter_name_roles',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: ['modifier', 'value_use']},
    bindings: [
      {rule: 'declaration', field: 'name', role: 'type'},
      {rule: 'parameter', field: 'name', role: 'value'},
    ],
    scopes: [{open: '(', close: ')', nextScope: '{'}, {open: '{', close: '}'}],
  },
  conflicts: $ => [[$.modifier, $.parameter], [$.type_use, $.value_use]],
  rules: {
    document: $ => seq($.declaration, $.parameters, $.body),
    declaration: $ => seq('type', field('name', $.name)),
    parameters: $ => seq('(', choice($.parameter, $.parameters), ')'),
    parameter: $ => choice(
      seq($.modifier, field('type', $.name), field('name', $.name)),
      prec.dynamic(1, seq(field('type', $.name), $.modifier, field('name', $.name))),
    ),
    modifier: $ => $.name,
    body: $ => seq('{', choice($.type_use, $.value_use), '}'),
    type_use: $ => $.name,
    value_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

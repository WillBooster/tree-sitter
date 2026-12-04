module.exports = grammar({
  name: 'ambiguous_scope_opener',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: 'value_use'},
    bindings: [{rule: 'declaration', field: 'name', role: 'type'}],
    scopes: [{open: '{', owner: 'block'}],
  },
  conflicts: $ => [[$.type_use, $.value_use]],
  rules: {
    document: $ => repeat($._statement),
    _statement: $ => choice($.block, $.record, $.declaration, $.type_use, $.value_use),
    block: $ => seq('{', repeat($._statement), '}'),
    record: () => seq('{', 'special', '}'),
    declaration: $ => seq('type', field('name', $.name)),
    type_use: $ => $.name,
    value_use: $ => $.name,
    name: () => /[A-Z]+/,
  },
});

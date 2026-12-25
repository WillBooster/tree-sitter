// The runtime finds the name that a declaration binds through direct fields only, so the generator must
// not move the field of `pointer` into a hidden rule, nor the inlined rule that adds the field of `reference`.
export default grammar({
  name: 'shared_rule_tails_with_name_roles',

  nameRoles: {
    identifiers: ['name'],
    uses: {value: 'value_use', type: 'type_use'},
    bindings: [
      {rule: 'type_definition', role: 'type', field: 'name'},
      {rule: 'declaration', role: 'value', field: 'declarator*'},
    ],
  },

  inline: $ => [$._referenced],

  conflicts: $ => [[$.value_use, $.type_use]],

  rules: {
    program: $ => repeat(choice($.type_definition, $.declaration, $.use)),

    type_definition: $ => seq('type', field('name', $.name), ';'),

    declaration: $ => seq('let', field('declarator', choice($.pointer, $.reference, $.name)), ';'),

    pointer: $ => seq(
      '*',
      optional('const'),
      optional('restrict'),
      optional('volatile'),
      optional('atomic'),
      field('declarator', choice($.pointer, $.name)),
    ),

    reference: $ => seq(
      '&',
      optional('const'),
      optional('restrict'),
      optional('volatile'),
      optional('atomic'),
      $._referenced,
      '[',
      ']',
    ),
    _referenced: $ => field('declarator', choice($.pointer, $.name)),

    use: $ => seq('use', choice($.value_use, $.type_use), ';'),
    value_use: $ => $.name,
    type_use: $ => $.name,

    name: _ => /[A-Z]+/,
  },
});

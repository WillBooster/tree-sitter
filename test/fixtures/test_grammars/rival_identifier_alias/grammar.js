export default grammar({
  name: 'rival_identifier_alias',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: 'value_use'},
    bindings: [{rule: 'typedef', role: 'type', field: 'name'}],
  },
  conflicts: $ => [[$.type_use, $.value_use], [$._literal_prefix, $._call_prefix]],
  rules: {
    document: $ => repeat(choice($.typedef, $.declaration, $.call)),
    typedef: $ => seq('type', field('name', alias($._word, $.name)), ';'),
    _literal_prefix: () => 'read',
    _call_prefix: () => 'read',
    declaration: $ => choice(seq($.type_use, '(', ')', ';'), seq($._literal_prefix, $.type_use, ';')),
    call: $ => prec.dynamic(1, choice(seq($.value_use, '(', ')', ';'), seq($._call_prefix, $.value_use, ';'))),
    type_use: $ => alias($._word, $.literal),
    value_use: $ => alias($._word, $.name),
    _word: () => /[A-Z]+/,
  },
});

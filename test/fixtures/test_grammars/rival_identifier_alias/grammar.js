export default grammar({
  name: 'rival_identifier_alias',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: 'value_use'},
    bindings: [{rule: 'typedef', role: 'type', field: 'name'}],
  },
  conflicts: $ => [[$.type_use, $.value_use]],
  rules: {
    document: $ => repeat(choice($.typedef, $.declaration, $.call)),
    typedef: $ => seq('type', field('name', alias($._word, $.name)), ';'),
    declaration: $ => seq($.type_use, '(', ')', ';'),
    call: $ => prec.dynamic(1, seq($.value_use, '(', ')', ';')),
    type_use: $ => alias($._word, $.literal),
    value_use: $ => alias($._word, $.name),
    _word: () => /[A-Z]+/,
  },
});

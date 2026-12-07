const bindings = Array.from({length: 10}, (_, index) => `binding${index}`);

export default grammar({
  name: 'ambiguous_name_contexts',

  nameRoles: {
    identifiers: ['name'],
    uses: {type: 'type_use', value: 'value_use'},
    bindings: bindings.map(rule => ({rule, field: 'name', role: 'type', nextScope: '{'})),
    scopes: [{open: '{', owner: 'block'}],
  },

  conflicts: $ => [bindings.map(rule => $[rule]), [$.type_use, $.value_use]],

  rules: {
    document: $ => choice(...bindings.map((rule, index) => seq($[rule], $.block, `end${index}`))),
    block: $ => seq('{', repeat1(choice($.type_use, $.value_use)), '}'),
    value_use: $ => prec.dynamic(1, $.name),
    type_use: $ => $.name,
    name: () => /[A-Z]+/,
    ...Object.fromEntries(bindings.map((rule, selected) => [
      rule,
      $ => seq('let', ...bindings.map((_, index) => index === selected ? field('name', $.name) : $.name), ';'),
    ])),
  },
});

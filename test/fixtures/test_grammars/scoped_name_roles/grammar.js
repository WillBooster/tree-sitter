export default grammar({
  name: 'scoped_name_roles',
  nameRoles: {
    identifiers: ['name'],
    uses: {type: ['_type_use'], value: 'value_use'},
    bindings: [
      {rule: '_type_binding_item', role: 'type', field: 'name*'},
      {rule: '_value_binding', role: 'value', field: 'name'},
      {rule: 'unknown_binding', field: 'name'},
      {rule: '_parameter', role: 'value', field: 'name'},
      {rule: '_function_declarator', role: 'value', field: 'function_name'},
      {rule: 'shadow_type', role: 'type', field: 'name', onlyWhenBound: true},
    ],
    scopes: [
      {open: '{', close: '_block_end'},
      {open: '|', close: '|'},
      {open: '<', close: '>', transparentIn: ['parameter_group'], nextScope: '{'},
      {open: 'maybe', close: 'end', otherwise: ['otherwise']},
      {
        open: '(', close: ')', nextScope: '{', nextScopeIn: ['parameters'],
        nextScopeAt: {rule: '_function_declarator', scopeField: 'parameters', innerField: 'declarator'},
      },
    ],
  },
  extras: $ => [/\s/, $.comment],
  conflicts: $ => [[$._type_use, $.value_use]],
  rules: {
    document: $ => repeat($._item),
    _item: $ => choice($.type_binding, alias($._value_binding, $.value_binding), $.unknown_binding, $.shadow_type,
                       $.block, $.fenced_block, $.conditional, $.declaration, $.call, $.function),
    conditional: $ => seq('maybe', repeat($._item), optional(seq('otherwise', repeat($._item))), 'end'),
    function: $ => seq('fn', $._function_declarator, choice(';', $.block)),
    _function_declarator: $ => seq(optional(field('declarator', $.group)),
                                  optional(field('function_name', identifier($))), field('parameters', $.parameters), optional('attr')),
    group: $ => seq('[', field('declarator', $._function_declarator), ']'),
    parameters: $ => seq('(', $._parameter_item, repeat(seq(',', $._parameter_item)), ')'),
    _parameter_item: $ => choice($._parameter, $.parameter_group, $.conditional_parameter),
    conditional_parameter: $ => seq('maybe', $._parameter, optional(seq('otherwise', $._parameter)), 'end'),
    parameter_group: $ => seq('<', $._parameter, optional(seq(',', $.parameter_group)), '>'),
    _parameter: $ => field('name', identifier($)),
    block: $ => seq('{', repeat($._item), $._block_end),
    _block_end: () => seq('}', optional('endblock')),
    fenced_block: $ => seq('|', repeat(choice($.type_binding, $.declaration, $.call)), '|'),
    type_binding: $ => seq('type', $._type_binding_item, repeat(seq(',', $._type_binding_item)), ';'),
    _type_binding_item: $ => field('name', identifier($)),
    _value_binding: $ => seq('value', field('name', identifier($)), ';'),
    shadow_type: $ => seq('retype', field('name', identifier($)), ';'),
    unknown_binding: $ => seq('unknown', field('name', identifier($)), ';'),
    declaration: $ => seq(alias($._type_use, $.type_use), '(', repeat1($.type_argument), ')', ';'),
    call: $ => seq($.value_use, '(', repeat1($.value_argument), ')', ';'),
    _type_use: $ => identifier($),
    value_use: $ => identifier($),
    type_argument: () => choice('i', '!'),
    value_argument: $ => prec.dynamic(9, choice('i', '?', $._word)),
    comment: () => /\/\*[^*]*\*\//,
    _word: () => /[A-ZΑ-Ω][A-ZΑ-Ω0-9]*/,
  },
});


function identifier($) {
  return alias($._word, $.name);
}

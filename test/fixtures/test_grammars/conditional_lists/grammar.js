const directives = {
  open: '#if',
  elif: '#elif',
  else: '#else',
  close: '#endif',
  separator: ',',
  item: sym('value'),
};

module.exports = grammar({
  name: 'conditional_lists',
  rules: {
    source: $ => choice(seq('(', optional($.parameters), ')'), seq('{', $.enumerators, '}')),
    ...conditionalList('parameters', { ...directives, allowEmpty: true, finalItem: '...' }),
    ...conditionalList('enumerators', { ...directives, trailingSeparator: true }),
    value: () => /[a-z]+/,
  },
});

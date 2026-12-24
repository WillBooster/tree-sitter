export default grammar({
  name: 'ambiguous_prefix_chain',

  extras: () => [/\s/],

  // Only a name that `#` declares can follow a complete declarator, so the parse that closes the whole chain at each
  // pair of names builds its trees in vain.
  nameRoles: {
    identifiers: ['identifier'],
    uses: { suffix: 'suffix' },
    guardedUses: ['suffix'],
    bindings: [{ rule: 'definition', field: 'name', role: 'suffix' }],
  },

  conflicts: ($) => [[$.declarator, $.macro]],

  rules: {
    source_file: ($) => seq(optional($.definition), $.declarator, optional($.suffix), ';'),

    definition: ($) => seq('#', field('name', $.identifier)),

    declarator: ($) => choice($.identifier, seq('*', repeat($.macro), $.declarator)),

    macro: ($) => $.identifier,

    suffix: ($) => prec.dynamic(1, $.identifier),

    identifier: () => /[a-z]+/,
  },
});

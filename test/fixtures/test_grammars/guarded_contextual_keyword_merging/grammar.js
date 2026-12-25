// The states after the first name of `a` and `b` are merged. Both accept `is` only for a bound name, and both reserve it
// before `:` but not before `;`, so `is` must still be read as an identifier after an unbound name.
module.exports = grammar({
  name: 'guarded_contextual_keyword_merging',
  word: ($) => $.identifier,
  extras: () => [/\s/],
  reserved: { global: () => [], strict: () => ['is'] },
  nameRoles: {
    identifiers: ['identifier'],
    uses: { use: 'use' },
    guardedUses: ['use'],
    bindings: [{ rule: 'declaration', field: 'name', role: 'use' }],
  },
  rules: {
    source: ($) => repeat(choice($.declaration, $.statement)),
    declaration: ($) => seq('%', field('name', $.identifier), ';'),
    statement: ($) =>
      choice(
        seq('a:', $.plain, $.identifier, ';'),
        seq('a:', $.plain, reserved('strict', $.identifier), ':'),
        seq('a:', $.plain, '?'),
        seq('b:', $.plain, $.identifier, ';'),
        seq('b:', $.plain, reserved('strict', $.identifier), ':'),
        seq('b:', $.plain, '!'),
        seq(choice('a:', 'b:'), $.use, 'is', $.identifier, ';')
      ),
    use: ($) => $.identifier,
    plain: ($) => $.identifier,
    identifier: () => /[a-z]+/,
  },
});

// The alias on `_inline` reaches `_unit` only through inlining. `_unit` is a hidden rule with a
// single child, so the parse table would drop its reduction unless the alias keeps it.
export default grammar({
  name: 'inlined_alias_on_unit_reduction',

  inline: $ => [$._inline],

  rules: {
    source: $ => repeat(choice(alias($._inline, $.wrapper), seq('!', $._unit))),

    _inline: $ => $._unit,

    _unit: $ => $.word,

    word: _ => /[a-z]+/,
  },
});

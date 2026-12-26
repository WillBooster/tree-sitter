// The rules `declaration` and `definition` have a production for each combination of their
// modifiers, and the generator moves the ends of those productions into hidden rules. Conflicts,
// precedences, fields and aliases inside such an end must still belong to the original rule.
export default grammar({
  name: 'shared_rule_tails',

  conflicts: $ => [[$.declaration]],

  precedences: $ => [[$.shorthand, $.definition]],

  rules: {
    program: $ => repeat(choice($.declaration, $.definition, $.shorthand, $.list, $.arguments)),

    declaration: $ => seq(
      optional('public'),
      optional('static'),
      optional('final'),
      field('kind', choice('let', 'var')),
      field('name', $.name),
      optional(seq(':', field('type', alias($.name, $.type)))),
      optional($.list),
    ),

    definition: $ => seq(
      optional('public'),
      optional('static'),
      optional('final'),
      'fn',
      field('name', $.name),
      optional(seq('->', field('result', alias($.name, $.type)))),
      optional(seq('=', field('body', $.list))),
    ),

    shorthand: $ => seq('fn', field('name', $.name), $.arguments),

    arguments: $ => seq('(', repeat($.name), ')'),

    list: $ => seq('[', repeat($.name), ']'),

    name: _ => /[a-z]+/,
  },
});

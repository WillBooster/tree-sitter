// Only the `!` alternative reserves `for`. A hidden rule that starts with both alternatives would reserve it
// for the identifier too.
export default grammar({
  name: 'shared_rule_tails_with_reserved_words',

  word: $ => $.identifier,

  reserved: {
    global: _ => [],
    marker: _ => ['for'],
  },

  rules: {
    program: $ => repeat(choice($.declaration, $.keyword)),

    declaration: $ => seq(
      choice($.group, $.brackets, $.braces),
      choice($.identifier, reserved('marker', '!')),
      ':', '=', '(', ')', ';',
    ),

    group: _ => seq('(', ')'),
    brackets: _ => seq('[', ']'),
    braces: _ => seq('{', '}'),
    keyword: _ => seq('for', ';'),
    identifier: _ => /[a-z]+/,
  },
});

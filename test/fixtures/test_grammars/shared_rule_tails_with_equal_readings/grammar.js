// Without a dynamic precedence, the parser prefers the reading with fewer children and then the one with the
// earlier symbols. A hidden rule for a shared end must not count as one child in that choice. The reading
// without modifiers has five children, and the other reading has as many as the name of its rule says.
const modifiers = [optional('public'), optional('static'), optional('final')];

export default grammar({
  name: 'shared_rule_tails_with_equal_readings',

  conflicts: $ => [[$.first, $.second]],

  rules: {
    program: $ => repeat(choice($.three, $.two)),

    three: $ => choice(
      seq(...modifiers, $.first, '(', ')', ';', '.'),
      seq($.second, $.parentheses, $.end),
    ),
    two: $ => choice(
      seq(...modifiers, $.second, '[', ']', ';', '.'),
      seq($.first, $.brackets),
    ),

    first: $ => $.name,
    second: $ => $.name,
    parentheses: _ => seq('(', ')'),
    brackets: _ => seq('[', ']', ';', '.'),
    end: _ => seq(';', '.'),
    name: _ => /[A-Z]+/,
  },
});

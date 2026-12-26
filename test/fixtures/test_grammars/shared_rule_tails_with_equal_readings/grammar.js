// Without a dynamic precedence, the parser prefers the reading with fewer children and then the one with the
// earlier symbols. A hidden rule for a shared end must not count as one child in that choice.
export default grammar({
  name: 'shared_rule_tails_with_equal_readings',

  conflicts: $ => [[$.first, $.second]],

  rules: {
    program: $ => repeat($.item),

    item: $ => choice(
      seq(
        optional('public'), optional('static'), optional('final'),
        $.first, '(', ')', ';', '.',
      ),
      seq($.second, $.parentheses, $.end),
    ),

    first: $ => $.name,
    second: $ => $.name,
    parentheses: _ => seq('(', ')'),
    end: _ => seq(';', '.'),
    name: _ => /[A-Z]+/,
  },
});

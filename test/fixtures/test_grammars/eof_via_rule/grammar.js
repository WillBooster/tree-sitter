export default grammar({
  name: 'eof_via_rule',

  extras: $ => [/\s/, $.comment, $.annotation, $.final_comment],

  inline: $ => [$._inline_eol],

  rules: {
    source_file: $ => repeat(choice($.arg, $.env, $.required_line)),

    arg: $ => seq('ARG', $.variable, $._eol),

    env: $ => seq('ENV', $.value, $._inline_eol),

    required_line: $ => seq('LINE', $.line_ending),

    line_ending: _ => '\n',

    variable: _ => seq(/[a-z]+/, repeat(token.immediate(/[0-9]+/))),

    value: _ => seq(/[a-z]+/, repeat(token.immediate(/[0-9]+/))),

    comment: $ => seq('#', $._eol),

    annotation: $ => choice(
      seq('@', field('body', $.name)),
      prec(1, seq('@', field('last', $.name), eof())),
    ),

    name: _ => /[a-z]+/,

    final_comment: $ => seq('!', $._inline_eol),

    _eol: _ => choice('\n', eof()),

    _inline_eol: _ => choice('\n', eof()),
  },
});

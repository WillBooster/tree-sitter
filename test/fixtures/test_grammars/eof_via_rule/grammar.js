export default grammar({
  name: 'eof_via_rule',

  extras: $ => [/\s/, $.comment],

  inline: $ => [$._inline_eol],

  rules: {
    source_file: $ => repeat(choice($.arg, $.env)),

    arg: $ => seq('ARG', $.variable, $._eol),

    env: $ => seq('ENV', $.value, $._inline_eol),

    variable: _ => seq(/[a-z]+/, repeat(token.immediate(/[0-9]+/))),

    value: _ => seq(/[a-z]+/, repeat(token.immediate(/[0-9]+/))),

    comment: $ => seq('#', $._eol),

    _eol: _ => choice('\n', eof()),

    _inline_eol: _ => choice('\n', eof()),
  },
});

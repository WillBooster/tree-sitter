export default grammar({
  name: 'eof_inlined_branch',

  extras: _ => [],

  inline: $ => [$._end],

  rules: {
    source_file: $ => repeat($.statement),

    statement: $ => seq('s', $._end),

    _end: $ => choice(';', seq($.c, eof())),

    c: _ => seq('c', optional('s')),
  },
});

export default grammar({
  name: 'eof_inlined_branch',

  extras: _ => [],

  inline: $ => [$._end, $._prefix],

  rules: {
    source_file: $ => repeat(seq('s', choice($.statement, $.other))),

    statement: $ => $._end,

    _end: $ => choice(';', seq($.c, eof())),

    c: _ => seq('c', optional('s')),

    other: $ => seq($._prefix, $._suffix),

    _prefix: $ => choice('p', seq($.other_c, eof())),

    other_c: _ => seq('c', optional('x')),

    _suffix: _ => eof(),
  },
});

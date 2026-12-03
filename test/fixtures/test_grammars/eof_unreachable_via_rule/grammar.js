export default grammar({
  name: 'eof_unreachable_via_rule',

  extras: _ => [' '],

  rules: {
    source_file: $ => seq($.item, repeat(seq($._eol, $.item))),

    item: _ => /[a-z]+/,

    _eol: _ => choice('\n', eof()),
  },
});

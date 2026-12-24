export default grammar({
  name: 'scanner_state_at_block_end',
  externals: $ => [$._block_end],
  rules: {
    program: $ => repeat($._statement),
    _statement: $ => choice($.block, seq($.call, ';')),
    block: $ => seq($.body, $._block_end),
    body: $ => seq('{', repeat($._statement), '}'),
    call: $ => seq($.word, '(', ')'),
    word: _ => /[a-z]+/,
  },
});

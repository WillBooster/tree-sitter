// The states after `key` reduce the same way on the end of input and on `text`, which can match
// the empty string, so merging them would let the empty `text` hide the end of input.
export default grammar({
  name: 'end_merged_with_nullable_token',

  rules: {
    source_file: $ => choice(seq('note', $.key), seq('set', $.key, $.text)),

    key: _ => seq('<', '>'),

    text: _ => /[^\n]*/,
  },
});

// `word` can match the empty string. If the state after `word`, which expects only the end of
// input, shared a lex state with the one that expects `word`, the lexer would return an empty
// `word` there instead of skipping trailing whitespace and returning the end of input.
export default grammar({
  name: 'nullable_token_at_end_of_input',

  rules: {
    source_file: $ => $.word,

    word: _ => /a*/,
  },
});

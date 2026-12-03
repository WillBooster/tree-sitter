module.exports = grammar({
  name: 'ascii_keywords',
  caseInsensitiveKeywords: true,
  word: $ => $.identifier,
  reserved: { global: () => ['SELECT', 'KEY'], property: () => [] },
  rules: {
    source: $ => repeat(seq('SELECT', choice('KEY', $.identifier), '.', reserved('property', $.identifier), ';')),
    identifier: () => /[a-zA-ZſK_]+/,
  },
});

export default grammar({
  name: 'reserved_only_overlapping_token',
  word: $ => $.identifier,
  reserved: {
    global: () => [],
    declaration: $ => [$._reserved_types],
  },
  rules: {
    source_file: $ => repeat(choice(
      seq(reserved('declaration', $.identifier), ';'),
      seq('as', $.type, $.identifier, ';'),
      seq('both', choice(reserved('declaration', $.identifier), seq($.type, $.identifier)), ';'),
      seq('signed', ';'),
      seq('do', $.identifier, ';'),
    )),
    _reserved_types: () => token(choice('int', 'double', 'signed')),
    type: () => token(choice('int', 'double', 'size_t')),
    identifier: () => /[a-z_]+/,
  },
});

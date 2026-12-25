// Where `identifier` can follow a group after `a`, `do` is reserved, so the lexer matches the
// keyword `do` directly there. The state after a group after `b` accepts only the longer keyword
// `done`, whose first letters the lexer would match as `do` if the two states were merged.
//
// `raw_do` also matches `_`, which `identifier` does not, so that it is not a keyword itself.
module.exports = grammar({
  name: 'reserved_spelling_state_merging',
  word: $ => $.identifier,
  extras: _ => [/ +/, /\n/],
  reserved: {
    global: _ => [],
    raw: $ => [$.raw_do],
  },
  rules: {
    source: $ => repeat(choice($.a, $.b, $.c)),
    a: $ => seq('%a', $.group, choice(seq($.do, 'n'), seq(reserved('raw', $.identifier), '!'))),
    b: $ => seq('%b', $.group, $.done, 'z'),
    c: $ => seq('%c', $.raw_do),
    group: _ => seq('(', ')'),
    do: _ => token(prec(1, 'do')),
    done: _ => token(prec(1, 'done')),
    raw_do: _ => token(prec(0, /do|_/)),
    identifier: _ => /[a-z]+/,
  },
});

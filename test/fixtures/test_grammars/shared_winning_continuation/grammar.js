module.exports = grammar({
  name: 'shared_winning_continuation',
  word: $ => $.identifier,
  rules: {
    source: $ => repeat(choice($.label, $.raw_value, $.keyword_value)),
    label: $ => seq('a', $.group, choice($.identifier, $.alternate)),
    raw_value: $ => seq('c', $.group, $.raw, $.tail),
    keyword_value: $ => seq('e', $.group, $.keyword, choice('!', '?')),
    keyword: _ => token(prec(1, 'for1')),
    alternate: _ => /fo|#|@/,
    identifier: _ => /for1|if1/,
    raw: _ => /fo(?:ra)?/,
    tail: _ => /r1[:;]/,
    group: _ => seq('(', ')'),
  },
});

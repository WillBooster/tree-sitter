// An `x` starts an alternative that ends in the repetition itself. The associativity makes it take the rest of the list.
module.exports = grammar({
  name: 'repeated_choice_ending_in_itself',
  rules: {
    source: ($) => seq('<', $._list, '>'),
    _list: ($) => repeat1(choice($.item, prec.right(seq('x', field('body', $._list))))),
    item: () => 'a',
  },
});

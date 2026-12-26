// Two alternatives end in the repetition itself. The associativity makes each take the rest of the list.
module.exports = grammar({
  name: 'repeated_choice_ending_in_itself',
  rules: {
    source: ($) => seq('<', choice($._list, $._pairs), '>'),
    _list: ($) => repeat1(choice($.item, prec.right(seq('x', field('body', $._list))))),
    _pairs: ($) => repeat1(choice($.pair_item, prec.right(1, seq(alias($._pairs, $.left), alias($._pairs, $.right))))),
    item: () => 'a',
    pair_item: () => 'b',
  },
});

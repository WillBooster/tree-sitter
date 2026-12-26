// The generator adds `_list _list` to the choice, so the message does not propose to change its precedence.
module.exports = grammar({
  name: 'repeated_choice_ending_in_itself_conflict',
  rules: {
    source: ($) => seq('<', $._list, '>'),
    _list: ($) => repeat1(choice($.item, seq('x', field('body', $._list)))),
    item: () => 'a',
  },
});

// The scanner reads `x` as `_a` or `_b`, depending on the context of a stack version. Both versions therefore read the
// same items with different tokens, and only merge at `z`. Below that, the stack keeps both parses of every item.
export default grammar({
  name: 'ambiguous_stack_merge',
  // The markers never occur. They tell the scanner the context where both `_a` and `_b` are valid.
  externals: $ => [$._a, $._b, $._a_marker, $._b_marker],
  conflicts: $ => [[$.context_a, $.context_b], [$.item, $._pair_a], [$.item, $._pair_b]],
  rules: {
    program: $ => choice(
      seq($.context_a, ';', optional($._a_marker), $._items),
      seq($.context_b, ';', optional($._b_marker), $._items),
    ),
    context_a: _ => 'p',
    context_b: _ => 'p',
    _items: $ => choice(seq($.item, $._items), 'z'),
    item: $ => choice(
      seq($._a, $._a, $._a, optional($._a_marker)),
      seq($._a, $._pair_a, optional($._a_marker)),
      seq($._b, $._b, $._b, optional($._b_marker)),
      seq($._b, $._pair_b, optional($._b_marker)),
    ),
    _pair_a: $ => seq($._a, $._a),
    _pair_b: $ => seq($._b, $._b),
  },
});

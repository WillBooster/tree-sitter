export default grammar({
  name: 'long_chain_before_group_end',

  extras: () => [/\s/],

  conflicts: ($) => [[$.value, $.flat]],

  rules: {
    source_file: ($) => choice(seq($.group, 'x', ';'), seq('(', $.group, ')'), $.flat),

    group: ($) => seq('(', $.value),

    value: ($) => choice($.identifier, seq('-', $.value)),

    // Keeps a second parse alive until the token after `x`.
    flat: ($) => seq('(', repeat('-'), $.identifier, 'x', '!'),

    identifier: () => /[a-wyz]+/,
  },
});

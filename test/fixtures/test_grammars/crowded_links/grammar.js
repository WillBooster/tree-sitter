const lengths = Array.from({ length: 8 }, (_, i) => i + 2);

export default grammar({
  name: 'crowded_links',
  conflicts: $ => [[$.item, $.group]],
  rules: {
    program: $ => seq($.item, ';'),
    item: $ => choice(
      seq(...Array(9).fill($.x)),
      ...lengths.map(n => prec.dynamic(n === 8 ? 1 : 0, seq($.group, ...Array(9 - n).fill($.x)))),
    ),
    group: $ => choice(...lengths.map(n => seq(...Array(n).fill($.x)))),
    x: _ => 'x',
  },
});

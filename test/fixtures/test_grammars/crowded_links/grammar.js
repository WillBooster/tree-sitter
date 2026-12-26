const lengths = Array.from({ length: 9 }, (_, i) => i + 1);

export default grammar({
  name: 'crowded_links',
  conflicts: $ => [[$.prefix]],
  rules: {
    program: $ => seq($.prefix, $.tail, ';'),
    prefix: $ => choice(...lengths.flatMap(n => [
      seq(...Array(n).fill($.x)),
      prec.dynamic(n === 9 ? 2 : 0, seq('p', ...Array(n).fill($.x))),
    ])),
    tail: $ => choice(...lengths.map(n => prec.dynamic(n === 2 ? 1 : 0, seq(...Array(n).fill($.x))))),
    x: _ => 'x',
  },
});

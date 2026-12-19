export default grammar({
  name: 'scanner_histories',
  externals: $ => [$.start_a, $.start_b, $.item_a, $.item_b, $.end],
  conflicts: $ => [[$.a, $.b]],
  rules: {
    source_file: $ => seq($.prefix, $.item, $.end),
    prefix: $ => choice(prec.dynamic(1, seq($.a, ':', $.start_a)), seq($.b, ':', $.start_b)),
    a: _ => 'id',
    b: _ => 'id',
    item: $ => choice($.item_a, prec.dynamic(2, $.item_b)),
  },
});

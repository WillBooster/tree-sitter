import base from '@willbooster/oxlint-config';

export default {
  ...base,
  rules: {
    ...base.rules,
    'unicorn/no-new-array': 'off',
    // Keep the public argument validation errors consistent with the other binding checks.
    'unicorn/prefer-type-error': 'off',
    // The binding exposes null for missing nodes and source maps use null for unavailable sources.
    'unicorn/no-null': 'off',
    'typescript/no-floating-promises': 'error',
    'typescript/no-misused-promises': 'error',
    'typescript/unbound-method': 'error',
  },
  overrides: [
    ...(base.overrides ?? []),
    {
      files: ['lib/imports.js'],
      // The Wasm callback copies individual UTF-16 code units, including unpaired surrogates.
      rules: { 'unicorn/prefer-code-point': 'off' },
    },
    {
      files: ['test/**/*.{ts,cts}'],
      rules: { 'typescript/explicit-function-return-type': 'off' },
    },
  ],
};

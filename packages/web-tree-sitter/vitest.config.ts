import { configDefaults, defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    globals: true,
    include: ['test/debug/wasm/**/*.test.ts'],
    environment: 'node',
    exclude: [...configDefaults.exclude, 'dist/**', 'test/debug/browser/**'],
    coverage: {
      include: ['web-tree-sitter.js'],
      exclude: ['test/**', 'dist/**', 'lib/**', 'wasm/**'],
    },
  },
});

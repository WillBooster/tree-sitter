import './checkDslTypes.js';
import fs from 'node:fs/promises';

import { rolldown } from 'rolldown';
import { dts } from 'rolldown-plugin-dts';

await fs.copyFile(new URL('../../../crates/generate/src/dsl.d.ts', import.meta.url), 'dsl.d.ts');

const bundle = await rolldown({
  input: 'src/index.ts',
  plugins: [dts({ dtsOnly: true, sourcemap: true })],
});
try {
  for (const extension of ['ts', 'cts']) {
    await bundle.write({
      file: `web-tree-sitter.d.${extension}`,
      sourcemap: true,
    });
  }
} finally {
  await bundle.close();
}

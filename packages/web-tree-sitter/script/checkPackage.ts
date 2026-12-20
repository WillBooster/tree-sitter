import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync } from 'node:fs';

import { z } from 'zod';

const { files } = z.object({ files: z.array(z.string()) }).parse(JSON.parse(readFileSync('package.json', 'utf8')));
const report = execFileSync('npm', ['pack', '--dry-run', '--json'], { encoding: 'utf8' });
const [{ files: packed }] = z
  .tuple([z.object({ files: z.array(z.object({ path: z.string(), size: z.number().positive() })) })])
  .parse(JSON.parse(report));
const paths = new Set(packed.map((file) => file.path));
const sources = readdirSync('src')
  .filter((file) => file.endsWith('.ts'))
  .map((file) => 'src/' + file);
for (const file of [...files, 'LICENSE', 'README.md', 'package.json']) {
  for (const expected of file === 'src/*.ts' ? sources : [file]) {
    assert.ok(paths.has(expected), `Missing from npm package: ${expected}`);
  }
}

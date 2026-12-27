import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';

import { expect, it } from 'vitest';

import { Language, Parser } from '../../../src';

const resolve = createRequire(import.meta.url).resolve;
const load = (path: string | URL): WebAssembly.Module => new WebAssembly.Module(readFileSync(path));

// A file of its own: it needs a fresh, small memory, and it fills the heap with parsers that keep their caches.
it('returns null instead of trapping when a fresh parser cannot reserve its cache under the limit', async () => {
  const memory = new WebAssembly.Memory({ initial: 64, maximum: 2048 });
  await Parser.init({
    wasmModule: load(resolve('@willbooster/web-tree-sitter/web-tree-sitter.wasm')),
    wasmMemory: memory,
  });
  const bash = Language.loadSync(load(new URL('../../../../../target/release/tree-sitter-bash.wasm', import.meta.url)));
  const maxMemoryBytes = memory.buffer.byteLength;
  const parsers = Array.from({ length: 128 }, () => new Parser());
  try {
    for (const parser of parsers) parser.setLanguage(bash);
    expect(memory.buffer.byteLength).toBe(maxMemoryBytes);
    let successes = 0;
    for (const parser of parsers) {
      const tree = parser.parse('echo hello\n', { maxMemoryBytes });
      if (!tree) break;
      tree.delete();
      successes++;
    }
    expect(successes).toBeGreaterThan(0);
    // A limited parse can exhaust the heap after reserving its cache. Try one more fresh parser.
    expect(successes).toBeLessThan(parsers.length - 1);
    expect(parsers[successes + 1]!.parse('echo hello\n', { maxMemoryBytes })).toBeNull();
    expect(memory.buffer.byteLength).toBe(maxMemoryBytes);
  } finally {
    for (const parser of parsers) parser.delete();
  }
});

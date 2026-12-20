import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';

import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { Language, Parser } from '../../../src';

const resolve = createRequire(import.meta.url).resolve;
const load = (specifier: string): WebAssembly.Module => new WebAssembly.Module(readFileSync(resolve(specifier)));

let memory: WebAssembly.Memory;
let typescript: Language;
let tsx: Language;
let html: Language;
let parser: Parser;

beforeAll(async () => {
  memory = new WebAssembly.Memory({ initial: 512, maximum: 2048 });
  await Parser.init({
    wasmModule: load('@willbooster/web-tree-sitter/web-tree-sitter.wasm'),
    wasmMemory: memory,
  });
  typescript = Language.loadSync(
    new WebAssembly.Module(
      readFileSync(new URL('../../../../../target/release/tree-sitter-typescript.wasm', import.meta.url))
    )
  );
  tsx = Language.loadSync(
    load(new URL('../../../../../target/release/tree-sitter-tsx.wasm', import.meta.url).pathname)
  );
  html = Language.loadSync(
    load(new URL('../../../../../target/release/tree-sitter-html.wasm', import.meta.url).pathname)
  );
});

beforeEach(() => {
  parser = new Parser();
  parser.setLanguage(typescript);
});

afterEach(() => {
  parser.delete();
});

describe('Parse memory limit', () => {
  it('does not allocate for excluded text when parsing sparse included ranges', () => {
    const firstFragment = 'const first = 1; ';
    const secondFragment = 'const second = 2;';
    const filler = ' '.repeat(16 * 1024 * 1024 - firstFragment.length - secondFragment.length);
    const source = firstFragment + filler + secondFragment;
    const secondStart = firstFragment.length + filler.length;
    const beforeBytes = memory.buffer.byteLength;

    const singleRangeTree = parser.parse(source, {
      includedRanges: [
        {
          startPosition: { row: 0, column: secondStart },
          endPosition: { row: 0, column: source.length },
          startIndex: secondStart,
          endIndex: source.length,
        },
      ],
    });
    expect(singleRangeTree?.rootNode.hasError).toBe(false);
    expect(singleRangeTree?.rootNode.text).toBe(secondFragment);
    expect(memory.buffer.byteLength).toBe(beforeBytes);
    singleRangeTree?.delete();

    const multiRangeTree = parser.parse(source, {
      includedRanges: [
        {
          startPosition: { row: 0, column: 0 },
          endPosition: { row: 0, column: firstFragment.length },
          startIndex: 0,
          endIndex: firstFragment.length,
        },
        {
          startPosition: { row: 0, column: secondStart },
          endPosition: { row: 0, column: source.length },
          startIndex: secondStart,
          endIndex: source.length,
        },
      ],
    });
    expect(multiRangeTree?.rootNode.hasError).toBe(false);
    expect(multiRangeTree?.rootNode.childCount).toBe(2);
    expect(memory.buffer.byteLength).toBe(beforeBytes);
    multiRangeTree?.delete();

    const emptyRangeListTree = parser.parse('const third = 3;', { includedRanges: [] });
    expect(emptyRangeListTree?.rootNode.text).toBe('const third = 3;');
    emptyRangeListTree?.delete();
  });

  it('stays within the limit and leaves the parser usable after repeated cancellations', () => {
    const maxMemoryBytes = memory.buffer.byteLength + 4 * 2 ** 20;
    const source = 'f<'.repeat(50_000);
    for (let i = 0; i < 2; i++) {
      expect(parser.parse(source, { maxMemoryBytes })).toBeNull();
      expect(memory.buffer.byteLength).toBeLessThanOrEqual(maxMemoryBytes);
      const tree = parser.parse('const value = 1;', { maxMemoryBytes });
      expect(tree?.rootNode.hasError).toBe(false);
      expect(tree?.rootNode.toString()).toContain('variable_declarator');
      tree?.delete();
      const ordinaryTree = parser.parse('const value = 2;');
      expect(ordinaryTree?.rootNode.hasError).toBe(false);
      ordinaryTree?.delete();
    }
  });

  it('cleans up when a callback throws during a limited parse', () => {
    expect(() =>
      parser.parse('f<'.repeat(1000), {
        includedRanges: [
          {
            startPosition: { row: 0, column: 0 },
            endPosition: { row: 0, column: 2000 },
            startIndex: 0,
            endIndex: 2000,
          },
        ],
        maxMemoryBytes: 48 * 2 ** 20,
        progressCallback: () => {
          throw new Error('callback failed');
        },
      })
    ).toThrow('callback failed');
    const tree = parser.parse('const value = 1;', { maxMemoryBytes: 48 * 2 ** 20 });
    expect(tree?.rootNode.hasError).toBe(false);
    tree?.delete();
  });

  it.each(['cancel', 'throw', 'input'] as const)(
    'parses with the new language after a callback switches it and ends a limited parse (%s)',
    (trigger) => {
      const tsxSource = 'const value = <div />;\n';
      const freshParser = new Parser();
      freshParser.setLanguage(tsx);
      const expectedTree = freshParser.parse(tsxSource);
      const expected = expectedTree?.rootNode.toString();
      expectedTree?.delete();
      freshParser.delete();
      expect(expected).toContain('jsx');

      const source = 'const value = 1;\n'.repeat(100);
      const failure = new Error('cancelled after switching languages');
      let switched = false;
      const switchLanguage = (): boolean => {
        if (switched) return false;
        switched = true;
        parser.setLanguage(tsx);
        if (trigger !== 'cancel') throw failure;
        return true;
      };
      const parse = (): ReturnType<Parser['parse']> =>
        trigger === 'input'
          ? parser.parse(
              (index) => {
                // The first read precedes any parse-table lookup, so switch on a later one.
                if (index > 0) switchLanguage();
                return source.slice(index, index + 64);
              },
              { maxMemoryBytes: 48 * 2 ** 20 }
            )
          : parser.parse(source, { maxMemoryBytes: 48 * 2 ** 20, progressCallback: switchLanguage });
      if (trigger === 'cancel') expect(parse()).toBeNull();
      else expect(parse).toThrow(failure);

      const tree = parser.parse(tsxSource);
      expect(tree?.rootNode.toString()).toBe(expected);
      tree?.delete();
    }
  );

  it('reports the included ranges after a limited parse', () => {
    const source = 'const first = 1; const second = 2;';
    const startIndex = source.indexOf('const second');
    const range = {
      startPosition: { row: 0, column: startIndex },
      endPosition: { row: 0, column: source.length },
      startIndex,
      endIndex: source.length,
    };
    const tree = parser.parse(source, {
      includedRanges: [range],
      maxMemoryBytes: 48 * 2 ** 20,
    });
    expect(tree?.rootNode.hasError).toBe(false);
    expect(parser.getIncludedRanges()).toEqual([range]);
    expect(tree?.getIncludedRanges()).toEqual([range]);
    tree?.delete();
  });

  it('resets included ranges on subsequent parses after cancelled limited parses', () => {
    const prefix = 'const first = 1; ';
    const source = prefix + 'const second = 2;\n'.repeat(500);
    const startIndex = prefix.length;
    const range = {
      startPosition: { row: 0, column: startIndex },
      endPosition: { row: 500, column: 0 },
      startIndex,
      endIndex: source.length,
    };
    const maxMemoryBytes = 48 * 2 ** 20;

    expect(
      parser.parse(source, {
        includedRanges: [range],
        maxMemoryBytes,
        progressCallback: () => true,
      })
    ).toBeNull();
    expect(parser.getIncludedRanges()).toEqual([range]);

    const fullTree = parser.parse('const value = 1;');
    expect(fullTree?.rootNode.toString()).toContain('variable_declarator');
    expect(fullTree?.rootNode.text).toBe('const value = 1;');
    fullTree?.delete();

    const rangedTree = parser.parse('const first = 1; const second = 2;', {
      includedRanges: [
        {
          startPosition: { row: 0, column: startIndex },
          endPosition: { row: 0, column: 34 },
          startIndex,
          endIndex: 34,
        },
      ],
    });
    expect(rangedTree?.rootNode.text).toBe('const second = 2;');
    rangedTree?.delete();

    expect(
      parser.parse(source, {
        maxMemoryBytes,
        progressCallback: () => true,
      })
    ).toBeNull();
    expect(parser.getIncludedRanges()).toHaveLength(1);
    expect(parser.getIncludedRanges()[0]!.startIndex).toBe(0);

    const callbackTree = parser.parse((index) => (index === 0 ? 'const after = 3;' : ''));
    expect(callbackTree?.rootNode.text).toBe('const after = 3;');
    callbackTree?.delete();
  });

  it('applies the limit when memory already exceeds it or before copying included ranges into Wasm', () => {
    const currentBytes = memory.buffer.byteLength;
    expect(parser.parse('const value = 1;', { maxMemoryBytes: currentBytes - 1 })).toBeNull();
    expect(memory.buffer.byteLength).toBe(currentBytes);

    const range = {
      startPosition: { row: 0, column: 0 },
      endPosition: { row: 0, column: 1 },
      startIndex: 0,
      endIndex: 1,
    };
    const includedRanges = Array.from({ length: 4_000_000 }, () => range);
    expect(parser.parse('x', { includedRanges, maxMemoryBytes: currentBytes })).toBeNull();
    expect(memory.buffer.byteLength).toBe(currentBytes);
    const tree = parser.parse('const value = 1;');
    expect(tree?.rootNode.hasError).toBe(false);
    tree?.delete();
  });

  it('enforces maxOperations alongside maxMemoryBytes and reports lastParseOperations', () => {
    const maxMemoryBytes = 48 * 2 ** 20;
    expect(parser.parse('f<'.repeat(10_000), { maxMemoryBytes, maxOperations: 500 })).toBeNull();
    expect(parser.lastParseOperations).toBeGreaterThan(500);
    const tree = parser.parse('const value = 1;', { maxMemoryBytes, maxOperations: 10_000 });
    expect(tree?.rootNode.hasError).toBe(false);
    expect(parser.lastParseOperations).toBeGreaterThan(0);
    expect(parser.lastParseOperations).toBeLessThanOrEqual(10_000);
    tree?.delete();
  });

  it('recovers when an allocating external scanner reaches the limit', () => {
    parser.setLanguage(html);
    const maxMemoryBytes = memory.buffer.byteLength + 2 * 2 ** 20;
    expect(parser.parse('<div>'.repeat(60_000), { maxMemoryBytes })).toBeNull();
    expect(memory.buffer.byteLength).toBeLessThanOrEqual(maxMemoryBytes);
    const tree = parser.parse('<div>ok</div>');
    expect(tree?.rootNode.hasError).toBe(false);
    tree?.delete();
  }, 30_000);
});
